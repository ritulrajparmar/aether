# FACTS.md — verified ground truth

Code may only rely on a fact marked **VERIFIED** (or **CHANGED** with the new value). Every fact
cites evidence: a file under `docs/facts/raw-*/` produced by `scripts/probe.sh`, a source URL, or a
test. When an observation contradicts this file or HANDOFF.md, **stop, update this file, then adapt
the code**. Do not trust memory or older docs: llama.cpp ships ~10 builds a day and removes flags.

Status legend: `UNVERIFIED` (from research, not yet observed on target) · `VERIFIED` · `CHANGED` · `N/A`

## Engine: llama-server (pin the build in `engines.lock`)

| ID | Fact | Status | Source / how to verify |
|----|------|--------|------------------------|
| F-01 | Default port is now 9931 (was 8080) | UNVERIFIED | README (Dec 2026); `help.txt`. aetherd never relies on it: it always passes `--port` |
| F-02 | `-fa` takes `on\|off\|auto`, default `auto`; a quantized V cache **fails to load** without `-fa on` | UNVERIFIED | `flags.txt`; src/llama-context.cpp |
| F-03 | `--api-key-file <path>` exists | UNVERIFIED | `flags.txt`. aetherd default `api_key_mode = "file"` depends on it; fallback `"arg"` |
| F-04 | Router mode: start with no `-m`; `--models-dir`, `--models-preset` (INI, `[*]` global section), `--models-max` (default 4, LRU), `--models-memory-margin` | UNVERIFIED | README; `flags.txt`, `models.txt` |
| F-05 | `--sleep-idle-seconds N` unloads model + KV after idle; `/health`,`/props`,`/models`,`/metrics` polls do not wake it | UNVERIFIED | README; observe `router.log` |
| F-06 | Old `--draft*` flags removed → `--spec-type`, `--spec-draft-*`; `--mlock`/`--no-mmap` → `-lm/--load-mode` | UNVERIFIED | `flags.txt` |
| F-07 | Default CORS is `*` and `--cors-origins` exists | UNVERIFIED | `cors.txt`, `flags.txt`. Until VERIFIED, aetherd does not pass `--cors-origins` (engine is loopback + key-protected) |
| F-08 | `--metrics` enables Prometheus `/metrics` | UNVERIFIED | `metrics.txt` |
| F-09 | `/health` is public (no key) and returns 200 for an idle router with no model loaded | UNVERIFIED | `health-noauth.txt`. **aetherd readiness depends on this** |
| F-10 | `GET /models` returns per-model status and a measured `memory` object; `/models/load`, `/models/unload`, `/models/sse` exist | UNVERIFIED | `models.txt`, `load.txt`, `models-sse-head.txt` |
| F-11 | Where per-model `n_ctx` is exposed in router mode (`/props?model=` ?) | UNVERIFIED | `props.txt` |
| F-12 | Which response field signals context truncation / overflow (or the error shape when prompt > n_ctx) | UNVERIFIED | add a probe with an oversized prompt |
| F-13 | Prompt-cache reuse is visible as `timings.cache_n` and/or `usage.prompt_tokens_details.cached_tokens` | UNVERIFIED | compare `chat-nonstream-1.txt` vs `-2.txt` |
| F-14 | A tool call cut by `max_tokens` returns `finish_reason: "length"` with partial `arguments` | UNVERIFIED | `tool-call-length.txt` |
| F-16 | `--host` accepts a Unix socket path and router children still work | UNVERIFIED | manual test; until VERIFIED aetherd uses 127.0.0.1 + random port + API key |
| F-17 | Native Responses endpoint rejects Codex's non-`function` tool types | UNVERIFIED | conformance suite (Phase 2) |

## macOS

| ID | Fact | Status | Source / how to verify |
|----|------|--------|------------------------|
| F-15 | `phys_footprint` (via `footprint`) captures Metal allocations of a llama-server child; RSS undercounts | UNVERIFIED | `child-memory.txt` vs Activity Monitor |
| F-18 | GPU wired limit defaults to ~75% of RAM; `sysctl iogpu.wired_limit_mb` changes it until reboot | UNVERIFIED | `macos-memory.txt` |
| F-19 | Since Sequoia, unsigned/un-notarized apps cannot be opened via Control-click; Developer ID + notarization required | VERIFIED (source) | https://developer.apple.com/news/?id=saqachfa |
| F-20 | `SMAppService.agent(plistName:)` is the supported way to register a bundled LaunchAgent (macOS 13+) | UNVERIFIED | Apple docs |
| F-21 | macOS has no `PR_SET_PDEATHSIG`: a `kill -9`'d aetherd leaves the engine running until the next aetherd start sweeps it (launchd `KeepAlive` restarts aetherd promptly) | VERIFIED (test) | `tests/supervisor.rs::sweeps_stale_engine_left_by_crashed_daemon`; smoke test 2026-12-02 |

## Crates (crates.io, 2026-12-02)

| ID | Fact | Status | Source |
|----|------|--------|--------|
| C-01 | axum 0.8.9; routes use `/{param}` and `/{*rest}`; `/:param` panics at startup | VERIFIED | builds; axum CHANGELOG |
| C-02 | reqwest 0.13 (`default-features = false`, `stream`,`json`) builds | VERIFIED | Cargo.lock |
| C-03 | rusqlite 0.43 `bundled` | VERIFIED | Cargo.lock |
| C-04 | zerocopy 0.8: `AsBytes` renamed `IntoBytes` (Phase 2) | VERIFIED (source) | crates.io / zerocopy #251 |
| C-05 | sqlite-vec 0.1.9 is brute-force KNN only, pre-v1; register via `sqlite3_auto_extension` **before** any `Connection::open` | VERIFIED (source) | asg017/sqlite-vec README |

## Models (Phase 2)

| ID | Fact | Status | Source |
|----|------|--------|--------|
| M-01 | nomic-embed-text-v1.5 requires `search_query: ` / `search_document: ` prefixes, 768-d | VERIFIED (source) | model card |
| M-02 | Qwen3-Embedding-0.6B: 1024-d, last-token pooling, instruction prefix on queries | VERIFIED (source) | qwenlm.github.io/blog/qwen3-embedding |
| M-03 | Many community Qwen3-Reranker GGUFs lack `cls.output.weight`; use the official conversion | UNVERIFIED | community gist; test with `--rerank` |
