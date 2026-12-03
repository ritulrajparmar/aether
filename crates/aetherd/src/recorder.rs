//! Flight recorder: one SQLite row per proxied request. Writes happen on a dedicated thread
//! (rusqlite is synchronous); reads open a separate WAL connection.

use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

#[derive(Debug, Clone, Serialize)]
pub struct RequestRecord {
    pub ts_ms: i64,
    pub client: String,
    pub method: String,
    pub path: String,
    pub model: Option<String>,
    pub stream: bool,
    pub status: u16,
    pub prompt_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    pub cached_tokens: Option<i64>,
    pub finish_reason: Option<String>,
    pub tool_calls: u32,
    pub tool_calls_valid: Option<bool>,
    pub ttft_ms: Option<i64>,
    pub total_ms: i64,
    pub decode_tps: Option<f64>,
    pub completed: bool,
    pub warnings: Vec<String>,
    /// Scheduling class used for this request (None when not scheduled, e.g. GET /v1/models).
    pub priority: Option<String>,
    /// Time spent waiting for a slot in Aether's queue.
    pub queue_ms: Option<i64>,
    /// The model's per-slot context size, when known (F-38).
    pub n_ctx: Option<i64>,
}

const SCHEMA_VERSION: i64 = 3;

/// Default `prompt_cache_miss` window.
pub const DEFAULT_CACHE_WINDOW: std::time::Duration = std::time::Duration::from_secs(600);

fn open(path: &Path) -> Result<Connection> {
    let c = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
    c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000;")?;
    Ok(c)
}

pub fn migrate(c: &Connection) -> Result<()> {
    let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if v < 1 {
        c.execute_batch(
            "CREATE TABLE IF NOT EXISTS requests(
                id INTEGER PRIMARY KEY,
                ts_ms INTEGER NOT NULL,
                client TEXT NOT NULL,
                method TEXT NOT NULL,
                path TEXT NOT NULL,
                model TEXT,
                stream INTEGER NOT NULL,
                status INTEGER NOT NULL,
                prompt_tokens INTEGER,
                completion_tokens INTEGER,
                cached_tokens INTEGER,
                finish_reason TEXT,
                tool_calls INTEGER NOT NULL DEFAULT 0,
                tool_calls_valid INTEGER,
                ttft_ms INTEGER,
                total_ms INTEGER NOT NULL,
                decode_tps REAL,
                completed INTEGER NOT NULL,
                warnings TEXT NOT NULL DEFAULT '[]'
            );
            CREATE INDEX IF NOT EXISTS requests_ts ON requests(ts_ms);",
        )?;
    }
    if v < 2 {
        c.execute_batch(
            "ALTER TABLE requests ADD COLUMN priority TEXT;
             ALTER TABLE requests ADD COLUMN queue_ms INTEGER;",
        )?;
    }
    if v < 3 {
        c.execute_batch("ALTER TABLE requests ADD COLUMN n_ctx INTEGER;")?;
    }
    c.execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION}"))?;
    Ok(())
}

#[derive(Clone)]
pub struct Recorder {
    tx: Option<mpsc::SyncSender<RequestRecord>>,
    db: PathBuf,
    /// History for `prompt_cache_miss` (kept even when recording is disabled, for the header).
    cache: std::sync::Arc<crate::signals::CacheTracker>,
}

impl Recorder {
    pub fn disabled(db: PathBuf) -> Self {
        Recorder {
            tx: None,
            db,
            cache: std::sync::Arc::new(crate::signals::CacheTracker::new(DEFAULT_CACHE_WINDOW)),
        }
    }

    /// Replace the `prompt_cache_miss` window (default 10 minutes).
    pub fn with_cache_window(mut self, window: std::time::Duration) -> Self {
        self.cache = std::sync::Arc::new(crate::signals::CacheTracker::new(window));
        self
    }

    pub fn cache(&self) -> &crate::signals::CacheTracker {
        &self.cache
    }

    pub fn start(db: PathBuf, max_rows: u64) -> Result<Self> {
        let conn = open(&db)?;
        migrate(&conn)?;
        let (tx, rx) = mpsc::sync_channel::<RequestRecord>(4096);
        std::thread::Builder::new()
            .name("aether-recorder".into())
            .spawn(move || {
                let mut n: u64 = 0;
                for r in rx {
                    if let Err(e) = insert(&conn, &r) {
                        tracing::warn!("recorder insert failed: {e:#}");
                    }
                    n += 1;
                    if n.is_multiple_of(1000) {
                        let _ = conn.execute(
                            "DELETE FROM requests WHERE id <= (SELECT MAX(id) FROM requests) - ?1",
                            params![max_rows as i64],
                        );
                    }
                }
            })?;
        Ok(Recorder {
            tx: Some(tx),
            db,
            cache: std::sync::Arc::new(crate::signals::CacheTracker::new(DEFAULT_CACHE_WINDOW)),
        })
    }

    /// Never blocks the request path: if the queue is full the record is dropped and logged.
    pub fn record(&self, r: RequestRecord) {
        if let Some(tx) = &self.tx
            && tx.try_send(r).is_err()
        {
            tracing::warn!("recorder queue full; dropping record");
        }
    }

    pub fn recent(&self, limit: u32) -> Result<Vec<serde_json::Value>> {
        if self.tx.is_none() || !self.db.exists() {
            return Ok(vec![]);
        }
        let c = open(&self.db)?;
        let mut st = c.prepare(
            "SELECT id, ts_ms, client, method, path, model, stream, status, prompt_tokens, completion_tokens,
                    cached_tokens, finish_reason, tool_calls, tool_calls_valid, ttft_ms, total_ms, decode_tps,
                    completed, warnings, priority, queue_ms, n_ctx
             FROM requests ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = st.query_map(params![limit.min(1000)], |r| {
            Ok(serde_json::json!({
                "id": r.get::<_, i64>(0)?,
                "ts_ms": r.get::<_, i64>(1)?,
                "client": r.get::<_, String>(2)?,
                "method": r.get::<_, String>(3)?,
                "path": r.get::<_, String>(4)?,
                "model": r.get::<_, Option<String>>(5)?,
                "stream": r.get::<_, bool>(6)?,
                "status": r.get::<_, i64>(7)?,
                "prompt_tokens": r.get::<_, Option<i64>>(8)?,
                "completion_tokens": r.get::<_, Option<i64>>(9)?,
                "cached_tokens": r.get::<_, Option<i64>>(10)?,
                "finish_reason": r.get::<_, Option<String>>(11)?,
                "tool_calls": r.get::<_, i64>(12)?,
                "tool_calls_valid": r.get::<_, Option<bool>>(13)?,
                "ttft_ms": r.get::<_, Option<i64>>(14)?,
                "total_ms": r.get::<_, i64>(15)?,
                "decode_tps": r.get::<_, Option<f64>>(16)?,
                "completed": r.get::<_, bool>(17)?,
                "warnings": serde_json::from_str::<serde_json::Value>(&r.get::<_, String>(18)?).unwrap_or_default(),
                "priority": r.get::<_, Option<String>>(19)?,
                "queue_ms": r.get::<_, Option<i64>>(20)?,
                "n_ctx": r.get::<_, Option<i64>>(21)?,
            }))
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }
}

fn insert(c: &Connection, r: &RequestRecord) -> Result<()> {
    c.execute(
        "INSERT INTO requests(ts_ms, client, method, path, model, stream, status, prompt_tokens, completion_tokens,
            cached_tokens, finish_reason, tool_calls, tool_calls_valid, ttft_ms, total_ms, decode_tps, completed, warnings,
            priority, queue_ms, n_ctx)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21)",
        params![
            r.ts_ms,
            r.client,
            r.method,
            r.path,
            r.model,
            r.stream,
            r.status,
            r.prompt_tokens,
            r.completion_tokens,
            r.cached_tokens,
            r.finish_reason,
            r.tool_calls,
            r.tool_calls_valid,
            r.ttft_ms,
            r.total_ms,
            r.decode_tps,
            r.completed,
            serde_json::to_string(&r.warnings)?,
            r.priority,
            r.queue_ms,
            r.n_ctx,
        ],
    )?;
    Ok(())
}
