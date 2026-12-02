# CLAUDE.md

Project Aether: an MIT local-AI control plane. **Read `HANDOFF.md` first**; it is the source of
truth for positioning, architecture, status and roadmap.

## Commands
- Build: `cargo build`
- Test: `cargo test` (the supervisor tests use the `aetherd-fake-engine` fixture binary)
- Lint: `cargo clippy --all-targets -- -D warnings` and `cargo fmt --check`
- Inspect the engine command line: `cargo run -- print-args`
- Isolated run: `AETHER_HOME=$(mktemp -d) cargo run -- run`

## Rules
- Facts before code: verify flags, APIs and crate versions; rely only on VERIFIED items in
  `docs/FACTS.md`. Update FACTS.md when you learn something new or find a contradiction.
- Never reimplement llama-server router-mode features (hot-swap, LRU, idle sleep, downloads).
- Never hold a lock across `.await`. Child processes: own process group, drained pipes,
  SIGTERM→SIGKILL, reaped, PID-file sweep.
- The gateway binds loopback only. Every route except `/health` needs a token. Host and Origin
  are checked. Upstream headers are preserved. The client token is never forwarded.
- No telemetry. No `unsafe` outside the documented sqlite-vec registration and the test fixture.
- Write gate tests before features. Keep fmt, clippy and tests green.
- Rust 2024 edition; axum 0.8 routes use `{param}` / `{*rest}`.
- At the end of a session, update `HANDOFF.md` §4 "Current status".
