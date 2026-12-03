//! Daemon configuration (`config.toml` under the Aether root). Every field has a safe default.
//!
//! IMPORTANT: llama-server flags change frequently. Only flags recorded as VERIFIED in
//! docs/FACTS.md are emitted by default; anything else goes through `engine.extra_args`.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Ports we refuse to default to because popular local-AI tools already use them:
/// llama-server (8080 legacy, 9931 new), LM Studio 1234, Ollama 11434, Jan 1337,
/// oMLX/mlx 8000, KoboldCpp 5001.
pub const AVOID_PORTS: &[u16] = &[8080, 9931, 1234, 11434, 1337, 8000, 5001];
pub const DEFAULT_GATEWAY_PORT: u16 = 47615;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Loopback port for the Aether gateway (the only port clients should use).
    pub gateway_port: u16,
    /// Use an already-running OpenAI-compatible server (e.g. Llama App, oMLX, a manual
    /// llama-server) instead of supervising one. Example: "http://127.0.0.1:9931".
    pub upstream_override: Option<String>,
    /// API key for `upstream_override`, if it needs one.
    pub upstream_override_key: Option<String>,
    pub engine: EngineConfig,
    pub recorder: RecorderConfig,
    pub scheduler: SchedulerSection,
    pub engine_log: crate::rotlog::LogFileConfig,
    /// `[[models]]`: router presets, written to `<root>/models.ini` at startup (see presets.rs).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<crate::presets::ModelEntry>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            gateway_port: DEFAULT_GATEWAY_PORT,
            upstream_override: None,
            upstream_override_key: None,
            engine: EngineConfig::default(),
            recorder: RecorderConfig::default(),
            scheduler: SchedulerSection::default(),
            engine_log: crate::rotlog::LogFileConfig::default(),
            models: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyMode {
    /// `--api-key-file <path>` (preferred: key never appears in `ps`). VERIFY in FACTS.md.
    File,
    /// `--api-key <key>` (visible to local users via `ps`).
    Arg,
    /// No key on the engine. Only acceptable on a single-user machine; the engine still binds
    /// to 127.0.0.1 and is reached only through the authenticated gateway.
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EngineConfig {
    /// Path to llama-server. Use a pinned official release (see engines.lock), not Homebrew,
    /// for anything you distribute.
    pub binary: PathBuf,
    /// `--models-preset <ini>` (router presets). Defaults to <root>/models.ini if it exists.
    pub models_preset: Option<PathBuf>,
    /// `--models-dir <dir>`
    pub models_dir: Option<PathBuf>,
    /// `--models-max <n>` (router LRU cap; upstream default 4)
    pub models_max: Option<u32>,
    /// `--sleep-idle-seconds <n>`
    pub sleep_idle_seconds: Option<u64>,
    /// `--metrics` (Prometheus endpoint on the engine)
    pub metrics: bool,
    pub api_key_mode: ApiKeyMode,
    /// `--cors-origins <value>` (comma-separated). Unset means `http://127.0.0.1:<gateway_port>`:
    /// the engine defaults to `*` (F-07), and router children inherit this flag but not the API
    /// key (F-22). Set `"*"` only if you know why.
    pub cors_origins: Option<String>,
    /// Appended verbatim, after every generated flag. Nothing in llama.cpp is hidden.
    pub extra_args: Vec<String>,
    /// Max seconds to wait for `/health` to return 200 after spawn.
    pub startup_timeout_secs: u64,
    /// SIGTERM grace period before SIGKILL.
    pub stop_grace_secs: u64,
    /// Max restart backoff after crashes.
    pub max_backoff_secs: u64,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            binary: PathBuf::from("llama-server"),
            models_preset: None,
            models_dir: None,
            models_max: None,
            sleep_idle_seconds: Some(900),
            metrics: true,
            api_key_mode: ApiKeyMode::File,
            cors_origins: None,
            extra_args: Vec::new(),
            startup_timeout_secs: 120,
            stop_grace_secs: 10,
            max_backoff_secs: 60,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecorderConfig {
    pub enabled: bool,
    /// Max rows kept; oldest are pruned.
    pub max_rows: u64,
    /// `prompt_cache_miss` looks back this many seconds for the same client and model.
    pub cache_window_secs: u64,
}

impl Default for RecorderConfig {
    fn default() -> Self {
        RecorderConfig {
            enabled: true,
            max_rows: 100_000,
            cache_window_secs: crate::recorder::DEFAULT_CACHE_WINDOW.as_secs(),
        }
    }
}

/// Priority admission (HANDOFF.md Phase 1 item 2). See `scheduler.rs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SchedulerSection {
    /// Slots per model until the engine reports the real count (b12774 default: 4, F-10).
    pub default_slots: u32,
    /// Slots per model kept free of agent/batch requests.
    pub reserve_interactive: u32,
    /// Max seconds a request waits for a slot before 503.
    pub queue_timeout_secs: u64,
    /// Read each loaded model's slot count from `/slots?model=` (only once `/models` says it is
    /// loaded: the query autoloads otherwise, F-25).
    pub discover_slots: bool,
}

impl Default for SchedulerSection {
    fn default() -> Self {
        let d = crate::scheduler::SchedulerConfig::default();
        SchedulerSection {
            default_slots: d.default_slots,
            reserve_interactive: d.reserve_interactive,
            queue_timeout_secs: d.queue_timeout.as_secs(),
            discover_slots: d.discover_slots,
        }
    }
}

impl SchedulerSection {
    pub fn runtime(&self) -> crate::scheduler::SchedulerConfig {
        crate::scheduler::SchedulerConfig {
            default_slots: self.default_slots.max(1),
            reserve_interactive: self.reserve_interactive,
            queue_timeout: std::time::Duration::from_secs(self.queue_timeout_secs.max(1)),
            discover_slots: self.discover_slots,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Config::default());
        }
        let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let cfg: Config = toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Engine config with daemon-level defaults filled in. Use this, not `self.engine`, to build
    /// the llama-server command line.
    pub fn resolved_engine(&self) -> EngineConfig {
        let mut e = self.engine.clone();
        if e.cors_origins.is_none() {
            // A single origin: b12774 matches a comma list correctly but echoes the whole list
            // as one (invalid) Access-Control-Allow-Origin value (F-07). The gateway strips
            // Origin before forwarding, so the engine never needs more than this.
            e.cors_origins = Some(crate::auth::loopback_origins(self.gateway_port)[0].clone());
        }
        e
    }

    pub fn validate(&self) -> Result<()> {
        if self.gateway_port == 0 {
            anyhow::bail!("gateway_port must be non-zero");
        }
        if let Some(u) = &self.upstream_override
            && !(u.starts_with("http://127.0.0.1")
                || u.starts_with("http://localhost")
                || u.starts_with("http://[::1]"))
        {
            anyhow::bail!("upstream_override must be a loopback http URL, got {u}");
        }
        self.engine_log.validate()?;
        crate::presets::validate(&self.models)?;
        if !self.models.is_empty() && self.engine.models_preset.is_some() {
            anyhow::bail!("set either [[models]] or engine.models_preset, not both");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_port_avoids_known_tools() {
        assert!(!AVOID_PORTS.contains(&DEFAULT_GATEWAY_PORT));
    }

    #[test]
    fn unknown_keys_rejected() {
        assert!(toml::from_str::<Config>("gateway_prot = 1").is_err());
    }

    // F-07 (VERIFIED, raw-20261202T155033/cors.txt): the engine's default CORS is `*` and it
    // reflects any Origin. Router children inherit --cors-origins but NOT the API key (F-22), so
    // the default must be the gateway's own loopback origins.
    #[test]
    fn engine_cors_defaults_to_gateway_loopback_origins() {
        let c = Config {
            gateway_port: 47615,
            ..Default::default()
        };
        let e = c.resolved_engine();
        assert_eq!(
            e.cors_origins.as_deref(),
            Some("http://127.0.0.1:47615"),
            "one origin: b12774 echoes a comma list verbatim as an invalid Access-Control-Allow-Origin"
        );
    }

    #[test]
    fn engine_cors_explicit_value_kept() {
        let mut c = Config::default();
        c.engine.cors_origins = Some("http://127.0.0.1:3000".into());
        assert_eq!(
            c.resolved_engine().cors_origins.as_deref(),
            Some("http://127.0.0.1:3000")
        );
    }

    #[test]
    fn non_loopback_upstream_rejected() {
        let c = Config {
            upstream_override: Some("http://10.0.0.5:8080".into()),
            ..Default::default()
        };
        assert!(c.validate().is_err());
    }
}
