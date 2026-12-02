# Build Aether as a control plane, not another chat app

Aether should not try to be another LM Studio, because in December 2026 most of what the Google AI handoff planned is already built upstream. llama-server's router mode now loads, evicts, sleeps and downloads models and speaks OpenAI Chat, Responses and Anthropic Messages. The MIT-licensed Llama App from the llama.cpp team and Hugging Face already ships a 4 MB native Mac menu-bar front end over it. oMLX already covers native-UI MLX serving with an SSD KV cache. What nobody ships is the layer between those engines and the clients that use them. That layer catches failures that look like success: silently truncated context, prompt caches that miss without saying so, and tool calls that arrive malformed or cut short. It also provides secure multi-client access with per-app tokens, accounts for host-level unified memory across llama.cpp and MLX, keeps a personal knowledge index with hybrid search, reranking and citations, and lets you compare models on your own prompts. So Aether should be **narrowed to an open, headless "local AI control plane"**. It supervises an unmodified llama-server router (and optionally oMLX) and sends fixes upstream instead of forking. The SwiftUI app becomes a thin client, built after the daemon proves itself. The handoff's code has at least twenty concrete defects, two of which stop it from compiling or starting: axum 0.8 route syntax and the zerocopy `IntoBytes` rename. Others are security holes, notably the absence of authentication and of DNS-rebinding protection, the same class of flaw behind Ollama's CVE-2024-28224. Several claims need on-device verification before you rely on them: llama-server's new default port 9931, the "~30 MB" UI memory figure, and the macOS GPU wired-memory default. The corrected plan, the errata table and a phased agent prompt with verification gates follow.

## Upstream already shipped the hot-swap daemon the handoff designed

The handoff's central idea was a Rust daemon that hot-swaps llama-server processes on different ports, reaps idle models and fronts them with an OpenAI-compatible API. That idea is now largely redundant. Launched with no model, llama-server becomes a **router that spawns one child process per model**, forwards each request by its `model` field, and evicts least-recently-used models once `--models-max` (default 4) is reached. Optionally it evicts by measured device memory as well: `--models-memory-margin` launches short-lived probe children that measure each model's minimum and maximum footprint. The router also offers `POST /models/load` and `/models/unload`, Hugging Face downloads with progress, a `GET /models/sse` event stream, INI presets via `--models-preset`, and idle sleep via `--sleep-idle-seconds` that unloads model and KV cache. Health and metrics polls do not wake a sleeping model ([llama-server README](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md)). The same server exposes `/v1/chat/completions`, `/v1/responses`, `/v1/embeddings`, Anthropic `/v1/messages` with `count_tokens`, reranking, `/slots` and Prometheus `/metrics`. Router mode first shipped in December 2025 ([HF blog](https://huggingface.co/blog/ggml-org/model-management-in-llamacpp)).

The router leaves real gaps, and they define what Aether still uniquely adds. The README itself states that **"Host (CPU) memory is assumed to be unlimited"** and that "mmproj are not included in the measurements yet". On Apple Silicon the GPU's "device" memory is a wired slice of the same unified RAM the desktop uses ([README](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md)). The router does not arbitrate against an MLX server running next to it. Nor does it pin models or apply per-model idle TTLs, which users have requested ([discussion #17979](https://github.com/ggml-org/llama.cpp/discussions/17979)). It authenticates with one shared key and no per-client identity or quotas. And it exposes cache misses and context truncation only in logs. Its defaults are also unsafe for a desktop that runs a browser. `--cors-origins` defaults to `*`, credentials are echoed when enabled, and neither `--api-key` nor any other key is set by default ([README](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md)). Because llama.cpp tags roughly ten builds a day and removes flags outright, a supervisor must pin a build and detect capabilities from `--help` or `/props`. The removed flags include the old `--draft*` family and the `--mlock`/`--no-mmap` pairing that `-lm/--load-mode` replaced ([Releases](https://github.com/ggml-org/llama.cpp/releases)). Homebrew now ships llama.cpp as semver 1.1.0 on a separate `ggml` formula ([Homebrew](https://formulae.brew.sh/formula/llama.cpp)).

Spawning the server is still correct, and linking libllama is not. The router "never touches a GPU" itself and isolates every model in a child process. That design contains Metal crashes, frees memory cleanly when a process is killed, and keeps server-layer features such as template, tool and reasoning parsing and the Anthropic and Responses APIs out of the daemon's build ([README](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md)). Aether should therefore supervise **exactly one router-mode llama-server**. It drives that server over its management API, generates the preset INI from its own config, and never juggles ports per model.

On MLX the picture is similar. The upstream docs say outright that `mlx_lm.server` "is not recommended for production" ([SERVER.md](https://raw.githubusercontent.com/ml-explore/mlx-lm/main/mlx_lm/SERVER.md)). oMLX (Apache-2.0, v0.8.4) already provides LRU eviction, pinning, per-model TTL, a process memory cap (default system RAM minus 8 GB), continuous batching, a two-tier RAM/SSD KV cache that survives restarts, and `--api-key` ([oMLX](https://github.com/jundot/omlx)). MLX's speed advantage is real but uneven. On an M5 Pro, an arXiv benchmark found decode roughly at parity on MoE models (Gemma-4-26B-A4B at 83.3 tok/s in llama.cpp versus 87.0 in mlx-lm) and MLX ahead on small dense models (103.3 versus 146.9). Prefill gaps were much larger ([BaseRT, arXiv 2607.19438](https://arxiv.org/html/2607.19438v1)). Secondary reports find MLX about 50% slower than llama.cpp past 30K context on an M3 Ultra ([yage.ai](https://yage.ai/share/mlx-apple-silicon-en-20260331.html)). The right stance is that llama.cpp is the baseline engine and MLX through oMLX is an optional second backend. Aether arbitrates memory between them and does not reimplement either.

## Llama App and oMLX cover the shell, but not correctness, knowledge or trust

The competitive map has split three ways. Polished but closed or Electron apps form one group: LM Studio, Msty, Jan, AnythingLLM and the Open WebUI desktop app. Native, light servers form another: Llama App, oMLX, Lemonade, KoboldCpp and llama-swap. New engines such as Strata and Splash form the third ([vdf.ai roundup](https://vdf.ai/blog/best-local-llm-apps/)). **Llama App meets four of the user's five criteria**. It is MIT, native, exposes "every llama.cpp setting… in one plain-text file", and serves OpenAI and Anthropic APIs on localhost:9931. But its site mentions no RAG or MCP, its server has no password, and Mac builds include Sentry error reporting ([llama.app](https://llama.app/); [vdf](https://vdf.ai/blog/best-local-llm-apps/)). oMLX covers open source, a native UI, headless mode, MCP and chat attachments, but it is Mac and MLX only, has no llama.cpp flags, and handles documents only as attachments rather than through a persistent index ([oMLX](https://github.com/jundot/omlx)). The apps with strong RAG are either Electron (AnythingLLM, which also sends PostHog telemetry by default; Jan) or closed (Msty, LM Studio). No surveyed tool combines open source, a native low-RAM UI, a headless API, a real knowledge index and raw llama.cpp control.

The user's highest-pain problems lie elsewhere, and none of these products solves them. Across issue trackers, the common thread is **silent failure: a 200 OK that is wrong or slow, with the only evidence in a server log**. Ollama's default 4096 context keeps the tail of a prompt, so an agent's system prompt is the first thing dropped ([r/LocalLLM](https://www.reddit.com/r/LocalLLM/comments/1v0x29w/psadiscussion_ollamas_default_4096_context/); [objectgraph](https://objectgraph.com/blog/ollama-truncating-input-prompt-context-length/)). llama.cpp hybrid and SWA models force "full prompt re-processing" that is logged but never returned to the client ([#19794](https://github.com/ggml-org/llama.cpp/issues/19794); [Particula](https://particula.tech/blog/prompt-reprocessing-swa-hybrid-models-kv-cache)). Sub-agent use has produced 86–113 second "prompt cache update" stalls that slow a concurrent slot to 0.22 tok/s ([#20033](https://github.com/ggml-org/llama.cpp/issues/20033)). Tool calls truncated by a token limit have been "handed over as if it were complete" to file-writing agents ([ollama#17562](https://github.com/ollama/ollama/issues/17562)). Template parsing breaks per model family across LM Studio, Ollama, Zed and OpenCode ([lmstudio#827](https://github.com/lmstudio-ai/lmstudio-bug-tracker/issues/827); [zed#42736](https://github.com/zed-industries/zed/issues/42736); [opencode#1034](https://github.com/anomalyco/opencode/issues/1034)). Coding agents have also converged on two wire formats beyond Chat Completions. Claude Code uses Anthropic Messages. Codex CLI uses only Responses, and llama-server's native Responses endpoint rejects Codex's non-`function` tool types ([Wolfinger](https://michaelwolfinger.com/blog/2026/codex-cli-local-model-lm-studio-ollama/); [codex-guide](https://github.com/ivanopcode/gpt-oss-local-codex-guide)).

Three more gaps are well evidenced. The first is security. **175,108 Ollama hosts were found exposed without authentication** ([The Hacker News](https://thehackernews.com/2026/01/researchers-find-175000-publicly.html?m=1)), and Ollama's local daemon has no setting of its own for auth ([CSA](https://labs.cloudsecurityalliance.org/research/csa-research-note-exposed-ollama-third-party-occupation-2026/)). The second is RAG fragility. Open WebUI's hybrid search can return empty results or silently fall back to vector-only search when the reranker fails ([discussion #13221](https://github.com/open-webui/open-webui/discussions/13221); [RAG troubleshooting](https://docs.openwebui.com/troubleshooting/rag/)), and AnythingLLM users report shallow retrieval and folder-sync problems ([r/Rag](https://www.reddit.com/r/Rag/comments/1tyd87d/local_rag_over_300_pdfs_anythingllm_ollama/)). The third is "will it fit" estimation. Simple KV formulas are "wrong, sometimes by an order of magnitude" for recent mixed-attention models, and a model that fits headless can spill onto a live desktop and fall from 10 to 2.5 tok/s ([HF forum](https://discuss.huggingface.co/t/will-it-fit-on-my-gpu-building-an-llm-vram-calculator-that-models-each-architectures-real-kv-cache/190291)). Model files are duplicated across Ollama, LM Studio and the HF cache ([ollama#8506](https://github.com/ollama/ollama/issues/8506)). Sustainability evidence points one way: Ollama's GGML fork was eventually abandoned for a direct llama.cpp dependency ([AI Weekly](https://aiweekly.co/alerts/ollama-drops-custom-ggml-fork-for-llamacpp)), and its attribution controversy became a lasting trust liability ([HN](https://news.ycombinator.com/item?id=44003741)). A newcomer should **depend on unmodified upstreams, credit them visibly, and differentiate above them**.

### Recommended positioning: narrow, differentiate and contribute

The steelman for simply contributing to Llama App is strong. It comes from the engine's own team, shares the router, and is already native and MIT. But RAG, per-client security, cross-engine memory arbitration and request-level diagnostics are product decisions outside a core inference project's charter. They also matter most on Linux home servers, where Llama App offers only CLI tools. The recommendation is therefore a split. **Aether is an engine-agnostic control plane**: a headless daemon for macOS and Linux with a thin native Mac client. It runs alongside Llama App or oMLX and can adopt an existing router rather than compete with it. Generic engine improvements go upstream as pull requests to llama.cpp: router pinning and TTL, host-memory and mmproj accounting, Responses tool-type tolerance, and exposing truncation and cache-miss flags in response bodies. Aether's unique surface comes down to six components. A **flight recorder** gives every request a record of context limit, prompt tokens, a truncation flag, cache reuse, tool-call validity, TTFT and tok/s. **Agent conformance** pairs per-agent presets with a published test suite for Claude Code, Codex, OpenCode, Continue and Aider. A **secure gateway** issues per-client tokens, checks Host and Origin, and applies priorities or quotas so an agent cannot starve chat. A **unified-memory arbiter** does accounting across llama.cpp and MLX. A **knowledge index** combines hybrid BM25 and vector search with reranking, file watching, page-level citations and a known-answer eval panel, exposed both over HTTP and as an MCP server. A **compare lab** runs your own prompts across models and quants and reports speed, task score and divergence. The research found evidence for each underlying pain; the integrated product is an inference from that evidence.

## Twenty-four defects in the Google AI handoff

The table lists every confirmed or strongly inferred error. "Verify" marks items that must be confirmed on the target machine before they shape the code.

| # | Handoff claim or code | Problem | Correction | Source / status |
|---|---|---|---|---|
| 1 | `axum = "0.7"` with routes like `/models/:id` | axum 0.8 changed path syntax, and the old form **panics at startup** | `axum = "0.8"` (0.8.9 current); use `/models/{id}` and `/{*rest}` | [axum CHANGELOG](https://github.com/tokio-rs/axum/blob/main/axum/CHANGELOG.md) |
| 2 | `zerocopy = "0.7"`, `use zerocopy::AsBytes` | `AsBytes` was renamed `IntoBytes` in 0.8 | `zerocopy = { version = "0.8", features = ["derive"] }` with `IntoBytes`, or drop it and use `f32::to_le_bytes` or `bytemuck` | [zerocopy #251](https://github.com/google/zerocopy/issues/251); [crates.io](https://crates.io/crates/zerocopy) |
| 3 | reqwest 0.12, rusqlite 0.32, sqlite-vec 0.1.6, pdf-extract 0.7 | All stale (copied from sqlite-vec's outdated Rust docs) | reqwest 0.13.5, rusqlite 0.43.0 (`bundled`), sqlite-vec 0.1.9, pdf-extract 0.12.1; check reqwest 0.13 TLS defaults (**verify**) | [crates.io](https://crates.io/crates/rusqlite); [sqlite-vec rust.md](https://github.com/asg017/sqlite-vec/blob/main/site/using/rust.md) |
| 4 | sqlite-vec presented as a vector "index" | Stable 0.1.9 does brute-force KNN only; DiskANN is alpha; the project is pre-v1 | Treat it as brute force (fine up to about 10^5 chunks); use partition keys and quantization; never mix alpha builds | [sqlite-vec README](https://github.com/asg017/sqlite-vec); [issue #25](https://github.com/asg017/sqlite-vec/issues/25) |
| 5 | `sqlite3_auto_extension(transmute(...))` called anywhere | Auto-extension applies only to connections opened afterwards; the untyped transmute erases the fn type | Register once before any `Connection::open`, with an explicitly typed transmute, or load per connection | [sqlite-vec rust.md](https://github.com/asg017/sqlite-vec/blob/main/site/using/rust.md) |
| 6 | "Move the daemon off 8080 because llama-server uses 8080" | The README now says llama-server defaults to **127.0.0.1:9931** (Docker examples still use 8080); the real bug is any fixed port | Run llama-server on a Unix socket (`--host /…/llama.sock`) or a free ephemeral port; give the daemon a configurable port recorded in a state file. **Verify** 9931 with `llama-server --help` | [README](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md) |
| 7 | Custom per-model process pool, hot-swap and idle reaper | Duplicates router mode (LRU, memory-aware eviction, sleep, downloads, SSE) | Supervise one router; generate `--models-preset`; drive `/models/*` | [README](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md) |
| 8 | Mutex guard held across the 30 s health-poll loop | Serializes every request behind model start-up | `Starting/Ready/Failed` state in `tokio::sync::watch` or `RwLock`; never hold a guard across `.await` | Code review |
| 9 | `child.kill()` in the reaper | Sends SIGKILL with no graceful shutdown; with `std::process` it leaves a zombie | SIGTERM, wait with a timeout, then SIGKILL; always `wait()`; `kill_on_drop(true)`. **Verify** tokio `Child::kill` semantics | [tokio Child docs](https://docs.rs/tokio/latest/tokio/process/struct.Child.html) |
| 10 | No orphan handling | A daemon crash leaves llama-server holding GBs of RAM; macOS has no `PR_SET_PDEATHSIG` | `process_group(0)` and kill the group; a PID file plus stale-process sweep at start-up; a launchd job kills its process group by default | Code review |
| 11 | stdout/stderr `Stdio::piped()` never read | The pipe buffer (~64 KiB) fills and llama-server blocks and hangs | Drain pipes line by line into a ring buffer and log file, or redirect to a file | Code review |
| 12 | Proxy forces `Content-Type: text/event-stream` | Breaks `stream:false`, `/v1/embeddings` and error bodies | Copy the upstream status and headers; `Body::from_stream(resp.bytes_stream())` | Code review |
| 13 | No `/v1/models` | OpenAI clients (Continue, Open WebUI, etc.) cannot discover models | Proxy or synthesize `/v1/models` | Code review |
| 14 | No auth, `*` CORS, no Host check | Any web page can reach a localhost API through DNS rebinding (Ollama CVE-2024-28224, exploitable "in as little as 3 seconds") | Random bearer token (Keychain or 0600 file); Host allow-list; Origin allow-list; llama-server with `--api-key-file` and `--cors-origins localhost` or a Unix socket | [NCC Group](https://www.nccgroup.com/research/technical-advisory-ollama-dns-rebinding-attack-cve-2024-28224/); [README](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md) |
| 15 | Bare `-fa` together with `-ctv q8_0` | `-fa` now takes `on|off|auto`; a quantized V cache **throws without flash attention** | `-fa on` whenever `-ctk`/`-ctv` is quantized | [llama-context.cpp](https://github.com/ggml-org/llama.cpp/blob/master/src/llama-context.cpp) |
| 16 | `--draft`, `--draft-max`, `--mlock`/`--no-mmap` style flags | Removed or replaced (`--spec-draft-*`, `--spec-type`, `-lm/--load-mode`) | Use current flags; pin a build; probe `--help` | [README](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md) |
| 17 | nomic-embed-text-v1.5 embeddings with no prefixes | Retrieval silently degrades without `search_query:` / `search_document:` | The daemon adds prefixes by role; store `dim=768`. Better default: Qwen3-Embedding-0.6B (1024-d, `--pooling last`, query instruction) | [nomic card](https://huggingface.co/nomic-ai/nomic-embed-text-v1.5); [Qwen blog](https://qwenlm.github.io/blog/qwen3-embedding/) |
| 18 | `source_path TEXT UNIQUE` | One file cannot belong to two workspaces | `UNIQUE(workspace_id, source_path)`, a sha256 content hash, cascade deletes, explicit vec0 row deletion | [vec0 docs](https://github.com/asg017/sqlite-vec/blob/main/site/features/vec0.md) |
| 19 | One vector table, no model metadata | Changing the embedding model mixes incompatible vectors | An `indexes` table (model, dim, prefix scheme); one vec0 table per index; re-embed in the background, then swap | Code review |
| 20 | Word-count chunks, vector-only search, no rerank | Below the 2026 baseline; can overflow the embedder's context | Token-based structural chunks with 10–15% overlap; FTS5 bm25 plus vec0 with RRF; Qwen3-Reranker-0.6B via `--rerank` | [Qwen blog](https://qwenlm.github.io/blog/qwen3-embedding/); [README](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md) |
| 21 | Swift base URL `http://127.0.0` | Not loopback (resolves to 127.0.0.0 at best) | Read host, port and token from the daemon state file and Keychain | Code review |
| 22 | `URLSession.bytes(for:).lines` as the SSE parser | Drops blank-line delimiters; no `event:`/`id:`/multi-line/`\r\n` handling | A minimal spec-compliant SSE parser; handle `[DONE]` and error events; cancellation via `Task` | Code review |
| 23 | "SwiftUI app idles at ~30 MB" | No rigorous measurement exists; published desktop-framework numbers vary from 5 MB to 268 MB depending on method | Treat it as a target and measure with `footprint`/Instruments (**verify**) | [dawloom](https://dawloom.com/blog/tauri-or-electron-in-2026/); [dev.to](https://dev.to/arvindh_httpbot/native-vs-electron-api-clients-on-mac-i-measured-so-you-dont-have-to-1mbc) |
| 24 | Distribute unsigned; hand-written plist in `~/Library/LaunchAgents`; reference the Homebrew `llama-server`; "Open WebUI is MIT, bundle it" | Sequoia removed the Control-click Gatekeeper bypass; Homebrew binaries are not relocatable; Open WebUI has had a **branding-restricted, non-OSI license since v0.6.6** | Developer ID signing, hardened runtime and notarization (including the bundled `llama-server`); `SMAppService.agent`; bundle official release builds; do not embed Open WebUI | [Apple](https://developer.apple.com/news/?id=saqachfa); [Open WebUI license](https://docs.openwebui.com/license/) |

Three handoff assumptions are not provably wrong but remain unverified. The macOS GPU wired-memory default of about 75% of RAM, adjustable with `sudo sysctl iogpu.wired_limit_mb` and reset on reboot, comes from secondary sources and has not been confirmed for macOS 26 ([stencel.io](https://stencel.io/posts/apple-silicon-limitations-with-usage-on-local-llm%20.html)). The M5 Neural Accelerator advantage of MLX over llama.cpp Metal rests on conflicting secondary claims ([presenc.ai](https://presenc.ai/research/mlx-vs-llama-cpp-throughput-benchmarks-2026)). Apple Foundation Models' context is 4096 tokens per TN3193 but "8k" in a 2026 blog ([TN3193](https://developer.apple.com/documentation/technotes/tn3193-managing-the-on-device-foundation-model-s-context-window); [Friese](https://peterfriese.dev/blog/2026/hybrid-ai-apple-foundation-models-gemini)).

## The corrected architecture puts four layers over one router

The corrected design separates concerns that the handoff merged. The **engine layer** is unmodified upstream software. It consists of one llama-server in router mode, built from a pinned official release (current builds are around b12905, Dec 1, 2026), on a Unix socket with `--api-key-file`, `--cors-origins localhost`, `--metrics`, a generated `--models-preset` INI, `--models-max`, `--models-memory-margin` and `--sleep-idle-seconds`. Optionally it adds oMLX 0.8.4 bound to 127.0.0.1 with `--api-key`, and Ollama or Llama App detected as external backends but never spawned ([README](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md); [oMLX](https://github.com/jundot/omlx)). One unknown matters here: whether router children inherit a Unix-socket host cleanly. The router controls host and port for its children ([README](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md)), so Phase 0 must test this, with a fallback to 127.0.0.1 on an ephemeral port behind an API key.

The **control layer** is `aetherd`, a Rust daemon. It supervises engine processes: SIGTERM then SIGKILL, process groups, a PID-file sweep, drained logs and exponential-backoff restarts. It does capability detection from `--help` and `/props` and subscribes to `/models/sse`. Its **memory arbiter** reads the router's measured `memory` objects, the current `iogpu.wired_limit_mb`, system memory pressure and each engine's `phys_footprint`, and refuses or evicts before the desktop starts swapping. Whether `phys_footprint` captures Metal allocations is a macOS fact still to verify. A **shared model store** treats the HF cache as canonical and imports LM Studio folders read-only, the approach oMLX already validates ([omlx.ai](https://omlx.ai/)).

The **gateway layer** is Aether's public face on `127.0.0.1:<configurable>`. It requires a bearer token, checks Host and Origin, and issues per-client tokens with priority classes so that interactive chat preempts a background agent queue. It passes Chat Completions, Responses, Messages, embeddings and rerank through with headers intact, and writes one **flight-recorder** row per request to SQLite. Each row holds the client, the model, `n_ctx` from `/props`, prompt and completion tokens from `usage`/`timings`, a truncation flag when prompt tokens approach `n_ctx`, cache reuse estimated from `timings`/`/slots`, JSON-schema validity of every tool call, finish reason (a `length` stop inside a tool call raises an error), TTFT and tok/s. Truncation and cache signals must be calibrated against llama-server's actual response fields in Phase 0. Where a fix is generic, such as a Responses tool-type shim, Aether ships it as a narrow adapter and opens an upstream PR.

The **knowledge layer** shares one SQLite file using rusqlite 0.43 with sqlite-vec 0.1.9 and FTS5. Its schema has `workspaces`; `documents(workspace_id, source_path, sha256, mtime, UNIQUE(workspace_id, source_path))`; `chunks(document_id … ON DELETE CASCADE, ord, text, page, heading_path, n_tokens)`; an external-content FTS5 table; `indexes(id, embedding_model, dim, prefix_scheme, status)`; and one `vec0` table per index, with `workspace_id integer partition key` only once workspaces hold hundreds of vectors each ([vec0 docs](https://github.com/asg017/sqlite-vec/blob/main/site/features/vec0.md)). Ingestion uses the FSEvents/inotify watcher via the `notify` crate, PDF text via pdfium-render 0.9.6 with pdf-extract 0.12.1 as fallback, token-aware chunking via `/tokenize`, embeddings via a dedicated embedding preset, and retrieval as bm25 plus KNN fused by RRF, then Qwen3-Reranker-0.6B to the top 5–8. Community reports say many Qwen3-Reranker GGUFs lack `cls.output.weight` and are broken, so use the official conversion ([gist](https://gist.github.com/VooDisss/42bce4eb5c76d3c325633886c5e348ee)). If the reranker fails, the system **fails loudly** rather than silently degrading. On low-RAM Macs, EmbeddingGemma is the memory-light alternative. A vendor benchmark puts it at 542 MB against 5.8 GB for Qwen3-0.6B at 32K context, at some cost in quality ([regolo.ai](https://regolo.ai/embeddinggemma-2-vs-qwen3-embedding-benchmarks/)). The same retrieval is exposed as `POST /v1/aether/search` and as **MCP tools** (`search_notes`, `get_passage`, `list_workspaces`). Most local apps are only MCP clients ([ModelPiper](https://modelpiper.com/blog/local-ai-platforms-compared-mac)), so cloud Claude or Codex can query the private corpus without uploading it.

The **client layer** is a SwiftUI app with Swift 6 strict concurrency, `@MainActor @Observable` view models, token batching and a real SSE parser. It runs on macOS 15+ to match the peer apps. It is a client of the daemon, not a host: it reads the token from Keychain, renders the flight recorder, model manager, compare lab and knowledge views, and registers the daemon with `SMAppService.agent`. Its launchd plist uses `KeepAlive{SuccessfulExit=false}`, `ProcessType=Adaptive`, and log paths under `~/Library/Logs`.

| Component | Choice and version (crates.io, 2026-12-02) | Note |
|---|---|---|
| HTTP | axum 0.8.9, tokio 1.x, tokio-stream 0.1.19, tower-http | `{param}` routes |
| Upstream client | reqwest 0.13.5 (streaming) or hyper over UnixStream | Unix socket needs hyper/hyperlocal-style connector |
| Storage | rusqlite 0.43.0 `bundled`, sqlite-vec 0.1.9, FTS5 | Brute-force KNN |
| Vectors to bytes | zerocopy 0.8.66 `IntoBytes`, or bytemuck | |
| PDF | pdfium-render 0.9.6 (bundle and sign libpdfium); pdf-extract 0.12.1 fallback | Quality unbenchmarked; gate on a test corpus |
| Engine | llama.cpp official macOS arm64 release, pinned bNNNNN | Not Homebrew |
| MLX (optional) | oMLX 0.8.4 external | Single-maintainer risk |
| Embed / rerank | Qwen3-Embedding-0.6B GGUF; Qwen3-Reranker-0.6B (official GGUF) | EmbeddingGemma for 8–16 GB Macs |

## A phased roadmap gated on verification, daemon first

The main de-risking move is ordering. Most of Aether's value lives in the daemon, which also runs headless on Linux home servers, while the SwiftUI app is the least differentiated piece. So the daemon ships, gets measured and gets used through existing clients (Claude Code, Codex, OpenCode, Continue, Open WebUI as an external client) **before** any UI work. MVP scope is Phases 0–2: a secure supervised router, a flight recorder, agent presets and conformance tests, and the knowledge index exposed over HTTP and MCP. Phases 3–5 add the native app, the compare lab, MLX arbitration, LAN serving and notarized distribution. Speculative features remain backlog until users ask for them: scheduled automations, thermal- and battery-aware throttling, speculative-decoding auto-pairing, and repo re-upload tracking. No complaint evidence for these was found in this research.

| Phase | Deliverable | Exit gate |
|---|---|---|
| 0 Spike (1 wk) | Pinned llama.cpp build; script that records `--help`, `/props`, `/models`, `usage`/`timings` fields, Unix-socket behaviour in router mode, default port, memory numbers | A written facts file; every "verify" item in this report resolved |
| 1 Daemon core | Supervisor, router control, gateway (auth/Host/Origin), passthrough of all four APIs, `/v1/models`, flight recorder, CLI `aether` | Integration tests: kill -9 daemon leaves no orphans; DNS-rebinding test (forged Host) rejected; non-stream JSON intact; 24 h soak with no FD/RSS growth |
| 2 Agents and knowledge | Agent presets (ctx, `-cram`, parser, sampling); conformance suite for Claude Code/Codex/OpenCode; knowledge index plus MCP server | Conformance suite green on 3 model families; known-answer RAG eval reaches a fixed recall@5 target; embedding-model swap re-indexes without downtime |
| 3 Native client | SwiftUI menu bar plus window: chat, models, recorder, knowledge | Measured idle footprint published; UI never blocks on the daemon; Swift 6 strict concurrency clean |
| 4 Compare and MLX | Compare lab (same prompts across models/quants: speed, score, token divergence); oMLX backend with unified-memory arbiter; LAN mode with per-device tokens and TLS | Arbiter prevents swap under a scripted two-engine load; LAN mode off by default |
| 5 Distribution | Developer ID signing, hardened runtime, notarization of app plus bundled binaries; SMAppService; Linux systemd unit; acknowledgements for llama.cpp/MLX/model licenses | `spctl --assess` passes on a clean machine; uninstall leaves no agents running |

## Conclusion

The handoff's architecture was plausible for 2025, but its premise has expired: the process-juggling daemon it describes now ships inside llama-server, and a native MIT shell over it ships from the same team. That changes Aether from a product that must beat LM Studio on polish into one that must do what no engine team will prioritize. It needs to make local AI trustworthy for many clients at once, which means stopping silent truncation, surfacing cache misses, enforcing tool-call validity, isolating one app from another, and answering questions over a private corpus with citations. Every one of those problems is documented in public issue trackers, and none is owned by an incumbent. The resulting product is smaller to build, easier to keep alive against a codebase that ships ten builds a day, and more defensible. Upstream contributions should be treated as a strategy rather than charity. Each fix merged into llama.cpp is one less adapter for Aether to maintain, and visible attribution is the trust asset Ollama spent years losing.

## Appendix: corrected master prompt for the coding agent

```text
ROLE: You are building "Aether", an MIT-licensed local AI control plane. Work in small, verified
increments. Never invent APIs, flags or crate versions: check `llama-server --help`, docs.rs and
crates.io and record what you find. If a fact in this prompt conflicts with what you observe,
STOP, write the discrepancy to docs/FACTS.md and adapt.

POSITIONING (do not drift): Aether does NOT reimplement model hot-swapping, LRU eviction or
downloads. llama-server router mode does that. Aether adds: (1) secure multi-client gateway,
(2) per-request flight recorder, (3) agent presets plus conformance tests, (4) unified-memory
arbiter across engines, (5) knowledge index exposed over HTTP and MCP, (6) model compare lab.
Never fork llama.cpp. Generic engine fixes become upstream PR drafts in docs/upstream/.

STACK (pin exactly; re-verify on crates.io at start):
axum 0.8.x (routes use {param}, {*rest}; ":param" panics), tokio 1.x, tokio-stream 0.1.19,
tower-http, reqwest 0.13.x (streaming), hyper + Unix-socket connector, rusqlite 0.43 "bundled",
sqlite-vec 0.1.9 (brute-force KNN; no alpha builds), zerocopy 0.8 IntoBytes OR bytemuck,
pdfium-render 0.9.6 (+ pdf-extract 0.12.1 fallback), notify, serde, tracing, nix (signals).
Engine: official llama.cpp macOS-arm64 / linux release tarball at a pinned build recorded in
engines.lock. Never use Homebrew binaries in the bundle. Optional: oMLX 0.8.4 as an external backend.

PHASE 0 - FACT SPIKE (no product code). Write scripts/probe.sh and docs/FACTS.md capturing:
 a) llama-server --help: default port (README says 9931, verify), -fa syntax, -ctv values,
    -lm/--load-mode, --spec-* flags, --models-* flags, --sleep-idle-seconds, --api-key-file,
    --cors-origins, whether --host accepts *.sock in router mode and whether children work.
 b) Router: GET /models (incl. memory object), /models/sse event shapes, /models/load|unload.
 c) Response bodies: usage and timings fields for chat, responses, messages (stream and non-stream);
    which fields reveal prompt-cache reuse and context limit (/props n_ctx, /slots).
 d) macOS: sysctl iogpu.wired_limit_mb, memory pressure source, phys_footprint of a llama-server
    child with a loaded model vs Activity Monitor.
GATE 0: FACTS.md complete; every item marked VERIFIED or CHANGED with evidence.

PHASE 1 - DAEMON CORE (crate aetherd + cli aether).
 - Supervisor: spawn ONE router-mode llama-server (no model arg) on a Unix socket under
   ~/Library/Application Support/Aether/run/ (fallback 127.0.0.1:0 + --api-key-file).
   Always pass --cors-origins localhost, --metrics, --models-preset <generated.ini>,
   --models-max, --models-memory-margin, --sleep-idle-seconds. Use -fa on whenever KV is quantized.
   process_group(0); kill_on_drop(true); stop = SIGTERM -> wait 10s -> SIGKILL -> wait().
   PID file + stale-process sweep at start-up. Drain stdout/stderr line by line into a ring
   buffer + rotating log; never leave a pipe unread. Restart with exponential backoff.
   State machine Starting/Ready/Degraded/Failed via tokio::sync::watch; NEVER hold a lock across .await.
 - Gateway on 127.0.0.1:<config port, default chosen to avoid 8080/9931/1234/11434/1337/8000/5001>.
   Write port + socket path to state.json (0600). Bearer token: 256-bit random, macOS Keychain
   (Linux: 0600 file). Per-client tokens with priority class {interactive, agent, batch}.
   Reject requests whose Host is not 127.0.0.1:<port>/localhost:<port>/[::1]:<port> (DNS rebinding).
   CORS: deny by default, explicit allow-list only.
 - Passthrough: /v1/chat/completions, /v1/completions, /v1/responses, /v1/messages(+count_tokens),
   /v1/embeddings, /v1/rerank, /v1/models. Copy upstream status + headers; stream body with
   Body::from_stream. NEVER force text/event-stream.
 - Flight recorder (SQLite): per request store client, model, n_ctx, prompt/completion tokens,
   truncated flag, cache-reuse estimate, finish_reason, tool_calls_valid (JSON parse + schema),
   tool_call_cut_by_length, ttft_ms, tok_s. Expose GET /v1/aether/requests and add response
   header x-aether-warnings when truncated / cache miss / invalid tool call.
GATE 1 (all automated): kill -9 aetherd -> no llama-server left after restart sweep;
 forged Host header -> 403; missing token -> 401; stream:false returns application/json intact;
 /v1/models lists router models; 24h soak with constant FD count and bounded RSS;
 cargo clippy -D warnings; cargo test green.

PHASE 2 - AGENTS + KNOWLEDGE.
 - presets/*.toml per agent (claude-code, codex, opencode, continue, aider): ctx size,
   --cache-ram, reasoning format, sampling. Generate router INI sections from them.
 - tests/conformance: scripted tool-call, multi-turn, long-prefix-reuse cases per agent wire
   format (Messages, Responses incl. non-"function" tool types, Chat). Where llama-server rejects
   a case, add a minimal adapter and write an upstream PR draft.
 - Knowledge schema: workspaces; documents(id, workspace_id, source_path, sha256, mtime,
   UNIQUE(workspace_id, source_path)); chunks(id, document_id REFERENCES documents ON DELETE
   CASCADE, ord, text, page, heading_path, n_tokens); chunks_fts FTS5 (external content);
   indexes(id, embedding_model, dim, prefix_scheme, status); one vec0 table per index
   (rowid = chunk id). Delete vec0 rows explicitly in the same transaction.
   Register sqlite-vec auto-extension ONCE before any Connection::open (typed fn pointer).
 - Ingest: notify watcher, sha256 change detection, pdfium-render text with page numbers,
   token-based structural chunking via /tokenize (10-15% overlap).
 - Embeddings: default Qwen3-Embedding-0.6B (1024-d, --pooling last, instruction on queries);
   if nomic-embed-text-v1.5 is chosen, ALWAYS prefix "search_query: " / "search_document: ".
   Never mix models in one index; model change = new index, background re-embed, atomic swap.
 - Retrieval: bm25 top-50 + KNN top-50 -> RRF -> Qwen3-Reranker-0.6B (official GGUF) -> top 5-8,
   return page-level citations. If reranker unavailable, return an explicit degraded flag.
 - MCP server (stdio + streamable HTTP) exposing search_notes, get_passage, list_workspaces.
GATE 2: conformance suite green for 3 model families; tests/rag_eval known-answer set meets the
 recall@5 threshold in FACTS.md; embedding swap passes without downtime.

PHASE 3 - SWIFTUI CLIENT (macOS 15+, Swift 6 strict concurrency).
 - @MainActor @Observable view models; networking in nonisolated async funcs; Sendable types;
   batch token appends (~30-60 ms). Spec-compliant SSE parser (blank-line events, event:/id:,
   multi-line data, \r\n, [DONE], error events); cancel via Task.
 - Read port/socket/token from state.json + Keychain. Never hard-code a URL.
 - Views: chat, models (router status + memory), flight recorder, knowledge, settings.
 - Register daemon with SMAppService.agent (plist in Contents/Library/LaunchAgents,
   KeepAlive{SuccessfulExit=false}, ProcessType Adaptive, logs in ~/Library/Logs).
GATE 3: measure idle + active footprint with `footprint` and publish numbers (no "~30 MB" claims
 without measurement); UI stays responsive while the daemon restarts.

PHASE 4 - COMPARE LAB, MLX, LAN.
 - Compare lab: same prompt set across models/quants; record speed, task score, token-level
   divergence; export CSV.
 - oMLX as an optional backend (127.0.0.1 + --api-key); memory arbiter uses router memory
   measurements + iogpu.wired_limit_mb + memory pressure + phys_footprint; evict before swap.
 - LAN mode OFF by default; per-device tokens, TLS, rate/concurrency quotas per client.
GATE 4: scripted two-engine load never triggers swap; LAN pen-test checklist passes.

PHASE 5 - DISTRIBUTION.
 - Developer ID sign app + aetherd + llama-server + libpdfium with hardened runtime; notarize;
   staple. Linux: systemd user unit. ACKNOWLEDGEMENTS with llama.cpp/MLX MIT notices and
   per-model license display. Do NOT bundle Open WebUI (branding-restricted license since v0.6.6).
GATE 5: spctl --assess passes on a clean Mac; uninstall leaves no running agent.

RULES: one PR per sub-step; every PR updates FACTS.md if it relied on a new fact; no unsafe
except the documented sqlite-vec registration; no telemetry; all network listeners loopback
unless LAN mode is explicitly enabled.
```
