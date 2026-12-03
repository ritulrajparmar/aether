//! TEST FIXTURE ONLY — a stand-in for llama-server used by tests/supervisor.rs.
//! Accepts (and ignores) llama-server flags, serves `GET /health` -> 200 on --host/--port,
//! and spawns a grandchild `sleep` so tests can verify whole-process-group cleanup.
//!
//! `POST /v1/chat/completions` answers with a small OpenAI-shaped completion (with
//! `"stream": true`, five SSE chunks 50 ms apart, so clients can abort mid-stream); used by
//! `scripts/soak.sh`. Each connection is served on its own thread.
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
        let Ok(s) = s else { continue };
        std::thread::spawn(move || serve(s));
    }
}

/// Read one request (headers + `content-length` body) and answer it; `connection: close`.
fn serve(mut s: std::net::TcpStream) {
    let mut req = Vec::new();
    let mut buf = [0u8; 8192];
    let head_end = loop {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => req.extend_from_slice(&buf[..n]),
        }
        if let Some(i) = req.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if req.len() > 1 << 20 {
            return;
        }
    };
    let head = String::from_utf8_lossy(&req[..head_end]).to_ascii_lowercase();
    let len: usize = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    while req.len() < head_end + len {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => req.extend_from_slice(&buf[..n]),
        }
    }
    let body = String::from_utf8_lossy(&req[head_end..]);
    if !head.starts_with("post /v1/chat/completions ") {
        let body = "{\"status\":\"ok\"}";
        let _ = write!(
            s,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        return;
    }
    let usage = "{\"prompt_tokens\":12,\"completion_tokens\":5,\"total_tokens\":17}";
    if body.contains("\"stream\":true") {
        if write!(
            s,
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n"
        )
        .is_err()
        {
            return;
        }
        for n in 0..5 {
            let ev = format!(
                "data: {{\"id\":\"f\",\"object\":\"chat.completion.chunk\",\"model\":\"fake\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"t{n} \"}},\"finish_reason\":null}}]}}\n\n"
            );
            if s.write_all(ev.as_bytes()).is_err() {
                return; // client went away
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = write!(
            s,
            "data: {{\"id\":\"f\",\"object\":\"chat.completion.chunk\",\"model\":\"fake\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}],\"usage\":{usage}}}\n\ndata: [DONE]\n\n"
        );
    } else {
        let body = format!(
            "{{\"id\":\"f\",\"object\":\"chat.completion\",\"model\":\"fake\",\"choices\":[{{\"index\":0,\"message\":{{\"role\":\"assistant\",\"content\":\"ok\"}},\"finish_reason\":\"stop\"}}],\"usage\":{usage}}}"
        );
        let _ = write!(
            s,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
    }
}
