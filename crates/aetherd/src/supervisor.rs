//! Supervises exactly ONE router-mode llama-server.
//!
//! Fixes the lifecycle bugs in the original handoff:
//! * child runs in its own process group; stop = SIGTERM to the group -> grace -> SIGKILL -> wait
//! * `kill_on_drop(true)` as a last resort
//! * PID file + stale-process sweep at start-up (macOS has no PR_SET_PDEATHSIG)
//! * stdout AND stderr are always drained (byte-wise, tolerant of invalid UTF-8)
//! * readiness is published through a `watch` channel; no lock is ever held across `.await`
//! * crashes restart with exponential backoff
//! * engine port is chosen dynamically on 127.0.0.1 (never a hard-coded 8080/8081)

use crate::config::{ApiKeyMode, EngineConfig};
use crate::logring::LogRing;
use crate::paths::Paths;
use crate::rotlog::{LogFile, LogFileConfig};
use anyhow::{Context, Result};
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use serde::Serialize;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch};

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum EngineState {
    Stopped,
    Starting { pid: u32, attempt: u32 },
    Ready { pid: u32, base_url: String },
    Failed { reason: String, attempt: u32 },
}

/// Build the llama-server argument list. Pure function: unit-tested and printable via
/// `aetherd print-args` so the exact command line is always inspectable.
pub fn build_args(cfg: &EngineConfig, port: u16, key_file: &Path, key: &str, default_preset: &Path) -> Vec<String> {
    let mut a: Vec<String> = vec!["--host".into(), "127.0.0.1".into(), "--port".into(), port.to_string()];
    match cfg.api_key_mode {
        ApiKeyMode::File => a.extend(["--api-key-file".into(), key_file.display().to_string()]),
        ApiKeyMode::Arg => a.extend(["--api-key".into(), key.to_string()]),
        ApiKeyMode::None => {}
    }
    // Router mode: NO -m/--model. Models come from presets / models dir / HF cache.
    let preset = cfg
        .models_preset
        .clone()
        .or_else(|| default_preset.exists().then(|| default_preset.to_path_buf()));
    if let Some(p) = preset {
        a.extend(["--models-preset".into(), p.display().to_string()]);
    }
    if let Some(d) = &cfg.models_dir {
        a.extend(["--models-dir".into(), d.display().to_string()]);
    }
    if let Some(n) = cfg.models_max {
        a.extend(["--models-max".into(), n.to_string()]);
    }
    if let Some(s) = cfg.sleep_idle_seconds {
        a.extend(["--sleep-idle-seconds".into(), s.to_string()]);
    }
    if cfg.metrics {
        a.push("--metrics".into());
    }
    if let Some(c) = &cfg.cors_origins {
        a.extend(["--cors-origins".into(), c.clone()]);
    }
    a.extend(cfg.extra_args.iter().cloned());
    a
}

/// Handle owned by the daemon. Dropping it does not stop the engine; call `shutdown`.
pub struct SupervisorHandle {
    pub state: watch::Receiver<EngineState>,
    pub logs: LogRing,
    pub api_key: String,
    shutdown_tx: mpsc::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

impl SupervisorHandle {
    /// Graceful stop: SIGTERM -> grace -> SIGKILL, then wait for the monitor task.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(()).await;
        let _ = self.task.await;
    }
}

/// `spawn_with_logs` with the default `[engine_log]` settings.
pub fn spawn(cfg: EngineConfig, paths: Paths) -> Result<SupervisorHandle> {
    spawn_with_logs(cfg, paths, LogFileConfig::default())
}

/// Start supervising. Engine output always goes to the in-memory ring and, when enabled, to the
/// rotating `logs/engine.log`. A log file that can't be opened is a warning, not an error.
pub fn spawn_with_logs(cfg: EngineConfig, paths: Paths, log_cfg: LogFileConfig) -> Result<SupervisorHandle> {
    paths.ensure()?;
    let file = if log_cfg.enabled {
        let p = paths.logs_dir.join("engine.log");
        match LogFile::start(p.clone(), &log_cfg) {
            Ok(f) => Some(f),
            Err(e) => {
                tracing::warn!("engine log file {} disabled: {e}", p.display());
                None
            }
        }
    } else {
        None
    };
    let api_key = crate::auth::random_hex(32)?;
    crate::paths::write_private(&paths.engine_key, api_key.as_bytes())?;
    sweep_stale(&paths.engine_pid, &cfg.binary);

    let (state_tx, state_rx) = watch::channel(EngineState::Stopped);
    let (shutdown_tx, shutdown_rx) = mpsc::channel(1);
    let logs = EngineLogs {
        ring: LogRing::new(5000),
        file,
    };
    let ring = logs.ring.clone();
    let task = tokio::spawn(monitor(cfg, paths, api_key.clone(), state_tx, shutdown_rx, logs));
    Ok(SupervisorHandle {
        state: state_rx,
        logs: ring,
        api_key,
        shutdown_tx,
        task,
    })
}

async fn monitor(
    cfg: EngineConfig,
    paths: Paths,
    api_key: String,
    state_tx: watch::Sender<EngineState>,
    mut shutdown_rx: mpsc::Receiver<()>,
    logs: EngineLogs,
) {
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .build()
        .expect("reqwest client");
    let mut attempt: u32 = 0;
    loop {
        attempt += 1;
        let (mut child, pid, base_url) = match launch(&cfg, &paths, &api_key, &logs) {
            Ok(v) => v,
            Err(e) => {
                let reason = format!("spawn failed: {e:#}");
                tracing::error!("{reason}");
                state_tx.send_replace(EngineState::Failed { reason, attempt });
                if wait_backoff_or_shutdown(&cfg, attempt, &mut shutdown_rx).await {
                    state_tx.send_replace(EngineState::Stopped);
                    return;
                }
                continue;
            }
        };
        state_tx.send_replace(EngineState::Starting { pid, attempt });
        let health = tokio::spawn(wait_healthy(
            http.clone(),
            base_url.clone(),
            pid,
            Duration::from_secs(cfg.startup_timeout_secs),
            state_tx.clone(),
        ));

        tokio::select! {
            status = child.wait() => {
                health.abort();
                let was_ready = matches!(*state_tx.borrow(), EngineState::Ready { .. });
                // Reap the rest of the group (router children) before restarting.
                let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGKILL);
                let _ = std::fs::remove_file(&paths.engine_pid);
                let tail = logs.ring.tail(5).join(" | ");
                let reason = format!("llama-server exited: {status:?}; last log: {tail}");
                tracing::error!("{reason}");
                state_tx.send_replace(EngineState::Failed { reason, attempt });
                // An engine that had become Ready restarts quickly; crash loops back off.
                if was_ready {
                    attempt = 0;
                }
                if wait_backoff_or_shutdown(&cfg, attempt, &mut shutdown_rx).await {
                    state_tx.send_replace(EngineState::Stopped);
                    return;
                }
            }
            _ = shutdown_rx.recv() => {
                health.abort();
                stop_child(&mut child, pid, Duration::from_secs(cfg.stop_grace_secs)).await;
                let _ = std::fs::remove_file(&paths.engine_pid);
                state_tx.send_replace(EngineState::Stopped);
                return;
            }
        }
    }
}

/// Returns true if a shutdown was requested during the backoff.
async fn wait_backoff_or_shutdown(cfg: &EngineConfig, attempt: u32, rx: &mut mpsc::Receiver<()>) -> bool {
    let secs = (1u64 << attempt.min(6)).min(cfg.max_backoff_secs.max(1));
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_secs(secs)) => false,
        _ = rx.recv() => true,
    }
}

fn pick_free_port() -> Result<u16> {
    // Small TOCTOU window between drop and llama-server's bind; a failed bind surfaces as an
    // engine exit and is retried with a new port by the monitor loop.
    let l = std::net::TcpListener::bind("127.0.0.1:0").context("bind ephemeral port")?;
    Ok(l.local_addr()?.port())
}

fn launch(cfg: &EngineConfig, paths: &Paths, api_key: &str, logs: &EngineLogs) -> Result<(Child, u32, String)> {
    let port = pick_free_port()?;
    let args = build_args(cfg, port, &paths.engine_key, api_key, &paths.default_preset);
    tracing::info!(binary = %cfg.binary.display(), ?args, "starting llama-server");
    let mut cmd = Command::new(&cfg.binary);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0) // own group: we can signal the engine AND its router children together
        .kill_on_drop(true);
    let mut child = cmd.spawn().with_context(|| format!("spawn {}", cfg.binary.display()))?;
    let pid = child.id().context("child has no pid")?;
    crate::paths::write_private(&paths.engine_pid, format!("{pid}\n").as_bytes())?;
    if let Some(out) = child.stdout.take() {
        tokio::spawn(drain(out, logs.clone(), "out"));
    }
    if let Some(err) = child.stderr.take() {
        tokio::spawn(drain(err, logs.clone(), "err"));
    }
    Ok((child, pid, format!("http://127.0.0.1:{port}")))
}

/// Where drained engine output goes.
#[derive(Clone)]
struct EngineLogs {
    ring: LogRing,
    file: Option<LogFile>,
}

/// Read lines as raw bytes so invalid UTF-8 never stops the drain (a stopped drain fills the
/// ~64 KiB pipe buffer and freezes llama-server).
async fn drain<R: AsyncRead + Unpin>(r: R, logs: EngineLogs, stream: &'static str) {
    let mut reader = BufReader::new(r);
    let mut buf = Vec::with_capacity(1024);
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                tracing::debug!(target: "engine", stream, "{line}");
                if let Some(f) = &logs.file {
                    f.send(stream, &line); // never blocks
                }
                logs.ring.push(line);
            }
        }
    }
}

async fn wait_healthy(
    http: reqwest::Client,
    base_url: String,
    pid: u32,
    timeout: Duration,
    state_tx: watch::Sender<EngineState>,
) {
    let deadline = tokio::time::Instant::now() + timeout;
    let url = format!("{base_url}/health");
    while tokio::time::Instant::now() < deadline {
        if let Ok(r) = http.get(&url).timeout(Duration::from_secs(2)).send().await
            && r.status().is_success()
        {
            state_tx.send_replace(EngineState::Ready { pid, base_url });
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    // Timed out: kill the group; the monitor sees the exit and restarts with backoff.
    tracing::error!("llama-server did not become healthy within {timeout:?}; killing");
    let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGKILL);
}

/// SIGTERM the whole process group, wait `grace`, then SIGKILL; always reap.
pub async fn stop_child(child: &mut Child, pid: u32, grace: Duration) {
    let pg = Pid::from_raw(pid as i32);
    let _ = killpg(pg, Signal::SIGTERM);
    if tokio::time::timeout(grace, child.wait()).await.is_err() {
        tracing::warn!(pid, "llama-server ignored SIGTERM for {grace:?}; sending SIGKILL");
    }
    // Kill the group even if the leader exited: router children may still be alive.
    let _ = killpg(pg, Signal::SIGKILL);
    let _ = child.wait().await;
}

/// Kill an engine left behind by a previous aetherd that crashed or was `kill -9`ed.
/// Only kills if the PID still runs a command whose name matches our engine binary.
pub fn sweep_stale(pid_file: &Path, binary: &Path) {
    let Ok(text) = std::fs::read_to_string(pid_file) else {
        return;
    };
    let _ = std::fs::remove_file(pid_file);
    let Ok(pid) = text.trim().parse::<i32>() else { return };
    if pid <= 1 || kill(Pid::from_raw(pid), None).is_err() {
        return;
    }
    let name = binary
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let cmdline = std::process::Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    if name.is_empty() || !cmdline.contains(&name) {
        tracing::warn!(pid, %cmdline, "stale pid file points at an unrelated process; not killing");
        return;
    }
    tracing::warn!(pid, "killing stale engine process group from a previous run");
    let pg = Pid::from_raw(pid);
    let _ = killpg(pg, Signal::SIGTERM);
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(100));
        if kill(pg, None).is_err() {
            return;
        }
    }
    let _ = killpg(pg, Signal::SIGKILL);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn args_router_mode_secure_defaults() {
        let cfg = EngineConfig::default();
        let a = build_args(&cfg, 40001, Path::new("/k"), "secret", Path::new("/nonexistent.ini"));
        let s = a.join(" ");
        assert!(s.starts_with("--host 127.0.0.1 --port 40001"));
        assert!(s.contains("--api-key-file /k"));
        assert!(!s.contains("secret"), "key must not leak into argv in File mode");
        assert!(
            !a.iter().any(|x| x == "-m" || x == "--model"),
            "router mode has no model arg"
        );
        assert!(s.contains("--sleep-idle-seconds 900"));
        assert!(s.contains("--metrics"));
        // build_args emits only what it is given; the loopback default comes from
        // Config::resolved_engine (tested in config.rs).
        assert!(!s.contains("--cors-origins"));
        let cfg = EngineConfig {
            cors_origins: Some("http://127.0.0.1:1".into()),
            ..Default::default()
        };
        let a = build_args(&cfg, 1, Path::new("/k"), "k", Path::new("/x"));
        assert!(a.join(" ").contains("--cors-origins http://127.0.0.1:1"));
    }

    #[test]
    fn args_extra_appended_last() {
        let cfg = EngineConfig {
            models_max: Some(2),
            extra_args: vec!["-fa".into(), "on".into()],
            models_preset: Some(PathBuf::from("/p.ini")),
            ..Default::default()
        };
        let a = build_args(&cfg, 1, Path::new("/k"), "k", Path::new("/x"));
        assert_eq!(&a[a.len() - 2..], &["-fa".to_string(), "on".to_string()]);
        assert!(a.join(" ").contains("--models-preset /p.ini --models-max 2"));
    }
}
