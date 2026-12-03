//! `aetherd install-agent` / `uninstall-agent` (HANDOFF.md Phase 1 item 7): run aetherd as a
//! per-user service. macOS: a LaunchAgent in `~/Library/LaunchAgents` loaded into `gui/<uid>`.
//! Linux: a systemd user unit. The app bundle (Phase 5) switches to `SMAppService` (F-20).
//!
//! launchd facts this relies on: F-27 (bootstrap/bootout/print return codes), F-28 (KeepAlive
//! SuccessfulExit=false restarts after a crash, not after exit 0), F-29 (bootout is async and
//! SIGKILLs after ExitTimeOut), F-30 (launchd's minimal PATH).

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const LAUNCHD_LABEL: &str = "io.github.ritulrajparmar.aetherd";
pub const SYSTEMD_UNIT: &str = "aetherd.service";

/// Seconds added to the engine's stop grace so in-flight requests can finish on a stop.
pub const DRAIN_SECS: u64 = 30;

#[derive(Debug, Clone)]
pub struct AgentSpec {
    /// launchd label (the systemd unit name is fixed: `aetherd.service`).
    pub label: String,
    /// Absolute path of the aetherd binary; the service runs `<exe> run`.
    pub exe: PathBuf,
    /// Passed as `AETHER_HOME` when set (a non-default data directory).
    pub aether_home: Option<PathBuf>,
    /// Passed as `PATH` when set, so a bare `engine.binary` resolves (F-30).
    pub path_env: Option<String>,
    /// launchd stdout/stderr (systemd uses the journal).
    pub log_file: PathBuf,
    /// launchd `ExitTimeOut` / systemd `TimeoutStopSec`.
    pub exit_timeout_secs: u64,
}

pub fn default_spec(
    home: &Path,
    exe: PathBuf,
    aether_home: Option<PathBuf>,
    path_env: Option<String>,
    engine_stop_grace_secs: u64,
) -> AgentSpec {
    AgentSpec {
        label: LAUNCHD_LABEL.into(),
        exe,
        aether_home,
        path_env,
        log_file: home.join("Library/Logs/Aether/aetherd.log"),
        exit_timeout_secs: engine_stop_grace_secs + DRAIN_SECS,
    }
}

/// Where the service definition goes.
pub fn agent_file(home: &Path, xdg_config_home: Option<PathBuf>, spec: &AgentSpec) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/LaunchAgents").join(format!("{}.plist", spec.label))
    } else {
        xdg_config_home
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"))
            .join("systemd/user")
            .join(SYSTEMD_UNIT)
    }
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn xs(p: &Path) -> String {
    xml(&p.to_string_lossy())
}

pub fn launchd_plist(s: &AgentSpec) -> String {
    let mut env = String::new();
    if s.aether_home.is_some() || s.path_env.is_some() {
        env.push_str("  <key>EnvironmentVariables</key>\n  <dict>\n");
        if let Some(h) = &s.aether_home {
            env.push_str(&format!("    <key>AETHER_HOME</key>\n    <string>{}</string>\n", xs(h)));
        }
        if let Some(p) = &s.path_env {
            env.push_str(&format!("    <key>PATH</key>\n    <string>{}</string>\n", xml(p)));
        }
        env.push_str("  </dict>\n");
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- Written by `aetherd install-agent`. Remove with `aetherd uninstall-agent`. -->
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>run</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>ProcessType</key>
  <string>Adaptive</string>
  <key>ExitTimeOut</key>
  <integer>{timeout}</integer>
{env}  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#,
        label = xml(&s.label),
        exe = xs(&s.exe),
        timeout = s.exit_timeout_secs,
        log = xs(&s.log_file),
    )
}

/// Quote for a systemd unit value: `%` specifiers and C escapes are expanded in quoted words.
fn sd_quote(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '%' => o.push_str("%%"),
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            '\n' => o.push_str("\\n"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

pub fn systemd_unit(s: &AgentSpec) -> String {
    // `$` is also expanded in ExecStart (not in Environment=).
    let exe = sd_quote(&s.exe.to_string_lossy()).replace('$', "$$");
    let mut env = String::new();
    if let Some(h) = &s.aether_home {
        env.push_str(&format!(
            "Environment={}\n",
            sd_quote(&format!("AETHER_HOME={}", h.to_string_lossy()))
        ));
    }
    if let Some(p) = &s.path_env {
        env.push_str(&format!("Environment={}\n", sd_quote(&format!("PATH={p}"))));
    }
    format!(
        "# Written by `aetherd install-agent`. Remove with `aetherd uninstall-agent`.
[Unit]
Description=Aether local-AI control plane
After=network.target

[Service]
Type=exec
ExecStart={exe} run
{env}Restart=on-failure
RestartSec=2
KillMode=mixed
TimeoutStopSec={timeout}

[Install]
WantedBy=default.target
",
        timeout = s.exit_timeout_secs,
    )
}

/// Who loads the service definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manager {
    Launchd,
    Systemd,
    /// Write or remove the file only (`--no-load`, tests).
    FileOnly,
}

impl Manager {
    pub fn native() -> Manager {
        if cfg!(target_os = "macos") {
            Manager::Launchd
        } else {
            Manager::Systemd
        }
    }
}

fn domain() -> String {
    format!("gui/{}", nix::unistd::getuid())
}

fn run(cmd: &mut Command) -> Result<std::process::Output> {
    cmd.output().with_context(|| format!("run {cmd:?}"))
}

fn check(cmd: &mut Command) -> Result<()> {
    let o = run(cmd)?;
    if !o.status.success() {
        bail!(
            "{cmd:?} failed ({}): {}{}",
            o.status,
            String::from_utf8_lossy(&o.stdout).trim(),
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    Ok(())
}

/// launchd: `None` if not loaded, `Some(None)` loaded but not running, `Some(Some(pid))`.
/// systemd: `None` if inactive, `Some(Some(pid))` when running.
pub fn status(m: &Manager, s: &AgentSpec) -> Result<Option<Option<u32>>> {
    match m {
        Manager::FileOnly => Ok(None),
        Manager::Launchd => {
            let o = run(Command::new("launchctl").args(["print", &format!("{}/{}", domain(), s.label)]))?;
            if !o.status.success() {
                return Ok(None); // rc 113: not loaded (F-27)
            }
            let text = String::from_utf8_lossy(&o.stdout);
            let pid = text
                .lines()
                .filter_map(|l| l.strip_prefix("\tpid = "))
                .find_map(|v| v.trim().parse().ok());
            Ok(Some(pid))
        }
        Manager::Systemd => {
            let o =
                run(Command::new("systemctl").args(["--user", "show", "--property=MainPID", "--value", SYSTEMD_UNIT]))?;
            let pid: u32 = String::from_utf8_lossy(&o.stdout).trim().parse().unwrap_or(0);
            Ok((pid != 0).then_some(Some(pid)))
        }
    }
}

/// Stop and unload. bootout is asynchronous (F-29): wait until launchd forgets the label.
fn unload(m: &Manager, s: &AgentSpec) -> Result<()> {
    match m {
        Manager::FileOnly => Ok(()),
        Manager::Launchd => {
            if status(m, s)?.is_none() {
                return Ok(());
            }
            let _ = run(Command::new("launchctl").args(["bootout", &format!("{}/{}", domain(), s.label)]))?;
            let deadline = Instant::now() + Duration::from_secs(s.exit_timeout_secs + 5);
            while status(m, s)?.is_some() {
                if Instant::now() > deadline {
                    bail!("launchd still has {} after {}s", s.label, s.exit_timeout_secs + 5);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(())
        }
        Manager::Systemd => {
            // Fails harmlessly when the unit is unknown.
            let _ = run(Command::new("systemctl").args(["--user", "disable", "--now", SYSTEMD_UNIT]))?;
            Ok(())
        }
    }
}

fn load(m: &Manager, file: &Path) -> Result<()> {
    match m {
        Manager::FileOnly => Ok(()),
        Manager::Launchd => check(Command::new("launchctl").arg("bootstrap").arg(domain()).arg(file)),
        Manager::Systemd => {
            check(Command::new("systemctl").args(["--user", "daemon-reload"]))?;
            check(Command::new("systemctl").args(["--user", "enable", "--now", SYSTEMD_UNIT]))
        }
    }
}

/// Write `contents` to `file` (0644: launchd ignores group/world-writable agents) and (re)load
/// it. A loaded instance is stopped first, so a reinstall picks up the new definition.
pub fn install(m: &Manager, s: &AgentSpec, file: &Path, contents: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = file.parent().context("agent file has no parent")?;
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    if *m == Manager::Launchd
        && let Some(log_dir) = s.log_file.parent()
    {
        std::fs::create_dir_all(log_dir).with_context(|| format!("create {}", log_dir.display()))?;
    }
    unload(m, s)?;
    let tmp = file.with_extension("tmp");
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o644)
            .open(&tmp)
            .with_context(|| format!("open {}", tmp.display()))?;
        f.write_all(contents.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644))?;
    std::fs::rename(&tmp, file).with_context(|| format!("rename to {}", file.display()))?;
    load(m, file)
}

/// Stop, unload and delete. Returns false when there was nothing installed.
pub fn uninstall(m: &Manager, s: &AgentSpec, file: &Path) -> Result<bool> {
    let loaded = status(m, s)?.is_some();
    unload(m, s)?;
    let existed = match std::fs::remove_file(file) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e).with_context(|| format!("remove {}", file.display())),
    };
    if *m == Manager::Systemd && existed {
        let _ = run(Command::new("systemctl").args(["--user", "daemon-reload"]));
    }
    Ok(existed || loaded)
}

/// Problems worth telling the user about before installing.
pub fn warnings(s: &AgentSpec, engine_binary: &Path) -> Vec<String> {
    let mut w = Vec::new();
    let exe = s.exe.to_string_lossy();
    if exe.contains("/target/debug/") || exe.contains("/target/release/") {
        w.push(format!(
            "the service will run {exe}, a cargo build output; `cargo clean` or a rebuild changes it. \
             Consider copying aetherd to a stable place first"
        ));
    }
    if !engine_binary.is_absolute() {
        let found = s
            .path_env
            .as_deref()
            .unwrap_or("/usr/bin:/bin:/usr/sbin:/sbin")
            .split(':')
            .any(|d| Path::new(d).join(engine_binary).is_file());
        if !found {
            w.push(format!(
                "engine.binary = {:?} is not on the service PATH; set an absolute engine.binary in config.toml",
                engine_binary
            ));
        }
    }
    w
}
