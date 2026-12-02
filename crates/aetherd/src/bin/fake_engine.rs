//! TEST FIXTURE ONLY — a stand-in for llama-server used by tests/supervisor.rs.
//! Accepts (and ignores) llama-server flags, serves `GET /health` -> 200 on --host/--port,
//! and spawns a grandchild `sleep` so tests can verify whole-process-group cleanup.
//!
//! Extra flags (passed via `engine.extra_args` in tests):
//!   --fake-gc-pidfile <path>  write the grandchild pid there
//!   --fake-ignore-sigterm     ignore SIGTERM (tests SIGKILL escalation)

use std::io::{Read, Write};
use std::net::TcpListener;

// The grandchild is deliberately never reaped: tests verify the supervisor kills the whole group.
#[allow(clippy::zombie_processes)]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut host = "127.0.0.1".to_string();
    let mut port = "9931".to_string();
    let mut gc_pidfile: Option<String> = None;
    let mut ignore_term = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--host" if i + 1 < args.len() => host = args[i + 1].clone(),
            "--port" if i + 1 < args.len() => port = args[i + 1].clone(),
            "--fake-gc-pidfile" if i + 1 < args.len() => gc_pidfile = Some(args[i + 1].clone()),
            "--fake-ignore-sigterm" => ignore_term = true,
            _ => {}
        }
        i += 1;
    }
    if ignore_term {
        unsafe {
            nix::sys::signal::signal(nix::sys::signal::Signal::SIGTERM, nix::sys::signal::SigHandler::SigIgn).ok();
        }
    }
    let gc = std::process::Command::new("sleep")
        .arg("300")
        .spawn()
        .expect("spawn grandchild");
    if let Some(p) = gc_pidfile {
        std::fs::write(p, gc.id().to_string()).ok();
    }
    // Emit some invalid UTF-8 and a lot of output to exercise the drain.
    let mut out = std::io::stderr();
    out.write_all(b"fake engine starting \xff\xfe\n").ok();
    for n in 0..2000 {
        writeln!(out, "log line {n} {}", "x".repeat(64)).ok();
    }
    let l = TcpListener::bind(format!("{host}:{port}")).expect("bind");
    eprintln!("listening on {host}:{port}");
    for s in l.incoming() {
        let Ok(mut s) = s else { continue };
        let mut buf = [0u8; 4096];
        let _ = s.read(&mut buf);
        let body = "{\"status\":\"ok\"}";
        let _ = write!(
            s,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
    }
}
