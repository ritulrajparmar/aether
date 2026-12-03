# Aether

An open-source (MIT) **local-AI control plane**. `aetherd` supervises an unmodified
[llama.cpp](https://github.com/ggml-org/llama.cpp) `llama-server` in router mode and puts a secure,
observable gateway in front of it for coding agents, scripts and apps:

- **Secure by default:** loopback only, token required, DNS-rebinding (Host) and cross-origin
  (Origin) checks.
- **Flight recorder:** every request is logged with tokens, finish reason, tool-call validity,
  TTFT and tok/s. Failures that look like success are flagged, e.g. a tool call cut off by
  `max_tokens`.
- **Upstream-first:** model loading, eviction, idle sleep and downloads are llama-server's job.
  Aether doesn't fork or reimplement them.

> Status: early. The daemon core (Phase 1) is done and tested against llama.cpp b12774 on macOS;
> see [HANDOFF.md](HANDOFF.md) and the verified engine facts in [docs/FACTS.md](docs/FACTS.md).
> Read the [threat model](#threat-model) before using it on a shared machine.

## Quick start (macOS / Linux)

```bash
cargo build --release
./target/release/aetherd print-args   # shows the exact llama-server command it will run
./target/release/aetherd token        # prints gateway URL and token file location
./target/release/aetherd run          # needs llama-server on PATH (or set engine.binary)
```

Point an OpenAI- or Anthropic-compatible client at `http://127.0.0.1:47615` with the token from
the token file. Recent requests: `GET /v1/aether/requests`.

Configuration lives in `config.toml` under `~/Library/Application Support/Aether` (macOS) or
`~/.local/share/aether` (Linux); run `aetherd print-config` to see the defaults.

## Threat model

Aether assumes **one person per machine**. It protects the models from other people on the
network and from web pages in your browser, not from programs already running on the machine.

What the gateway enforces:
- It listens on `127.0.0.1` only. Every route except `/health` needs a token: the admin token,
  or a per-client token (stored only as a SHA-256 hash), which cannot use admin routes.
- Requests with a foreign `Host` header (DNS rebinding) or `Origin` (another website) are
  refused.
- Client tokens are never passed to the engine; the gateway sends its own engine key instead.
- No telemetry: nothing leaves the machine.

What it does not protect against:
- **Programs running as you.** The token files are readable by your user (mode 0600), so any
  program you run can use them, as with any local credential.
- **Direct access to loaded models ([F-22](docs/FACTS.md)).** llama-server starts one process
  per loaded model on a random `127.0.0.1` port and does not pass its API key on, so that
  process answers anyone who connects to it. Any local program, **including one run by another
  user account**, can find the port and use the model without a token, bypassing priorities and
  the flight recorder. Web pages cannot: aetherd sets `--cors-origins`, which the model
  processes inherit, so a browser request from another site gets 403. Aether cannot fix this
  without reimplementing router mode; an upstream fix is drafted in
  [docs/upstream/router-child-auth.md](docs/upstream/router-child-auth.md). Until it lands,
  don't run Aether on a machine where you don't trust every local account.

## Credits

Built on [llama.cpp](https://github.com/ggml-org/llama.cpp) (MIT). Inference is done entirely
by upstream engines.
