# FACTS.md — verified ground truth

Code may only rely on a fact marked **VERIFIED** (or **CHANGED** with the new value). Every fact
cites evidence: a file under `docs/facts/raw-*/` produced by `scripts/probe.sh`, a source URL, or a
test. When an observation contradicts this file or HANDOFF.md, **stop, update this file, then adapt
the code**. Do not trust memory or older docs: llama.cpp ships ~10 builds a day and removes flags.

Status legend: `UNVERIFIED` (from research, not yet observed on target) · `VERIFIED` · `CHANGED` · `N/A`

## Engine: llama-server (pin the build in `engines.lock`)

Observed on **b12774** (the build behind release `v1.1.0`, official `macos-arm64` asset), macOS
arm64, 16 GB, 2026-12-02. Evidence: `docs/facts/raw-20261202T155033/` (empty HF cache) and
`docs/facts/raw-20261202T155243/` (model cached, presets). "manual" = commands run by hand in the Phase 0
session; their results are quoted in the row.

| ID | Fact | Status | Source / how to verify |
|----|------|--------|------------------------|
| F-01 | Default port is 9931 | VERIFIED | `raw-20261202T155243/flags.txt` (`--port … default: 9931`). aetherd always passes `--port` |
| F-02 | `-fa, --flash-attn [on\|off\|auto]`, default `auto`; a quantized V cache with `-fa off` **fails to load** (`quantized V cache requires flash_attn to be enabled`, router reports `failed to load`, HTTP 500); with `-fa on` it loads | VERIFIED | `flags.txt`; manual: presets `cache-type-v = q8_0` + `flash-attn = off/on` |
| F-03 | `--api-key-file FNAME` exists (one key per line) | VERIFIED | `flags.txt`. `api_key_mode = "file"` stays the default |
| F-04 | Router mode: start with no `-m`; `--models-dir`, `--models-preset` (INI; `[*]` global, `[name]` per model, keys are long flag names without `--`, e.g. `hf-repo`, `ctx-size`, `cache-type-v`), `--models-max` (default 4, 0 = unlimited), `--models-memory-margin` (MiB per device, default 0 = disabled), `--models-autoload` (default on) | VERIFIED | `help.txt`; `models-loaded.txt` (status.args/preset) |
| F-04b | **The router never downloads a model named only in a request.** With an empty cache, `/models` is empty, `POST /models/load {"model":"<hf repo>"}` → 404 and chat → 400 `model … not found`. Models come from the HF cache (`~/.cache/huggingface/hub`, listed with `"source":"cache"` and id = `repo:quant`), `--models-dir`, or a preset with `hf-repo = …`, which downloads on first load | VERIFIED | `raw-20261202T155033/load.txt`, `chat-nonstream-1.txt`, `router.log`; `raw-20261202T155243/models-loaded.txt` |
| F-04c | The router passes its own flags (`--metrics`, `--sleep-idle-seconds`, `--cors-origins`) to each child, but **not** `--api-key`/`--api-key-file`, even from a `[*]` preset section (see F-22) | VERIFIED | `models-loaded.txt` (`status.args`); manual |
| F-05 | `--sleep-idle-seconds N` puts each **child** to sleep after N s idle (`status.value = "sleeping"`); the child process stays alive; polling `/health` and `/models` every second did not wake it; the next chat wakes it and succeeds. Whether sleep frees the Metal memory is not measured | VERIFIED (memory release UNVERIFIED) | `models-after-idle.txt`, `children-after-idle.txt`, `router.log` (`entering/exiting sleeping state`), `chat-after-idle.txt` |
| F-06 | `--draft*` removed (help says use `--spec-draft-n-max`); `--spec-type` exists; `--mlock`/`--no-mmap` replaced by `-lm, --load-mode {auto,none,mmap,mlock,mmap+mlock,dio}` | VERIFIED | `flags.txt`, `help.txt` |
| F-07 | Default CORS is `*` and the engine **reflects any Origin** (`Access-Control-Allow-Origin: https://evil.example`). `--cors-origins` exists (comma list); with it, a foreign Origin gets **403**, no Origin gets 200; children inherit it. b12774 echoes the whole configured list verbatim as one (invalid) `Access-Control-Allow-Origin` value | VERIFIED | `raw-20261202T155033/cors.txt`; manual. aetherd now defaults to the single origin `http://127.0.0.1:<gateway_port>` (`Config::resolved_engine`) |
| F-08 | `--metrics` enables Prometheus `/metrics`; in router mode it needs `?model=<id>` (else 400 `model name is missing`) | VERIFIED (CHANGED: `?model=`) | `metrics.txt`, `metrics-model.txt` |
| F-09 | `/health` is public (no key) and returns 200 `{"status":"ok"}` on an idle router with no model loaded | VERIFIED | `raw-20261202T155033/health-noauth.txt`. Readiness logic unchanged |
| F-10 | `GET /models` returns per-model `status.value` (`unloaded\|loading\|loaded\|sleeping`, plus `failed`/`exit_code` after a failed load), `status.args`, `preset`, `source` (`cache\|preset`), `context_length`, and `meta` once loaded. **No `memory` object.** `/models/load`, `/models/unload` (→ `{"success":true}`) and `/models/sse` (200 `text/event-stream`, no event within 3 s at idle) exist. `/slots` and `/props` need `?model=` in router mode; default 4 slots per model (`total_slots`) | CHANGED (no memory object) | `models-loaded.txt`, `load.txt`, `models-sse-head.txt`, `slots.txt`, `slots-model.txt`, `props-model.txt`; manual unload |
| F-11 | Real per-model `n_ctx`: `GET /props?model=<id>` → `default_generation_settings.n_ctx`, `/slots?model=` → `[].n_ctx`, and `/models` `meta.n_ctx` once loaded. **`/models` `context_length` is not the runtime n_ctx**: `probe-small` (`ctx-size = 1024`) still listed 40960 | VERIFIED | `props-model.txt`, `slots-model.txt`, `models-after-small.txt`, `overflow.txt` |
| F-12 | Prompt > n_ctx → **HTTP 400** before generation, same for `stream:true` (JSON, not SSE): `{"error":{"code":400,"type":"exceed_context_size_error","message":"request (N tokens) exceeds the available context size (M tokens)…","n_prompt_tokens":N,"n_ctx":M}}`. Generation that runs into n_ctx returns 200 `finish_reason:"length"` with `usage.total_tokens == n_ctx`; there is no separate truncation flag | VERIFIED | `overflow.txt`, `overflow-stream.txt`, `near-limit.txt`; gateway run (n_ctx 4096) |
| F-13 | Prompt-cache reuse: Chat → `timings.cache_n` **and** `usage.prompt_tokens_details.cached_tokens` (2015 of 2016 on the repeat); Messages → `usage.cache_read_input_tokens`; Responses → `usage.input_tokens_details.cached_tokens`; Prometheus `llamacpp:prompt_tokens_cached_total` | VERIFIED | `chat-nonstream-1.txt` vs `-2.txt`, `messages.txt`, `responses.txt`, `metrics-model.txt` |
| F-14 | A tool call cut by `max_tokens` returns 200 `finish_reason:"length"` with partial `function.arguments` (invalid JSON) in `message.tool_calls`. With thinking on, a small budget is spent in `reasoning_content` and no tool call appears. At temperature 0.6, `tool_choice:"required"` sometimes yields plain content instead of a tool call (seen in the streaming probe) | VERIFIED | `tool-call-length-nothink.txt`, `tool-call-length.txt`, `tool-call-length-nothink-stream.txt`; test `inspect::real_b12774_nonstream_tool_call_cut_by_length` |
| F-16 | `--host <path>` binds the router to a Unix socket (health, auth and chat work; socket mode 0755 under the default umask; the file is **not removed** on exit). Router children still bind TCP `127.0.0.1:<random>`. macOS `sun_path` limit: 104 bytes (`couldn't bind HTTP server socket` on a longer path) | VERIFIED | manual. aetherd keeps TCP: a socket would not close F-22 |
| F-17 | Native Responses endpoint rejects Codex's non-`function` tool types | UNVERIFIED | conformance suite (Phase 2) |
| F-22 | **Router children listen on `127.0.0.1:<random port>` with no API key.** A direct request to a child port without a key gets 200, even when the router has `--api-key-file` and the preset `[*]` section sets `api-key-file`. Any local process (any local user) can drive a loaded model, bypassing the engine key and the gateway. With `--cors-origins` set, a browser page on a foreign origin gets 403 from the child, so the remaining exposure is local processes only | VERIFIED | manual (child port from `/models` `status.args`; curl → 200). Upstream draft: `docs/upstream/router-child-auth.md` |
| F-23 | Children share the router's process group, so aetherd's `killpg` reaches them: after `kill -9` of aetherd, the router and its child keep running; the next `aetherd run` sweeps both | VERIFIED | manual, real engine, 2026-12-02 |
| F-25 | `-np, --parallel N` sets slots per model (default `-1` = auto, which gave 4); a preset key `parallel = 2` gives 2 (`/slots?model=` length and `/props` `total_slots`). **`GET /slots?model=X` and `/props?model=X` autoload an unloaded model** (`--models-autoload` is on by default), so aetherd only asks after `/models` reports `loaded`. With 2 slots, 2 requests show `is_processing: true` and the rest wait in the engine | VERIFIED | manual, 2026-12-02 (presets `[m]`, `[m2] parallel = 2`); `help.txt` |
| F-26 | In router mode the router relays each child's log lines on its own **stdout**, prefixed `[<child pid>] ` (e.g. `[63703] 0.00.532.367 I srv    load_model: loading model …`); the router's own lines go to stderr. One drain of the router's pipes captures the whole engine log | VERIFIED | manual, 2026-12-02 (`aetherd run` with `[engine_log] max_bytes = 4096`, model load + chat) |
| F-32 | Preset INI values are taken literally to end of line: an unquoted path with spaces works (`model = /a/my models/q.gguf`), but **quotes are kept** (`model = "/a/q.gguf"` → `failed to open GGUF file '"/a/q.gguf"'`, model `failed to load`). ` ; comment` after a value is stripped; `;` and `#` lines are comments. Booleans become flags: `jinja = false` → `--no-jinja`, `context-shift = true` → `--context-shift`. Section name = model id; a name with `:` is altered (`[org/name:q8]` → id `org/name:Q8`). Cached HF models are listed next to presets (`source: cache`) | VERIFIED | manual, 2026-12-03 (b12774) |
| F-33 | An unknown key in any preset section makes the **router exit with rc 1 at startup**: `failed to initialize router models: option 'no-such-flag' not recognized in preset 'u'` | VERIFIED | manual, 2026-12-03 |
| F-34 | `cache-type-k`/`-v` allow `f32, f16, bf16, f8_e4m3, q8_0, q4_0, q4_1, iq4_nl, q5_0, q5_1` (default f16). On Metal, a quantized **K** cache with `flash-attn = off` loads, and a quantized V cache loads with `flash-attn = auto` or unset; only quantized V + `off` fails (F-02). `f8_e4m3` and non-Metal backends not tested | VERIFIED (Metal) | `help.txt`; manual, 2026-12-03 |

## macOS

| ID | Fact | Status | Source / how to verify |
|----|------|--------|------------------------|
| F-15 | For a loaded Qwen3-0.6B Q8_0 child (n_ctx 40960, 4 slots): RSS 5.49 GB vs `footprint` 4824 MB, of which 4491 MB is dirty "Untagged" (Metal buffers). **RSS does not undercount here**; it is larger, likely because it also counts clean file-backed mmap pages of the model, which `phys_footprint` excludes. Use `phys_footprint` for memory pressure accounting, and don't treat RSS as a lower bound | CHANGED | `child-memory.txt`. Cross-check against Activity Monitor still UNVERIFIED |
| F-18 | `sysctl iogpu.wired_limit_mb` reads `0` by default (= system default limit) on this 16 GB Mac. The "~75% of RAM" default and changing it until reboot are not tested (needs sudo) | UNVERIFIED (value 0 observed) | `macos-memory.txt` |
| F-19 | Since Sequoia, unsigned/un-notarized apps cannot be opened via Control-click; Developer ID + notarization required | VERIFIED (source) | https://developer.apple.com/news/?id=saqachfa |
| F-20 | `SMAppService.agent(plistName:)` is the supported way to register a bundled LaunchAgent (macOS 13+) | UNVERIFIED | Apple docs |
| F-21 | macOS has no `PR_SET_PDEATHSIG`: a `kill -9`'d aetherd leaves the engine running until the next aetherd start sweeps it (launchd `KeepAlive` restarts aetherd promptly) | VERIFIED (test + real engine + launchd) | `tests/supervisor.rs::sweeps_stale_engine_left_by_crashed_daemon`; F-23. Under a LaunchAgent (2026-12-03): `kill -9` of aetherd → launchd restarted it within ~4 s and it swept the old engine group |
| F-24 | The official b12774 `macos-arm64` tarball runs unmodified from a user folder: binaries are ad-hoc/linker-signed (not Developer ID), carry `com.apple.provenance` when fetched with curl, and Gatekeeper did not block them | VERIFIED | `codesign -dv`, `xattr -l`. Distribution still needs our own signing (Phase 5) |
| F-27 | `launchctl bootstrap gui/<uid> <plist>` loads a LaunchAgent from any path (rc 0); it fails with rc 5 (`Input/output error`) if the label is already loaded, so reinstall must `bootout` first. `launchctl bootout gui/<uid>/<label>` returns rc 3 when not loaded; `launchctl print gui/<uid>/<label>` returns rc 113 when not loaded | VERIFIED | manual probe agent, macOS 27.2.1, 2026-12-03 |
| F-28 | `KeepAlive = {SuccessfulExit = false}`: after `kill -9` launchd restarts the job (runs 1→2); after SIGTERM with exit 0 it stays `not running` (last exit code 0). `ProcessType = Adaptive` and `RunAtLoad` are accepted | VERIFIED | same probe |
| F-29 | `bootout` sends SIGTERM and **returns immediately** (0 s), then SIGKILLs the job after `ExitTimeOut` seconds (a 4 s TERM handler was killed at `ExitTimeOut = 2`). So `ExitTimeOut` must cover aetherd's graceful stop, and a reinstall must wait until `print` reports the label gone before `bootstrap` | VERIFIED | same probe |
| F-30 | A LaunchAgent's `PATH` is `/usr/bin:/bin:/usr/sbin:/sbin`; a bare `llama-server` would not be found unless the plist sets `PATH` or `engine.binary` is absolute. `EnvironmentVariables` values with XML-escaped `&amp;` arrive unescaped | VERIFIED | same probe |

## Linux

| ID | Fact | Status | Source / how to verify |
|----|------|--------|------------------------|
| F-31 | systemd user unit for aetherd: `Type=exec`, `Restart=on-failure`, `KillMode=mixed` (SIGTERM to aetherd only, so it stops its own engine group; SIGKILL to leftovers after it exits or at `TimeoutStopSec`), `systemctl --user enable --now`. `%` and `\` must be escaped in quoted `ExecStart`/`Environment` values, `$` in `ExecStart`. User services stop at logout unless lingering is enabled (`loginctl enable-linger`) | UNVERIFIED (systemd.service(5)/systemd.kill(5) from memory; not run: no Linux host) | run `aetherd install-agent` on Ubuntu; `systemctl --user status aetherd` |

## Crates (crates.io, 2026-12-02)

| ID | Fact | Status | Source |
|----|------|--------|--------|
| C-01 | axum 0.8.9; routes use `/{param}` and `/{*rest}`; `/:param` panics at startup | VERIFIED | builds; axum CHANGELOG |
| C-02 | reqwest 0.13 (`default-features = false`, `stream`,`json`) builds | VERIFIED | Cargo.lock |
| C-03 | rusqlite 0.43 `bundled` | VERIFIED | Cargo.lock |
| C-04 | zerocopy 0.8: `AsBytes` renamed `IntoBytes` (Phase 2) | VERIFIED (source) | crates.io / zerocopy #251 |
| C-05 | sqlite-vec 0.1.9 is brute-force KNN only, pre-v1; register via `sqlite3_auto_extension` **before** any `Connection::open` | VERIFIED (source) | asg017/sqlite-vec README |
| C-06 | sha2 0.11.3: `Sha256::digest(bytes)` (trait `Digest`), output copied into `[u8; 32]` | VERIFIED | crates.io 2026-12-02; builds; FIPS 180-2 vector test `clients::tests::hash_is_sha256` |
| C-07 | nix 0.32 `unistd::getuid()` needs the `user` feature | VERIFIED | `nix-0.32.0/src/unistd.rs` (feature-gated module); builds |

## Models (Phase 2)

| ID | Fact | Status | Source |
|----|------|--------|--------|
| M-01 | nomic-embed-text-v1.5 requires `search_query: ` / `search_document: ` prefixes, 768-d | VERIFIED (source) | model card |
| M-02 | Qwen3-Embedding-0.6B: 1024-d, last-token pooling, instruction prefix on queries | VERIFIED (source) | qwenlm.github.io/blog/qwen3-embedding |
| M-03 | Many community Qwen3-Reranker GGUFs lack `cls.output.weight`; use the official conversion | UNVERIFIED | community gist; test with `--rerank` |
