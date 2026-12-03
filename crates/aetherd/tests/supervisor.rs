//! Supervisor gate tests (HANDOFF.md, Gate 1): readiness, whole-process-group cleanup,
//! SIGKILL escalation, stale-process sweep after a daemon crash, drained pipes.

use aetherd::config::{ApiKeyMode, EngineConfig};
use aetherd::paths::Paths;
use aetherd::supervisor::{self, EngineState};
use nix::sys::signal::kill;
use nix::unistd::Pid;
use std::path::PathBuf;
use std::time::Duration;

fn fake_engine() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_aetherd-fake-engine"))
}

fn alive(pid: i32) -> bool {
    // Zombies still answer kill(0); treat "Z" state as dead.
    if kill(Pid::from_raw(pid), None).is_err() {
        return false;
    }
    let out = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&out.stdout);
    !stat.trim().is_empty() && !stat.trim().starts_with('Z')
}

async fn wait_ready(h: &supervisor::SupervisorHandle) -> (u32, String) {
    let mut rx = h.state.clone();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let EngineState::Ready { pid, base_url } = &*rx.borrow() {
            return (*pid, base_url.clone());
        }
        if tokio::time::timeout_at(deadline, rx.changed()).await.is_err() {
            panic!(
                "engine never became ready: {:?}; logs: {:?}",
                *rx.borrow(),
                h.logs.tail(5)
            );
        }
    }
}

async fn wait_dead(pid: i32) -> bool {
    for _ in 0..100 {
        if !alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

fn cfg(grace: u64) -> EngineConfig {
    EngineConfig {
        binary: fake_engine(),
        api_key_mode: ApiKeyMode::File,
        stop_grace_secs: grace,
        startup_timeout_secs: 15,
        ..Default::default()
    }
}

#[tokio::test]
async fn starts_ready_and_stops_whole_group() {
    let d = tempfile::tempdir().unwrap();
    let gc_file = d.path().join("gc.pid");
    let paths = Paths::from_root(d.path());
    let mut c = cfg(5);
    c.extra_args = vec!["--fake-gc-pidfile".into(), gc_file.display().to_string()];
    let h = supervisor::spawn(c, paths.clone()).unwrap();
    let (pid, base) = wait_ready(&h).await;
    assert!(base.starts_with("http://127.0.0.1:"));
    assert!(
        !base.ends_with(":8080") && !base.ends_with(":8081"),
        "no hard-coded ports"
    );
    assert!(paths.engine_pid.exists());
    // logs were drained despite invalid UTF-8 and >64 KiB of output
    assert!(h.logs.tail(5000).len() > 1000);

    let gc: i32 = std::fs::read_to_string(&gc_file).unwrap().trim().parse().unwrap();
    assert!(alive(pid as i32) && alive(gc));
    h.shutdown().await;
    assert!(wait_dead(pid as i32).await, "engine survived shutdown");
    assert!(wait_dead(gc).await, "grandchild (router child) survived shutdown");
    assert!(!paths.engine_pid.exists());
}

#[tokio::test]
async fn escalates_to_sigkill_when_sigterm_ignored() {
    let d = tempfile::tempdir().unwrap();
    let paths = Paths::from_root(d.path());
    let mut c = cfg(1);
    c.extra_args = vec!["--fake-ignore-sigterm".into()];
    let h = supervisor::spawn(c, paths).unwrap();
    let (pid, _) = wait_ready(&h).await;
    let t0 = std::time::Instant::now();
    h.shutdown().await;
    assert!(wait_dead(pid as i32).await);
    assert!(
        t0.elapsed() >= Duration::from_millis(900),
        "should have waited the grace period first"
    );
}

#[tokio::test]
async fn sweeps_stale_engine_left_by_crashed_daemon() {
    let d = tempfile::tempdir().unwrap();
    let paths = Paths::from_root(d.path());
    paths.ensure().unwrap();
    // Simulate a crashed daemon: an engine in its own group plus a pid file, no supervisor.
    let mut cmd = std::process::Command::new(fake_engine());
    use std::os::unix::process::CommandExt;
    cmd.args(["--port", "0"])
        .process_group(0)
        .stderr(std::process::Stdio::null());
    let orphan = cmd.spawn().unwrap();
    let opid = orphan.id() as i32;
    std::fs::write(&paths.engine_pid, format!("{opid}\n")).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(alive(opid));

    let h = supervisor::spawn(cfg(5), paths).unwrap();
    assert!(wait_dead(opid).await, "stale engine was not swept");
    let _ = wait_ready(&h).await;
    h.shutdown().await;
    drop(orphan);
}

#[test]
fn sweep_never_kills_unrelated_process() {
    let d = tempfile::tempdir().unwrap();
    let pidf = d.path().join("engine.pid");
    let mut unrelated = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    std::fs::write(&pidf, unrelated.id().to_string()).unwrap();
    supervisor::sweep_stale(&pidf, &PathBuf::from("/opt/llama/llama-server"));
    assert!(
        alive(unrelated.id() as i32),
        "sweep must only kill processes running the engine binary"
    );
    unrelated.kill().unwrap();
    unrelated.wait().unwrap();
}

/// Phase 1 item 6: engine output also goes to a rotating file, logs/engine.log (0600).
#[tokio::test]
async fn engine_output_goes_to_rotating_log_file() {
    use aetherd::rotlog::LogFileConfig;
    let d = tempfile::tempdir().unwrap();
    let paths = Paths::from_root(d.path());
    // Small files so the fake engine's ~150 KiB of output must rotate.
    let logcfg = LogFileConfig {
        enabled: true,
        max_bytes: 32 * 1024,
        keep: 2,
    };
    let h = supervisor::spawn_with_logs(cfg(5), paths.clone(), logcfg).unwrap();
    wait_ready(&h).await;
    let log = paths.logs_dir.join("engine.log");
    let mut text = String::new();
    for _ in 0..200 {
        text = std::fs::read_to_string(&log).unwrap_or_default();
        if text.contains("listening on") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let ring = h.logs.tail(5000);
    h.shutdown().await;

    assert!(
        ring.iter().any(|l| l.contains("listening on")),
        "the ring still gets every line"
    );
    assert!(
        text.contains("listening on"),
        "latest output is in engine.log: {text:.300}"
    );
    let line = text.lines().find(|l| l.contains("listening on")).unwrap();
    // "<RFC 3339 UTC> err <line>"
    let (ts, rest) = line.split_once(' ').unwrap();
    assert!(
        ts.len() == 24 && ts.ends_with('Z') && ts.as_bytes()[10] == b'T',
        "{line}"
    );
    assert!(rest.starts_with("err "), "{line}");

    assert!(paths.logs_dir.join("engine.log.1").exists(), "rotated");
    assert!(paths.logs_dir.join("engine.log.2").exists(), "rotated twice");
    assert!(!paths.logs_dir.join("engine.log.3").exists(), "keep = 2 is honoured");
    for f in ["engine.log", "engine.log.1", "engine.log.2"] {
        let m = std::fs::metadata(paths.logs_dir.join(f)).unwrap();
        assert!(m.len() <= 32 * 1024, "{f} is {} bytes", m.len());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(m.permissions().mode() & 0o777, 0o600, "{f}");
    }
}

/// An unopenable log file is a warning: the engine still starts and the ring still fills.
#[tokio::test]
async fn unwritable_engine_log_does_not_stop_the_engine() {
    let d = tempfile::tempdir().unwrap();
    let paths = Paths::from_root(d.path());
    paths.ensure().unwrap();
    std::fs::create_dir(paths.logs_dir.join("engine.log")).unwrap(); // a dir: open fails
    let h = supervisor::spawn_with_logs(cfg(5), paths, Default::default()).unwrap();
    wait_ready(&h).await;
    assert!(h.logs.tail(5000).len() > 1000);
    h.shutdown().await;
}
