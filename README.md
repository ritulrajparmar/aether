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

> Status: early. Phase 1 of the daemon core is in progress; see [HANDOFF.md](HANDOFF.md).
> Nothing has been verified against a real llama-server yet. See [docs/FACTS.md](docs/FACTS.md).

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

## Credits

Built on [llama.cpp](https://github.com/ggml-org/llama.cpp) (MIT). Inference is done entirely
by upstream engines.
