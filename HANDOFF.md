# HANDOFF.md — Project Aether (corrected, 2026-12-02)

> **For Claude Code:** read this file completely, then `CLAUDE.md`, `docs/FACTS.md`, and
> `docs/research/gap-analysis.md` (the research behind every decision here). Then continue from
> **§7 "Where to start"**. Do not re-derive the positioning, and don't port code from the original
> Google AI handoff: §9 lists why it was replaced.

---

## 1. What Aether is (and is not)

**Aether is an open-source (MIT) local-AI *control plane*.** It is a headless daemon (`aetherd`)
for macOS and Linux, with a thin native SwiftUI client added later. It supervises **one
unmodified `llama-server` in router mode**, and optionally an external oMLX or other
OpenAI-compatible server. It adds the layer no existing tool ships:

| # | Capability | Pain it fixes (evidence in `docs/research/gap-analysis.md`) |
|---|------------|------------------------------------------------------------|
| 1 | **Secure multi-client gateway**: per-client tokens, Host/Origin checks, priority classes | Unauthenticated local APIs; DNS rebinding (Ollama CVE-2024-28224); 175k exposed Ollama hosts; agents starving chat |
| 2 | **Flight recorder**: one row per request with tokens, cache reuse, finish reason, tool-call validity, TTFT, tok/s, warnings | "200 OK but wrong": silent context truncation, prompt-cache misses, tool calls cut by `max_tokens` handed to agents as complete |
| 3 | **Agent presets + conformance suite** for Claude Code (Anthropic Messages), Codex (Responses), OpenCode/Continue/Aider (Chat) | Template/tool-call parser breakage per model family; Responses tool-type gaps |
| 4 | **Unified-memory arbiter** across llama.cpp + MLX | Router assumes host memory is unlimited and excludes mmproj; "will it fit" estimates are wrong on recent architectures |
| 5 | **Knowledge index**: hybrid BM25 + vector, reranking, file watching, page citations, fails loudly; served over HTTP **and MCP** | Fragile RAG in Open WebUI/AnythingLLM; few local apps act as MCP *servers* |
| 6 | **Compare lab**: your prompts across models and quants: speed, score, divergence | Model testing is ad hoc |

**Aether does NOT:** reimplement model hot-swapping, LRU eviction, idle unload or downloads
(llama-server router mode does all of these); fork llama.cpp; bundle Open WebUI (its license
since v0.6.6 restricts branding); ship telemetry; or listen on anything but loopback unless LAN
mode is explicitly enabled.

**Upstream-first:** a fix that belongs in llama.cpp gets a PR draft in `docs/upstream/`, with
only a narrow temporary adapter in Aether. Examples: router pinning and per-model TTL,
host-memory and mmproj accounting, Responses tool-type tolerance, truncation flags in responses.
llama.cpp and MLX are credited visibly.

## 2. Architecture

```
 Clients: Claude Code · Codex · OpenCode · Continue · scripts · Aether.app (SwiftUI, Phase 3)
                     │  http://127.0.0.1:47615   Bearer/x-api-key token
┌────────────────────▼──────────────────────────────────────────────────────────────┐
│ aetherd (Rust)                                                                     │
│  gateway.rs   Host+Origin allow-list → token → /v1 passthrough (status+headers     │
│               preserved, engine key swapped in) → x-aether-warnings                │
│  inspect.rs   SSE/JSON inspector: Chat, Responses, Anthropic Messages              │
│  recorder.rs  SQLite flight recorder (WAL, dedicated writer thread)                │
│  supervisor.rs ONE router-mode llama-server: own process group, SIGTERM→SIGKILL,   │
│               PID sweep, drained pipes, watch-channel state, crash backoff         │
│  [Phase 2] presets/, conformance/, knowledge/ (+MCP)   [Phase 4] arbiter, compare  │
└────────────────────┬──────────────────────────────────────────────────────────────┘
                     │ 127.0.0.1:<random port> + engine API key (TCP kept: F-16 ok, but children are TCP anyway, F-22)
┌────────────────────▼───────────────┐   ┌──────────────────────────────────────────┐
│ llama-server (router mode, pinned  │   │ optional external: oMLX / Llama App /     │
│ official release, unmodified)      │   │ manual server via `upstream_override`     │
│ spawns one child per model         │   └──────────────────────────────────────────┘
└────────────────────────────────────┘
```

Filesystem (`paths.rs`): macOS `~/Library/Application Support/Aether`, Linux
`$XDG_DATA_HOME/aether`, override `$AETHER_HOME`. Contents: `config.toml`, `token` (0600),
`models.ini` (router presets, optional), `aether.db`, and `run/{engine.pid,engine.key,state.json}`.

## 3. Repository layout

```
aether/
├── HANDOFF.md            ← this file
├── CLAUDE.md             ← standing rules for coding agents
├── README.md             ← user-facing quick start
├── docs/
│   ├── FACTS.md          ← verified ground truth; code may only rely on VERIFIED facts
│   ├── research/gap-analysis.md   ← full research report with sources
│   └── upstream/         ← PR drafts for llama.cpp
├── scripts/probe.sh      ← Phase 0 fact probe (run on the target Mac)
├── scripts/soak.sh       ← Gate 1 soak (FDs, memory, restarts, statuses, clean shutdown)
├── engines.lock          ← pinned llama.cpp build (fill in during Phase 0)
├── presets/              ← per-agent presets (Phase 2)
├── macos/                ← SwiftUI client (Phase 3; README only for now)
├── .github/workflows/ci.yml
└── crates/aetherd/
    ├── src/{main,lib,adapters,agent,config,paths,presets,procmem,signals,auth,clients,scheduler,gateway,inspect,recorder,supervisor,logring,rotlog}.rs
    ├── src/bin/fake_engine.rs   ← TEST FIXTURE ONLY (fake llama-server)
    └── tests/{gateway,supervisor,clients,priority,agent,presets,router_api,signals,
                responses_cut,codex_adapter,conformance}.rs   ← conformance: live engine, env-gated
```

## 4. Current status (2026-12-03: Phase 0 and Phase 1 done, 24 h soak pending; Phase 2 conformance + Codex adapter)

**Phase 0 / Gate 0: done** on the target Mac (macOS arm64, Darwin 27.2, 16 GB, Rust 1.100.1).
Details and evidence: `docs/FACTS.md`, `docs/facts/raw-20261202T155033/` and `raw-20261202T155243/`.

- Engine pinned in `engines.lock`: official llama.cpp **b12774** (= release v1.1.0), SHA-256
  checked. Local copy unpacked in the gitignored `.engines/llama-b12774/`. Test model
  `ggml-org/Qwen3-0.6B-GGUF:Q8_0` is in the HF cache.
- F-01…F-16 are VERIFIED or CHANGED except F-17 (Phase 2). New facts F-04b/c and F-22…F-24.
- `aetherd run` supervising the real router served chat (non-stream and stream), Messages,
  `/v1/models`, a 400 context overflow and a length-cut tool call (with
  `x-aether-warnings: tool_call_cut_by_length,invalid_tool_call_json`) through the gateway. 401
  without a token, 403 on a forged Host. SIGTERM leaves no router or child. After `kill -9` of
  aetherd, the restart sweeps the orphaned router **and** its child (F-23).
- Code changes: the engine's `--cors-origins` now defaults to `http://127.0.0.1:<gateway_port>`
  (`Config::resolved_engine`, F-07/F-22); `default-run = "aetherd"` so `cargo run -- print-args`
  works; a real-payload inspector test; `scripts/probe.sh` uses presets and adds F-05, F-11, F-12
  and F-14 probes. Readiness (F-09) and `api_key_mode = "file"` (F-03) were confirmed, not changed.
- **Security gap found (F-22):** router children listen on loopback TCP **without the API key**,
  and the router drops `api-key-file` even from presets. Local processes can bypass the engine
  key. CORS now blocks browsers. Upstream draft: `docs/upstream/router-child-auth.md`. Document it
  in the README threat model.

**Phase 1 item 1 (per-client tokens): done** on branch `phase1-client-tokens`.
- `clients.rs`: `clients.db` (0600, separate from the prunable recorder DB) stores name,
  SHA-256 of the token, priority class (`interactive|agent|batch`) and creation time. Tokens are
  `aether-c-<64 hex>`, shown once. Valid clients are cached in memory (std `RwLock`, never held
  across `.await`).
- Admin API (admin token only): `GET`/`POST /v1/aether/clients`, `DELETE /v1/aether/clients/{name}`.
  Every `/v1/aether/*` route except `status` is admin-only (403 for client tokens).
- The flight recorder's `client` column now holds the client name, or `admin`.
- Gate tests in `tests/clients.rs` (a client can't call admin routes, a revoked token gets 401
  even after a restart, only the hash is on disk, the name is recorded, input is validated,
  client tokens are never forwarded). Mutation-checked. Real-engine smoke test passed.
- Not done here: rate/concurrency limits per client (they arrive with item 2's priority classes).

**Phase 1 item 2 (priority): done** on branch `phase1-priority` (stacked on `phase1-client-tokens`).
- `scheduler.rs`: one admission gate per model; capacity = the model's slot count (default 4,
  then read from `/slots?model=` once `/models` says the model is loaded, since the query
  autoloads, F-25). Waiters go interactive > agent > batch, FIFO within a class.
  `reserve_interactive` (default 1) keeps slots free of agent/batch work. One std `Mutex`, never
  held across `.await`; permits are handed over through oneshot channels; cancelled waiters are
  skipped. Permits are held until the response or stream ends.
- The admin token is `interactive`; clients use their class. Scheduled paths: chat/completions,
  completions, responses, messages, embeddings, rerank (`count_tokens`, `models` bypass).
- 503 `queue_timeout` after `queue_timeout_secs` (default 600). On SIGTERM `Scheduler::close()`
  refuses queued and new work (503 `shutting_down`) so shutdown waits only for running requests.
- Recorder schema v2 adds `priority` and `queue_ms`. `/v1/aether/status` shows per-model
  `capacity`, `discovered`, `in_use` and `waiting` per class. Config section `[scheduler]`.
- Gate tests in `tests/priority.rs` (interactive starts within one slot turnover behind four
  queued agents with no reserve; starts at once with a reserve; batch yields to agent; timeout;
  shutdown). 20 runs without a flake; reversing the dispatch order fails them.
- Real engine (`parallel = 2`): discovered 2 slots; with 5 agents queued an interactive request
  took 0.15 s (`queue_ms` 0); SIGTERM with 5 queued exited in 2.0 s.
- Not done: per-client rate/concurrency limits (a separate sub-step); weighting between agent and
  batch beyond strict priority (no evidence of need yet).

**Phase 1 item 6 (logs): done** on branch `phase1-logs` (stacked on `phase1-priority`).
- `rotlog.rs`: engine stdout/stderr also go to `logs/engine.log` (0600, appended across
  restarts), rotated by size to `engine.log.1`…`.<keep>`. Each line is
  `<UTC RFC 3339 ms> <out|err> <line>`. Config section `[engine_log]`: `enabled` (true),
  `max_bytes` (10 MiB, min 4096), `keep` (3, max 50). The in-memory ring is unchanged.
- Drains never block on disk: a bounded queue (8192 lines) with `try_send` feeds one writer
  thread. Dropped lines are counted, and a marker line records how many. A log file that can't
  be opened is a warning; the engine still starts.
- The router relays each child's log on its own stdout with a `[<child pid>]` prefix (F-26), so
  model load and inference logs land in the same file.
- Gate tests: `rotlog` unit tests (append, mode, rotation bound, `keep = 0`, oversize lines cut
  at a char boundary, drop counting, timestamps) and two `tests/supervisor.rs` tests (fixture
  output rotates within `keep` and size, unopenable file). Mutation-checked. Real engine:
  `max_bytes = 4096` rotated once during a model load and chat, all files 0600.

**Phase 1 item 7 (install-agent): done on macOS** on branch `phase1-install-agent` (stacked on
`phase1-logs`).
- `agent.rs` + CLI: `aetherd install-agent [--no-load] [--print]` and `uninstall-agent
  [--no-unload]`. macOS writes `~/Library/LaunchAgents/io.github.ritulrajparmar.aetherd.plist`
  (0644) and loads it into `gui/<uid>`: `RunAtLoad`, `KeepAlive{SuccessfulExit=false}` (restart
  after a crash, not after a clean stop, F-28), `ProcessType=Adaptive`,
  `ExitTimeOut = engine.stop_grace_secs + 30`, stdout/stderr to `~/Library/Logs/Aether/aetherd.log`.
  `PATH` and `AETHER_HOME` from the installing shell are written into the plist, because launchd's
  `PATH` is minimal (F-30). Values are XML-escaped.
- Reinstall = bootout, **wait until launchd forgets the label** (bootout is async, F-29;
  bootstrap of a loaded label fails with rc 5, F-27), write, bootstrap. Install warns when the
  binary is a cargo `target/` output or `engine.binary` isn't on the service PATH.
- Linux writes `~/.config/systemd/user/aetherd.service` (`Restart=on-failure`, `KillMode=mixed`,
  `TimeoutStopSec`), then `daemon-reload` + `enable --now`. **UNVERIFIED (F-31):** only the unit
  text is tested; it has not run on Linux.
- Gate tests in `tests/agent.rs`: the plist is parsed by `plutil` and checked key by key; XML
  and systemd escaping; unit contents; 0644, replace, uninstall; default paths. An `#[ignore]`d
  real-launchd round trip (`cargo test --test agent -- --ignored`) loads a transient agent,
  reinstalls over it and uninstalls; removing the wait-for-unload makes it fail with rc 5.
- Real run under a transient LaunchAgent (built with `install-agent --print`): served chat;
  `kill -9` of aetherd → launchd restarted it and it swept the old engine group (F-21); `bootout`
  left no processes.
- Not done: the launchd daemon log (`aetherd.log`) is not rotated (launchd doesn't rotate;
  aetherd's own output is small, the engine's goes to the rotated `engine.log`). No
  `agent-status` command yet (`launchctl print gui/$(id -u)/io.github.ritulrajparmar.aetherd`).

**Phase 1 item 4 (presets): done** on branch `phase1-presets` (stacked on `phase1-install-agent`).
- `presets.rs`: `[[models]]` in config.toml (`name`, exactly one of `hf_repo` / absolute `path`,
  `ctx_size`, `parallel`, `cache_type_k`, `cache_type_v`, `flash_attn`, and `flags = { … }` for any
  other llama-server flag by long name) → `<root>/models.ini` (0600, atomic), written at every
  `aetherd run`. `aetherd print-presets` shows it. The first line is a "generated" header; a
  models.ini without it is hand-written, and aetherd refuses to start rather than overwrite it.
- A quantized cache gets `flash-attn = on` unless `flash_attn` is set; quantized V + `"off"` is a
  config error (F-02, F-34). Booleans in `flags` become `--flag`/`--no-flag` (F-32).
- Rejected at config load (the router would misread them or stop, F-32/F-33): names outside
  `[A-Za-z0-9._-]{1,64}` (`:` is altered by the router), values with quotes, ` ;`/` #`, newlines
  or edge whitespace, flags that duplicate a typed field, and reserved flags (`model`, `hf-repo`,
  `alias`, `host`, `port`, `api-key*`, `models-*`, short aliases). `[[models]]` together with
  `engine.models_preset` is an error. An unknown flag *name* still stops the router at startup
  (F-33); aetherd does not keep a flag list, so the engine's last log line is the error.
- Gate tests in `tests/presets.rs` (exact INI output, flash-attn rule, 26 rejection cases, file
  ownership and 0600, `--models-preset` wiring). Five mutations each fail a test.
- Real engine: an `hf_repo` model with `parallel = 2` and a local `path` with a space, quantized
  V and `flags = { jinja = false, "--temp" = 0.2 }` both served chat through the gateway; the
  children got `--no-jinja --temperature … --cache-type-v … --flash-attn`, and the scheduler
  discovered 2 slots for the first.

**Phase 1 item 3 (router control API): done** on branch `phase1-router-api` (stacked on
`phase1-presets`). Admin only (client tokens get 403 from the existing guard).
- `GET /v1/aether/models`: the router's `/models` unchanged, plus `aether.process` per entry
  (`pid`, `rss_bytes`, `footprint_bytes` of its child, matched by `--port`) and top-level `engine`
  (the router process). `procmem.rs` uses `ps` and macOS `footprint` (F-37): no FFI, no bindgen.
  Memory is `null` for an external upstream, an unloaded model, or on Linux (`footprint_bytes`).
- `POST /v1/aether/models/{id}/load|unload` → router `POST /models/load|unload {"model": id}` with
  the engine key; the router's status and body pass through (F-35: load returns 200 as soon as
  the child is spawned; a failed load shows up only in `/models` and SSE). Ids may contain `/` and
  `:` (raw or percent-encoded).
- `GET /v1/aether/models/sse`: the router's event stream relayed chunk by chunk (F-36). The
  `loaded` event carries the engine's own per-device memory (`model`, `context`, `compute`,
  `free`), which `/models` lacks. The relay ends when `Scheduler::close()` runs (new
  `Scheduler::closed()`), so an open stream never holds up graceful shutdown.
- A not-ready engine gives the usual 503/502; router connection errors give 502.
- Gate tests in `tests/router_api.rs` (403 for clients, list + `aether` object + engine key,
  load/unload forwarding and pass-through errors, id parsing, SSE relayed incrementally and ended
  on shutdown, 503) and `procmem` unit tests. Five mutations each fail a test.
- Real engine: load/unload through the API, a loaded 0.6B child at RSS 1101 MiB / footprint
  321 MiB, 6 SSE events relayed, SIGTERM with a relay open exited at once with no engine left.

**Phase 1 item 5 (recorder signals): done** on branch `phase1-recorder-signals` (stacked on
`phase1-router-api`). New evidence: F-38 (per-slot n_ctx) and F-39 (prompt-cache reuse), payloads
in `docs/facts/raw-20261203-signals/`.
- `context_overflow`: a 400 `exceed_context_size_error` (F-12), streamed or not; the row gets
  `prompt_tokens = n_prompt_tokens` and `n_ctx` from the error, and the scheduler learns n_ctx.
- `near_context_limit`: `prompt + completion ≥ 0.95·n_ctx` (total, since generation also fills
  the slot). n_ctx is discovered from `/models` `meta.n_ctx` with the slots (F-38: it is per
  slot) and shown in `/v1/aether/status` scheduler entries.
- `prompt_cache_miss` (`signals.rs`): a hash chain over tools/system/instructions + messages
  (Chat, Messages, Responses). Warns when an earlier full prompt of ≥ 256 tokens from the same
  client and model, within `[recorder] cache_window_secs` (default 600), is a prefix of this
  request and fewer than half of its tokens came from cache. Bounded memory (256 prompts per
  pair, 1024 pairs). Success responses only.
- Token accounting fixes: without `usage`, tokens come from `timings` (F-39); Anthropic prompt =
  `input_tokens + cache_read + cache_creation`.
- Recorder schema v3 adds `n_ctx` (old databases migrate in place). Gate tests in
  `tests/signals.rs` (8, real payloads); 7 mutations each fail a test.
- Real engine (ctx 2048): repeat reused 1351/1352 with no warning; after unload the same prompt
  got `prompt_cache_miss`; a 2678-token stream got `context_overflow` (n_ctx 2048); 1800 + 248
  tokens got `near_context_limit`; a v2 database upgraded to v3.

**Gate 1 soak and threat model: done** on branch `phase1-soak` (stacked on
`phase1-recorder-signals`).
- `scripts/soak.sh` runs aetherd under mixed traffic for `--duration` (default 24 h):
  interactive and agent clients, streams the client abandons mid-way, admin polling
  (status/requests/logs/clients, and on a real engine models, SSE and a model unload every ~100
  rounds), client create/revoke churn, and rejected requests (no token, forged Host). It samples
  the daemon's open FDs and memory (macOS `phys_footprint`, which counts compressed pages that
  RSS misses; RSS elsewhere) and fails if late-run maxima exceed early-run maxima (+8 FDs;
  +10 % +16 MiB), the engine restarts, any request gets an unexpected status, aetherd panics,
  or SIGTERM leaves a process. CI runs a 2-minute version against the fixture engine, which now
  answers chat completions (streams of 5 chunks, 50 ms apart).
- Checked with deliberate leaks in the proxy handler: 1 FD per request failed (6348 → 11103
  FDs), 16 KiB per request failed (105 → 179 MiB). Under RSS alone the memory leak passed, which
  is why macOS uses `phys_footprint`.
- New fact F-40 (found by the soak): unloading a model with a request in flight fails that
  request with a 500 after the router's 10 s force-kill. The soak pauses chat traffic around
  its own unloads.
- README: status updated, and a threat model covering what the gateway enforces and what it
  does not (programs running as you, and F-22: loaded models answer any local process).
- **Not yet done: the full 24 h run** (§8). Short runs so far: fixture 2 min (21,729 requests,
  FDs 28–31, memory flat, clean shutdown); real engine 5 min (b12774, Qwen3-0.6B Q8_0: 7,479
  requests plus abandoned streams, one unload and reload, FDs 33 → 33, memory 8.7 → 10.0 MiB
  while the recorder database grew, engine never restarted, clean shutdown).

**Phase 2, conformance suite: done** on branch `phase2-conformance` (stacked on `phase1-soak`).
- What clients send: Claude Code 2.1.211 captured against a local stub (structure only, no
  prompt text or ids), Codex from source at openai/codex `c32c14c`
  (`docs/facts/raw-20261203-clients/README.md`).
- Probes through aetherd on b12774 (`docs/facts/raw-20261203-conformance/`, `probe.py`):
  - **Messages (Claude Code): works as sent** (F-43): `?beta=true`, `max_tokens` 64000 above
    n_ctx, adaptive thinking, extra fields, mid-conversation `system` role; tool use, tool-result
    round trip, `stop_reason: max_tokens`, exact `count_tokens`, prefix reuse.
  - **Chat: works** (tool calls, round trip, `length`, prefix reuse).
  - **Responses (Codex): three gaps.** F-17 (CHANGED): `custom` (freeform `apply_patch`),
    `web_search` and `namespace` tools are silently dropped, so the model never sees
    `apply_patch`, and `custom_tool_call` input items get 400. F-41: a `reasoning` input item
    without a non-empty `content` array gets 400 (Codex sends `content: null`). F-42: a cut at
    `max_output_tokens` is reported as `completed`.
- aetherd fix for F-42: the recorder compares `output_tokens` with the request's
  `max_output_tokens` and records `finish_reason: max_output_tokens` plus the warning
  `truncated_as_completed` (also in `x-aether-warnings`). Gate tests in
  `tests/responses_cut.rs` (captured payloads, through the gateway); 6 mutations each fail a test.
- `tests/conformance.rs` replays the captured request bodies (with `temperature: 0`) through a
  real aetherd + engine: 25 checks over the three APIs, including the known gaps, so an engine
  change shows up as a failure. Skips unless `AETHER_E2E_LLAMA_SERVER` and `AETHER_E2E_MODEL`
  are set (§8). Run on Qwen3-0.6B Q8_0: 25/25, 25 s.
- Only one model family so far; Gate 2 needs three.

**Phase 2, Codex adapter: done** on branch `phase2-codex-adapter` (stacked on
`phase2-conformance`). `adapters.rs`, applied to `/v1/responses` only:
- F-17: a `custom` tool is sent as a `function` with one string parameter `input` (its
  description gets the grammar appended); `custom_tool_call` / `custom_tool_call_output` input
  items become `function_call` (`{"input": …}`) / `function_call_output`. In the answer, a
  `function_call` to such a tool becomes a `custom_tool_call` with the raw `input`: in
  `output_item.added` / `.done`, the final `output`, and non-stream bodies. Its argument deltas
  are dropped (Codex reads only finished items, `codex-rs/codex-api/src/sse/responses.rs`).
- F-41: `reasoning` input items without non-empty `content` are dropped.
- Requests that need none of this are forwarded byte for byte; SSE events the adapter does not
  change are passed through unchanged (not re-serialized). The recorder still inspects the
  engine's own answer.
- `web_search` and `namespace` tools are still dropped by the engine (known gaps).
- Gate tests in `tests/codex_adapter.rs` (captured payloads, chunk sizes 1/7/4096, an
  unterminated last event, through the gateway); 12 mutations each fail a test. Live suite:
  `apply_patch` reaches the model (339 vs 191 input tokens) and comes back as a
  `custom_tool_call`, streamed and not; all three F-41 shapes now get 200.
- Upstream draft: `docs/upstream/responses-custom-tools.md` (F-17, F-41, F-42).
- Not tried with the real Codex CLI (not installed here); the shapes come from its source.

**Facts that change Phase 1 plans (§6):**
- Item 2 (priority): `/slots` and `/metrics` need `?model=<id>` in router mode; 4 slots per
  model by default.
- Item 3 (router API): `/models` has **no `memory` object** (F-10), so memory must come from
  `phys_footprint` of children (F-15), not the router.
- Item 4 (presets): the router downloads only via a preset `hf-repo` (F-04b). Preset keys are
  long flag names without `--`. Quantized V cache needs `flash-attn = on` (F-02, verified
  failure).
- Item 5 (recorder): n_ctx comes from `/props?model=` or `/models` `meta.n_ctx`, **not**
  `context_length` (F-11). Overflow is a 400 `exceed_context_size_error` with `n_prompt_tokens` and
  `n_ctx`, even for streams (F-12). Captured payloads are in `docs/facts/raw-20261202T155243/`.

**Still UNVERIFIED:** F-05 memory release while sleeping; F-15 cross-check against Activity
Monitor; F-17 (Phase 2); F-18 default wired limit (needs sudo); F-20; the Linux x64 asset (hash
recorded, not run); M-03.

**Scaffold** (from the previous session; now green on macOS too: 28 tests, `cargo clippy
--all-targets -- -D warnings` and `cargo fmt --check` clean):

- Supervisor: router-mode args (no `-m`), random loopback port, API key file, process group,
  SIGTERM→grace→SIGKILL to the whole group, PID file plus sweep of a stale engine after a daemon
  crash (it never kills unrelated PIDs), byte-wise pipe draining that tolerates invalid UTF-8,
  crash restart with exponential backoff, and `Starting/Ready/Failed/Stopped` state over `watch`.
- Gateway: Host allow-list (DNS rebinding returns 403), Origin allow-list, constant-time token
  check (`Authorization: Bearer` or `x-api-key`), passthrough of `/v1/{chat/completions,
  completions, responses, messages, messages/count_tokens, embeddings, rerank, models}` with
  upstream status and headers preserved. Responses are never forced to `text/event-stream`. The
  client token is never forwarded; the engine key is swapped in. Other `/v1/*` paths return 404.
  Engine not ready returns 503 with `Retry-After`; engine failed returns 502.
- Flight recorder: SQLite rows for every request, including aborted streams (recorded on drop).
  Warnings: `tool_call_cut_by_length`, `invalid_tool_call_json`, `incomplete_stream`.
  Non-streaming responses also get an `x-aether-warnings` header. `GET /v1/aether/requests`,
  `/v1/aether/status`, `/v1/aether/logs`.
- CLI: `aetherd run | token | print-args | print-config`.
- End-to-end smoke test of the real binary with the fixture engine: 401 without a token, 403 on a
  forged Host, after `kill -9` of the daemon the stale engine is swept on restart, and SIGTERM
  leaves no processes.


## 5. Ground rules (also in CLAUDE.md)

1. **Facts before code.** Never invent APIs, flags or crate versions. Check `llama-server --help`,
   docs.rs and crates.io. Code may rely only on facts marked VERIFIED or CHANGED in
   `docs/FACTS.md`. If an observation contradicts this file, stop, update FACTS.md, then adapt.
2. **Never hold a lock across `.await`.** Shared state uses `watch`, channels or short sync locks.
3. **Every child process:** own process group, drained pipes, SIGTERM→SIGKILL, reaped, swept.
4. **Gateway invariants (tested):** loopback-only bind, Host check, Origin check, token on every
   route except `/health`, headers passed through, client token never forwarded upstream.
5. **No `unsafe`** except the documented sqlite-vec registration (Phase 2) and the test fixture.
6. **No telemetry.** No network calls except to loopback engines and, when the user asks,
   Hugging Face downloads (via the router).
7. Every PR passes `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and
   `cargo test`. CI runs on macOS and Linux.
8. One focused PR per sub-step. Each gate's tests are written **before** its feature.
9. Mark anything you could not verify as UNVERIFIED in FACTS.md and in your summary.

## 6. Roadmap with exit gates

### Phase 0 — Fact spike (on the target Mac, about 1 day of agent time)
- Install a pinned official llama.cpp macOS-arm64 release (not Homebrew, for anything
  distributed). Record the build number and SHA256 in `engines.lock`.
- Run `scripts/probe.sh <llama-server> ggml-org/Qwen3-0.6B-GGUF:Q8_0` (or any small model) and
  resolve every UNVERIFIED item in FACTS.md (F-01…F-18). Add an oversized-prompt probe for F-12.
- Adjust code to the facts:
  - if `/health` is not 200 on an idle router (F-09), change readiness in `supervisor.rs`;
  - if `--api-key-file` is absent (F-03), default `api_key_mode` to `arg`;
  - if CORS is confirmed (F-07), default `cors_origins` to `"http://127.0.0.1"`-style loopback.
- **Gate 0:** every F-item is VERIFIED, CHANGED or N/A with evidence, and `aetherd run` against
  the real llama-server serves a chat completion through the gateway.

### Phase 1 — Finish the daemon core
Remaining items (the scaffold covers the rest):
1. **Per-client tokens**: a `clients` table (name, token hash, priority class
   `interactive|agent|batch`, optional rate and concurrency limits). The admin token creates and
   revokes clients through `POST/DELETE /v1/aether/clients`. Record the client name in the
   flight recorder. Store only a SHA-256 of each token.
2. **Priority**: a semaphore per class, so an interactive request is never queued behind more
   than N agent requests. Size it from the engine's slot count (`/slots`, F-10).
3. **Router control API** (admin only): `GET /v1/aether/models` (router `/models` plus
   memory), `POST /v1/aether/models/{id}/load|unload`, and an SSE relay of `/models/sse`.
4. **Preset INI generation** from `config.toml` `[[models]]` entries into `models.ini`
   (`--models-preset`). Use `-fa on` whenever `cache-type-k/v` is quantized (F-02). Raw flags
   per model are allowed and appended verbatim.
5. **Recorder truncation and cache signals** once F-11…F-13 are verified: `near_context_limit`
   (prompt_tokens ≥ 0.95·n_ctx), `context_overflow` (error shape from F-12), and
   `prompt_cache_miss` (cache reuse 0 on a prefix seen within N minutes for the same client and
   model). Unit-test each with captured real payloads from `docs/facts/raw-*/`.
6. **Logs**: rotating file in `logs/engine.log` alongside the ring buffer.
7. **Packaging for the service**: `aetherd install-agent` writes a LaunchAgent (macOS,
   `KeepAlive{SuccessfulExit=false}`, `ProcessType=Adaptive`, logs in `~/Library/Logs/Aether`)
   or a systemd user unit (Linux). The app bundle (Phase 5) switches to `SMAppService`.
- **Gate 1 (automated):** existing tests stay green, plus: a client token can't call admin
  routes; a revoked token gets 401; with N agent requests saturating the engine, an interactive
  request starts within one slot turnover; a 24-hour soak (`scripts/soak.sh`)
  keeps the FD count constant and RSS bounded; real-engine integration tests run in CI only
  when `AETHER_E2E_LLAMA_SERVER` is set.

### Phase 2 — Agents and knowledge (MVP complete after this)
- `presets/{claude-code,codex,opencode,continue,aider}.toml`: context size, `--cache-ram`,
  reasoning format, sampling, and the client-side env and config snippet to paste (e.g.
  `ANTHROPIC_BASE_URL=http://127.0.0.1:47615`, `ANTHROPIC_AUTH_TOKEN=<client token>`).
- `crates/aetherd/tests/conformance/`: scripted tool-call, multi-turn, long-prefix-reuse and
  length-cut cases for each wire format (Messages, Responses including non-`function` tool types
  (F-17), Chat). Runs against a live engine. Where llama-server fails, add a minimal adapter in
  a new `adapters.rs` and an upstream PR draft.
- **Knowledge index** (new crate `crates/aether-knowledge`):
  - deps: `rusqlite 0.43 bundled`, `sqlite-vec 0.1.9` (brute-force KNN; no alpha builds),
    `zerocopy 0.8` (`IntoBytes`) or `bytemuck`, `notify`, `pdfium-render 0.9.x` (bundle and
    sign libpdfium) with `pdf-extract 0.12.x` as a fallback.
  - Register sqlite-vec with `sqlite3_auto_extension` **once, before any `Connection::open`**,
    with an explicitly typed fn pointer (C-05).
  - Schema: `workspaces`; `documents(id, workspace_id, source_path, sha256, mtime,
    UNIQUE(workspace_id, source_path))`; `chunks(id, document_id REFERENCES documents ON
    DELETE CASCADE, ord, text, page, heading_path, n_tokens)`; external-content FTS5
    `chunks_fts`; `indexes(id, embedding_model, dim, prefix_scheme, status)`; one `vec0` table
    per index (rowid = chunk id), with vec0 rows deleted explicitly in the same transaction.
  - Ingest: `notify` watcher, sha256 change detection, text with page numbers, token-based
    structural chunks via the engine's `/tokenize` with 10–15% overlap.
  - Embeddings: Qwen3-Embedding-0.6B by default (1024-d, last-token pooling, instruction on
    queries; M-02). For nomic-embed-text-v1.5, **always** add `search_query: ` /
    `search_document: ` (M-01). A model change means a new index, a background re-embed, then
    an atomic swap.
  - Retrieval: bm25 top-50 plus KNN top-50, fused with RRF, then Qwen3-Reranker-0.6B (official
    GGUF, M-03) down to the top 5–8, with page-level citations. If the reranker is unavailable,
    return `degraded: true`; never silently fall back.
  - Serve as `POST /v1/aether/search` and as an **MCP server** (stdio plus streamable HTTP)
    with `search_notes`, `get_passage`, `list_workspaces`.
- **Gate 2:** conformance is green on 3 model families; `tests/rag_eval` (a known-answer set you
  build from public-domain docs) meets the recall@5 threshold written in FACTS.md; swapping the
  embedding model causes no downtime.

### Phase 3 — SwiftUI client (`macos/`, macOS 15+, Swift 6 strict concurrency)
- Use `@MainActor @Observable` view models and keep networking in nonisolated async functions.
  Write a **spec-compliant SSE parser** (blank-line event boundaries, `event:`/`id:`, multi-line
  `data:`, `\r\n`, `[DONE]`, error events), not `bytes.lines`. Batch token appends every ~30–60 ms.
- Read host and port from `run/state.json` and the token from the Keychain (Phase 3 adds a
  Keychain mirror to `auth.rs`). **Never hard-code a URL** (the original had `http://127.0.0`).
- Views: menu bar (engine state, loaded models, memory, unload), chat, models, flight recorder,
  knowledge, settings with a raw-flags editor.
- **Gate 3:** idle and active footprint measured with `footprint`/Instruments and published in
  the README (no "~30 MB" claims without numbers); the UI stays responsive while aetherd restarts.

### Phase 4 — Compare lab, MLX, LAN
- Compare lab: one prompt set across models and quants, recording speed, task score and
  token-level divergence, with CSV export.
- oMLX as an external backend (127.0.0.1 with `--api-key`). The memory arbiter combines router
  memory measurements, `iogpu.wired_limit_mb`, memory pressure and `phys_footprint` (F-15, F-18)
  and evicts before the system swaps.
- LAN mode: off by default; per-device tokens, TLS, quotas.
- **Gate 4:** a scripted two-engine load never triggers swap; the LAN pen-test checklist passes.

### Phase 5 — Distribution
- Developer ID signing with the hardened runtime and notarization for the app, `aetherd`, the
  bundled `llama-server` and libpdfium; staple. `SMAppService.agent` for login. Linux: systemd
  user unit. ACKNOWLEDGEMENTS with the llama.cpp and MLX MIT notices and a per-model license
  display.
- **Gate 5:** `spctl --assess` passes on a clean Mac; uninstalling leaves no agent running.

**Backlog (no evidence of demand yet; don't build until users ask):** scheduled automations,
thermal and battery throttling, automatic pairing of speculative-decoding draft models, tracking
model re-uploads on Hugging Face.

## 7. Where to start (next session)

1. `cargo test && cargo clippy --all-targets -- -D warnings`. Everything must be green before
   you change anything. (On the Mac, Rust is in `~/.cargo/bin`; run `. "$HOME/.cargo/env"` first.)
2. Phase 0 is done (§4). Start **Phase 1**, using the "Facts that change Phase 1 plans" in §4.
   Phase 1 is done (§4; item 7 is unverified on Linux, F-31). Run the full 24 h soak on the
   real engine once (§8) and record the result in §4.
   Phase 2 next steps, in order: (a) run the conformance suite on two more model families
   (Gate 2), and with the real Codex CLI once it is installed. (b) Agent presets
   (`presets/`), each with a passing conformance case. (c) The knowledge index.
3. Work one sub-step per PR, writing its gate test first. Real-engine runs: point
   `engine.binary` at `.engines/llama-b12774/llama-server` and put presets in `models.ini`.

## 8. Using it today (with the fixture or a real engine)

```bash
cargo build --release
./target/release/aetherd print-args        # exact llama-server command line
./target/release/aetherd token             # gateway URL + token file path
./target/release/aetherd run               # supervise llama-server from PATH
# or front an existing server instead of supervising one:
#   config.toml:  upstream_override = "http://127.0.0.1:9931"
TOKEN=$(cat "$HOME/Library/Application Support/Aether/token")
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:47615/v1/models
curl -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:47615/v1/aether/requests?limit=5"
# per-client tokens (admin token only); the response shows the client token once
curl -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"name":"claude-code","priority":"agent"}' http://127.0.0.1:47615/v1/aether/clients
curl -X DELETE -H "Authorization: Bearer $TOKEN" http://127.0.0.1:47615/v1/aether/clients/claude-code
# engine output: <data dir>/logs/engine.log (rotated; [engine_log] max_bytes / keep in config.toml)
tail -f "$HOME/Library/Application Support/Aether/logs/engine.log"
# models: add [[models]] to config.toml; aetherd writes models.ini at startup
#   [[models]]
#   name = "qwen3-0.6b"
#   hf_repo = "ggml-org/Qwen3-0.6B-GGUF:Q8_0"
#   ctx_size = 8192
#   cache_type_v = "q8_0"            # flash-attn = on is added
#   flags = { n-gpu-layers = 99 }    # any other llama-server flag, by long name
./target/release/aetherd print-presets
# router control (admin token)
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:47615/v1/aether/models   # + memory
curl -X POST -H "Authorization: Bearer $TOKEN" http://127.0.0.1:47615/v1/aether/models/qwen3-0.6b/load
curl -N -H "Authorization: Bearer $TOKEN" http://127.0.0.1:47615/v1/aether/models/sse
# recorder warnings now include context_overflow, near_context_limit, prompt_cache_miss
#   ([recorder] cache_window_secs = 600 sets the prompt-cache window)
# run as a per-user service (LaunchAgent / systemd user unit); restarts after a crash
./target/release/aetherd install-agent --print   # show the plist/unit first
./target/release/aetherd install-agent           # copy the binary somewhere stable first
./target/release/aetherd uninstall-agent
# Gate 1 soak: fixture engine by default; prints PASS/FAIL per check, exit 1 on failure
scripts/soak.sh --duration 2m --interval 5s                      # quick (CI runs this)
scripts/soak.sh --release --engine .engines/llama-b12774/llama-server \
  --model /path/to/model.gguf                                    # the 24 h Gate 1 run
# Phase 2 conformance suite (live engine; ~30 s with a 0.6B model)
AETHER_E2E_LLAMA_SERVER=.engines/llama-b12774/llama-server AETHER_E2E_MODEL=/path/to/model.gguf \
  cargo test --test conformance -- --nocapture
```

## 9. Why the original Google AI handoff was replaced (errata summary)

Full table with sources: `docs/research/gap-analysis.md` §"Twenty-four defects".

- **Premise:** its custom hot-swap daemon duplicates llama-server router mode (LRU,
  memory-aware eviction, idle sleep, downloads, OpenAI Chat/Responses plus Anthropic Messages).
- **Won't compile or start:** axum 0.7 `/:id` routes (0.8 needs `{id}` and panics on `:`);
  zerocopy `AsBytes` (renamed `IntoBytes`). Other pins were stale: reqwest 0.12, rusqlite 0.32,
  sqlite-vec 0.1.6, pdf-extract 0.7.
- **Process bugs:** a mutex held across a 30 s health poll; SIGKILL-only shutdown with zombies;
  no process group (orphans holding GBs); stdout piped but never read (hangs at about 64 KiB);
  hard-coded ports 8080/8081 (llama-server's own default is reportedly 9931 now).
- **Proxy bugs:** every response forced to `text/event-stream`; no `/v1/models`.
- **Security:** no auth, wildcard CORS, no Host check (the DNS-rebinding class of Ollama
  CVE-2024-28224).
- **Flags:** a quantized V cache needs `-fa on`; `--draft*`, `--mlock`/`--no-mmap` replaced.
- **RAG:** `source_path UNIQUE` across workspaces; no embedding-model versioning; missing nomic
  prefixes; word chunks; vector-only search; no reranking.
- **Swift:** truncated `http://127.0.0` URLs; `bytes.lines` used as an SSE parser.
- **Distribution:** unsigned apps no longer open on Sequoia; a hand-written plist instead of
  `SMAppService`; Homebrew binaries aren't relocatable; Open WebUI isn't MIT since v0.6.6.
- **Unmeasured claims:** "~30 MB" UI and "0 MB when closed" (a `MenuBarExtra` app keeps running).

## 10. Master prompt (paste into Claude Code at the repo root)

```text
You are continuing Project Aether. Read HANDOFF.md fully, then CLAUDE.md, docs/FACTS.md and
docs/research/gap-analysis.md. Follow HANDOFF.md §7 "Where to start". Rules: never invent APIs,
flags or crate versions (verify on crates.io/docs.rs/`llama-server --help`); code may only rely on
VERIFIED facts in docs/FACTS.md; write each gate's tests first; keep `cargo fmt --check`,
`cargo clippy --all-targets -- -D warnings` and `cargo test` green; never hold a lock across
.await; never reimplement what llama-server router mode already does; one focused commit per
sub-step. At the end of each session, update HANDOFF.md §4 "Current status" and list anything
left UNVERIFIED.
```
