//! Per-client tokens (HANDOFF.md Phase 1 item 1).
//!
//! The admin token (the `token` file) manages clients over `/v1/aether/clients`. Each client
//! has a name, a priority class and a token that is shown once at creation. Only the SHA-256 of
//! the token is stored, in `clients.db` (0600), which is separate from the prunable recorder DB.
//!
//! Lookups happen on every request, so valid clients are cached in memory behind a short,
//! synchronous `RwLock` that is never held across `.await`. SQLite writes are synchronous: call
//! `create`/`revoke` from `spawn_blocking`.

use anyhow::{Context, Result};
use rusqlite::{Connection, ErrorCode, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, RwLock};

/// The identity reserved for the admin token in the flight recorder and the API.
pub const ADMIN_NAME: &str = "admin";
const MAX_NAME_LEN: usize = 64;
const SCHEMA_VERSION: i64 = 1;

/// Scheduling class. Enforced by the priority semaphores (Phase 1 item 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    Interactive,
    Agent,
    Batch,
}

impl Priority {
    pub fn as_str(self) -> &'static str {
        match self {
            Priority::Interactive => "interactive",
            Priority::Agent => "agent",
            Priority::Batch => "batch",
        }
    }
}

impl FromStr for Priority {
    type Err = ClientError;
    fn from_str(s: &str) -> Result<Self, ClientError> {
        match s {
            "interactive" => Ok(Priority::Interactive),
            "agent" => Ok(Priority::Agent),
            "batch" => Ok(Priority::Batch),
            other => Err(ClientError::Invalid(format!(
                "priority must be interactive, agent or batch, got {other:?}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Client {
    pub name: String,
    pub priority: Priority,
    pub created_ms: i64,
}

/// Who made a request. Inserted into request extensions by the gateway guard.
#[derive(Debug, Clone)]
pub enum Identity {
    Admin,
    Client(Client),
}

impl Identity {
    pub fn name(&self) -> &str {
        match self {
            Identity::Admin => ADMIN_NAME,
            Identity::Client(c) => &c.name,
        }
    }

    /// Scheduling class. The admin token is the owner's own chat/UI: interactive.
    pub fn priority(&self) -> Priority {
        match self {
            Identity::Admin => Priority::Interactive,
            Identity::Client(c) => c.priority,
        }
    }

    pub fn is_admin(&self) -> bool {
        matches!(self, Identity::Admin)
    }
}

#[derive(Debug)]
pub enum ClientError {
    /// Bad name or priority (HTTP 400).
    Invalid(String),
    /// Name already in use (HTTP 409).
    Conflict(String),
    Internal(anyhow::Error),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Invalid(m) | ClientError::Conflict(m) => f.write_str(m),
            ClientError::Internal(e) => write!(f, "{e:#}"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<anyhow::Error> for ClientError {
    fn from(e: anyhow::Error) -> Self {
        ClientError::Internal(e)
    }
}

impl From<rusqlite::Error> for ClientError {
    fn from(e: rusqlite::Error) -> Self {
        ClientError::Internal(e.into())
    }
}

/// SHA-256 of a presented token. Tokens are 256-bit random values, so a plain hash (no salt,
/// no KDF) is enough: there is nothing to brute-force.
pub fn token_hash(token: &str) -> [u8; 32] {
    let d = Sha256::digest(token.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&d);
    out
}

/// Lowercase ASCII letters, digits, `.`, `_`, `-`; starts with a letter or digit; 1–64 chars;
/// not `admin`. Names appear in URLs, logs and the recorder, so keep them boring.
pub fn validate_name(name: &str) -> Result<(), ClientError> {
    let ok_len = !name.is_empty() && name.len() <= MAX_NAME_LEN;
    let mut chars = name.chars();
    let ok_first = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let ok_rest = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));
    if !(ok_len && ok_first && ok_rest) {
        return Err(ClientError::Invalid(format!(
            "client name must match [a-z0-9][a-z0-9._-]{{0,{}}}",
            MAX_NAME_LEN - 1
        )));
    }
    if name == ADMIN_NAME {
        return Err(ClientError::Invalid(format!("{ADMIN_NAME:?} is reserved")));
    }
    Ok(())
}

#[derive(Clone)]
pub struct ClientStore(Arc<Inner>);

struct Inner {
    db: PathBuf,
    cache: RwLock<HashMap<[u8; 32], Client>>,
}

fn connect(db: &Path) -> Result<Connection> {
    let c = Connection::open(db).with_context(|| format!("open {}", db.display()))?;
    c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA busy_timeout=5000;")?;
    Ok(c)
}

fn migrate(c: &Connection) -> Result<()> {
    let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if v < 1 {
        c.execute_batch(
            "CREATE TABLE IF NOT EXISTS clients(
                name TEXT PRIMARY KEY,
                token_sha256 BLOB NOT NULL UNIQUE CHECK(length(token_sha256) = 32),
                priority TEXT NOT NULL CHECK(priority IN ('interactive','agent','batch')),
                created_ms INTEGER NOT NULL
            );",
        )?;
    }
    c.execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION}"))?;
    Ok(())
}

/// Create the DB file with mode 0600 before SQLite opens it, and tighten an existing one.
fn ensure_private_file(db: &Path) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(db)
        .with_context(|| format!("create {}", db.display()))?;
    std::fs::set_permissions(db, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("chmod 600 {}", db.display()))?;
    Ok(())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl ClientStore {
    /// Open (creating if needed) the clients DB and load every client into memory.
    pub fn open(db: &Path) -> Result<Self> {
        ensure_private_file(db)?;
        let c = connect(db)?;
        migrate(&c)?;
        let mut cache = HashMap::new();
        {
            let mut st = c.prepare("SELECT name, token_sha256, priority, created_ms FROM clients")?;
            let rows = st.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            for row in rows {
                let (name, hash, priority, created_ms) = row?;
                let hash: [u8; 32] = hash
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("client {name:?}: bad token hash length"))?;
                let priority = priority
                    .parse()
                    .map_err(|e: ClientError| anyhow::anyhow!("client {name:?}: {e}"))?;
                cache.insert(
                    hash,
                    Client {
                        name,
                        priority,
                        created_ms,
                    },
                );
            }
        }
        Ok(ClientStore(Arc::new(Inner {
            db: db.to_path_buf(),
            cache: RwLock::new(cache),
        })))
    }

    /// Constant work per request: one SHA-256 and one map lookup on the hash. Comparing hashes
    /// leaks nothing useful about the token.
    pub fn authenticate(&self, token: &str) -> Option<Client> {
        let h = token_hash(token);
        self.0.cache.read().unwrap_or_else(|p| p.into_inner()).get(&h).cloned()
    }

    /// Create a client. Returns it with its token; the token is not retrievable afterwards.
    pub fn create(&self, name: &str, priority: Priority) -> Result<(Client, String), ClientError> {
        validate_name(name)?;
        let token = format!("aether-c-{}", crate::auth::random_hex(32)?);
        let hash = token_hash(&token);
        let client = Client {
            name: name.to_string(),
            priority,
            created_ms: now_ms(),
        };
        let c = connect(&self.0.db)?;
        match c.execute(
            "INSERT INTO clients(name, token_sha256, priority, created_ms) VALUES(?1, ?2, ?3, ?4)",
            params![client.name, &hash[..], priority.as_str(), client.created_ms],
        ) {
            Ok(_) => {}
            Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == ErrorCode::ConstraintViolation => {
                return Err(ClientError::Conflict(format!("client {name:?} already exists")));
            }
            Err(e) => return Err(e.into()),
        }
        self.0
            .cache
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(hash, client.clone());
        Ok((client, token))
    }

    /// Delete a client; its token stops working immediately. Returns false if it didn't exist.
    pub fn revoke(&self, name: &str) -> Result<bool, ClientError> {
        let c = connect(&self.0.db)?;
        let n = c.execute("DELETE FROM clients WHERE name = ?1", params![name])?;
        self.0
            .cache
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|_, v| v.name != name);
        Ok(n > 0)
    }

    /// All clients, sorted by name. Never includes tokens or hashes.
    pub fn list(&self) -> Vec<Client> {
        let mut v: Vec<Client> = self
            .0
            .cache
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["a", "claude-code", "codex.cli", "x_1", "0", &"a".repeat(64)] {
            assert!(validate_name(ok).is_ok(), "{ok}");
        }
        for bad in ["", "admin", "A", "-x", ".x", "a b", "a/b", "é", &"a".repeat(65)] {
            assert!(validate_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn priorities_roundtrip() {
        for p in [Priority::Interactive, Priority::Agent, Priority::Batch] {
            assert_eq!(p.as_str().parse::<Priority>().unwrap(), p);
            assert_eq!(serde_json::to_value(p).unwrap(), p.as_str());
        }
        assert!("Agent".parse::<Priority>().is_err());
    }

    #[test]
    fn hash_is_sha256() {
        // SHA-256("abc"), FIPS 180-2 test vector.
        let h = token_hash("abc");
        assert_eq!(
            h.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn tokens_are_unique_and_prefixed() {
        let d = tempfile::tempdir().unwrap();
        let s = ClientStore::open(&d.path().join("c.db")).unwrap();
        let (_, a) = s.create("a", Priority::Agent).unwrap();
        let (_, b) = s.create("b", Priority::Agent).unwrap();
        assert_ne!(a, b);
        assert!(a.starts_with("aether-c-") && a.len() == "aether-c-".len() + 64);
        assert_eq!(s.list().iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    }
}
