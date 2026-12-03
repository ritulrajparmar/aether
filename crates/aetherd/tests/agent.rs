//! Gate 1, Phase 1 item 7: `aetherd install-agent`.
//! * the LaunchAgent restarts aetherd after a crash but not after a clean stop (F-28), runs at
//!   load, is Adaptive, and gives aetherd enough time to stop gracefully (F-29);
//! * PATH and AETHER_HOME reach the daemon (F-30); values are escaped;
//! * the systemd user unit restarts on failure and lets aetherd stop its own engine;
//! * install writes a 0644 file and replaces an old one; uninstall removes it.
//!
//! The real-launchd round trip is `#[ignore]`d (it loads a transient agent): run it with
//! `cargo test --test agent -- --ignored`.

use aetherd::agent::{self, AgentSpec, Manager};
use std::path::PathBuf;

fn spec() -> AgentSpec {
    AgentSpec {
        label: "io.github.ritulrajparmar.aetherd".into(),
        exe: PathBuf::from("/Applications/Aether & Co/aetherd"),
        aether_home: Some(PathBuf::from("/tmp/a <b>")),
        path_env: Some("/opt/homebrew/bin:/usr/bin:/bin".into()),
        log_file: PathBuf::from("/Users/u/Library/Logs/Aether/aetherd.log"),
        exit_timeout_secs: 40,
    }
}

/// Parse a plist with the system tool, so the test checks what launchd will read.
#[cfg(target_os = "macos")]
fn plist_json(xml: &str) -> serde_json::Value {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("a.plist");
    std::fs::write(&p, xml).unwrap();
    let lint = std::process::Command::new("plutil")
        .arg("-lint")
        .arg(&p)
        .output()
        .unwrap();
    assert!(lint.status.success(), "{}", String::from_utf8_lossy(&lint.stdout));
    let out = std::process::Command::new("plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(&p)
        .output()
        .unwrap();
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).unwrap()
}

#[cfg(target_os = "macos")]
#[test]
fn launchd_plist_has_the_service_contract() {
    let v = plist_json(&agent::launchd_plist(&spec()));
    assert_eq!(v["Label"], "io.github.ritulrajparmar.aetherd");
    assert_eq!(
        v["ProgramArguments"],
        serde_json::json!(["/Applications/Aether & Co/aetherd", "run"])
    );
    assert_eq!(v["RunAtLoad"], true);
    assert_eq!(v["KeepAlive"], serde_json::json!({"SuccessfulExit": false}));
    assert_eq!(v["ProcessType"], "Adaptive");
    assert_eq!(v["ExitTimeOut"], 40);
    assert_eq!(v["EnvironmentVariables"]["AETHER_HOME"], "/tmp/a <b>");
    assert_eq!(v["EnvironmentVariables"]["PATH"], "/opt/homebrew/bin:/usr/bin:/bin");
    assert_eq!(v["StandardOutPath"], "/Users/u/Library/Logs/Aether/aetherd.log");
    assert_eq!(v["StandardErrorPath"], "/Users/u/Library/Logs/Aether/aetherd.log");
}

#[test]
fn launchd_plist_escapes_xml_and_omits_unset_env() {
    let mut s = spec();
    s.aether_home = None;
    s.path_env = None;
    let x = agent::launchd_plist(&s);
    assert!(x.contains("/Applications/Aether &amp; Co/aetherd"), "{x}");
    assert!(!x.contains("Aether & Co"), "raw & must not appear");
    assert!(!x.contains("EnvironmentVariables"), "{x}");
    let x = agent::launchd_plist(&spec());
    assert!(x.contains("/tmp/a &lt;b&gt;"), "{x}");
}

#[test]
fn systemd_unit_has_the_service_contract() {
    let u = agent::systemd_unit(&spec());
    let lines: Vec<&str> = u.lines().collect();
    for want in [
        "[Service]",
        "Type=exec",
        r#"ExecStart="/Applications/Aether & Co/aetherd" run"#,
        "Restart=on-failure",
        // SIGTERM only aetherd; it stops its own engine group, then systemd kills leftovers.
        "KillMode=mixed",
        "TimeoutStopSec=40",
        r#"Environment="AETHER_HOME=/tmp/a <b>""#,
        r#"Environment="PATH=/opt/homebrew/bin:/usr/bin:/bin""#,
        "[Install]",
        "WantedBy=default.target",
    ] {
        assert!(lines.contains(&want), "missing {want:?} in\n{u}");
    }
    // systemd expands % specifiers and backslash escapes in ExecStart/Environment.
    let mut s = spec();
    s.exe = PathBuf::from("/x/100%\\\"q\"/aetherd");
    let u = agent::systemd_unit(&s);
    assert!(u.contains(r#"ExecStart="/x/100%%\\\"q\"/aetherd" run"#), "{u}");
}

#[test]
fn install_writes_0644_replaces_and_uninstall_removes() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("LaunchAgents").join("x.plist");
    let m = Manager::FileOnly;
    agent::install(&m, &spec(), &f, "old contents").unwrap();
    agent::install(&m, &spec(), &f, "new contents").unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "new contents");
    // launchd ignores agents that are group- or world-writable.
    assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o644);
    assert!(agent::uninstall(&m, &spec(), &f).unwrap());
    assert!(!f.exists());
    assert!(
        !agent::uninstall(&m, &spec(), &f).unwrap(),
        "second uninstall: nothing to do"
    );
}

#[test]
fn default_locations() {
    let home = PathBuf::from("/home/u");
    let s = agent::default_spec(&home, PathBuf::from("/bin/aetherd"), None, None, 10);
    assert_eq!(s.exit_timeout_secs, 40, "engine grace + time for requests to drain");
    if cfg!(target_os = "macos") {
        assert_eq!(s.label, "io.github.ritulrajparmar.aetherd");
        assert_eq!(
            agent::agent_file(&home, None, &s),
            PathBuf::from("/home/u/Library/LaunchAgents/io.github.ritulrajparmar.aetherd.plist")
        );
        assert_eq!(s.log_file, PathBuf::from("/home/u/Library/Logs/Aether/aetherd.log"));
    } else {
        assert_eq!(
            agent::agent_file(&home, None, &s),
            PathBuf::from("/home/u/.config/systemd/user/aetherd.service")
        );
        assert_eq!(
            agent::agent_file(&home, Some(PathBuf::from("/xdg")), &s),
            PathBuf::from("/xdg/systemd/user/aetherd.service")
        );
    }
}

/// Real launchd: install + load a transient agent (unique label, temp dir, a stand-in program),
/// see it running, reinstall over it (F-27/F-29), then uninstall. The stand-in takes 1.5 s to
/// stop, like a graceful aetherd stop, so a reinstall that doesn't wait for bootout fails.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "loads a transient LaunchAgent; run with --ignored"]
fn launchd_round_trip() {
    use std::time::Duration;
    let d = tempfile::tempdir().unwrap();
    let prog = d.path().join("stand-in.sh");
    std::fs::write(
        &prog,
        "#!/bin/sh\ntrap 'sleep 1.5; exit 0' TERM\nwhile :; do sleep 1; done\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
    let label = format!("io.github.ritulrajparmar.aetherd-test-{}", std::process::id());
    let s = AgentSpec {
        label: label.clone(),
        exe: prog,
        aether_home: None,
        path_env: None,
        log_file: d.path().join("agent.log"),
        exit_timeout_secs: 5,
    };
    let f = d.path().join(format!("{label}.plist"));
    let m = Manager::Launchd;
    let x = agent::launchd_plist(&s);

    agent::install(&m, &s, &f, &x).unwrap();
    let pid1 = wait_pid(&m, &s);
    agent::install(&m, &s, &f, &x).unwrap(); // reinstall over a loaded agent
    let pid2 = wait_pid(&m, &s);
    assert_ne!(pid1, pid2, "reinstall restarted it");
    assert!(agent::uninstall(&m, &s, &f).unwrap());
    assert!(agent::status(&m, &s).unwrap().is_none(), "unloaded");
    assert!(!f.exists());

    fn wait_pid(m: &Manager, s: &AgentSpec) -> u32 {
        for _ in 0..50 {
            if let Some(Some(pid)) = agent::status(m, s).unwrap() {
                // Let the stand-in install its TERM handler, as a running aetherd has.
                std::thread::sleep(Duration::from_millis(500));
                return pid;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("agent did not start");
    }
}
