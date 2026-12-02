//! Filesystem layout. Everything lives under one root so the daemon is easy to inspect and wipe.
//!
//! macOS: ~/Library/Application Support/Aether
//! Linux: $XDG_DATA_HOME/aether (default ~/.local/share/aether)
//! Override: $AETHER_HOME

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Paths {
    pub root: PathBuf,
    pub run_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub config: PathBuf,
    pub token: PathBuf,
    pub engine_key: PathBuf,
    pub engine_pid: PathBuf,
    pub state: PathBuf,
    pub db: PathBuf,
    /// Client credentials (name, SHA-256 of token, priority). Separate from the prunable recorder DB.
    pub clients_db: PathBuf,
    pub default_preset: PathBuf,
}

impl Paths {
    pub fn from_root(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let run_dir = root.join("run");
        Paths {
            logs_dir: root.join("logs"),
            config: root.join("config.toml"),
            token: root.join("token"),
            engine_key: run_dir.join("engine.key"),
            engine_pid: run_dir.join("engine.pid"),
            state: run_dir.join("state.json"),
            db: root.join("aether.db"),
            clients_db: root.join("clients.db"),
            default_preset: root.join("models.ini"),
            run_dir,
            root,
        }
    }

    pub fn discover() -> Result<Self> {
        if let Some(h) = std::env::var_os("AETHER_HOME") {
            return Ok(Self::from_root(PathBuf::from(h)));
        }
        let home = std::env::var_os("HOME").context("HOME is not set")?;
        let home = Path::new(&home);
        let root = if cfg!(target_os = "macos") {
            home.join("Library/Application Support/Aether")
        } else if let Some(x) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            PathBuf::from(x).join("aether")
        } else {
            home.join(".local/share/aether")
        };
        Ok(Self::from_root(root))
    }

    /// Create directories with owner-only permissions.
    pub fn ensure(&self) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        for d in [&self.root, &self.run_dir, &self.logs_dir] {
            std::fs::create_dir_all(d).with_context(|| format!("create {}", d.display()))?;
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("chmod 700 {}", d.display()))?;
        }
        Ok(())
    }
}

/// Write a file atomically with mode 0600 (write temp + rename).
pub fn write_private(path: &Path, contents: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("open {}", tmp.display()))?;
        f.write_all(contents)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("rename to {}", path.display()))?;
    Ok(())
}
