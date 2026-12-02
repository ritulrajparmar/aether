# Agent presets (Phase 2)

One TOML file per client (`claude-code.toml`, `codex.toml`, `opencode.toml`, `continue.toml`,
`aider.toml`). Each holds the router preset values for the engine side (context size,
`--cache-ram`, reasoning format, sampling) and the client-side snippet to paste, e.g.
`ANTHROPIC_BASE_URL=http://127.0.0.1:47615`. Every preset needs a passing case in the
conformance suite before it is published. See HANDOFF.md §6, Phase 2.
