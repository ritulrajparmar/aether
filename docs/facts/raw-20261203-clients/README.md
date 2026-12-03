# What coding agents send (2026-12-03)

## Claude Code 2.1.211 (captured)

Captured by pointing `ANTHROPIC_BASE_URL` at a local stub that answers Messages SSE
(`claude -p "Reply with the word hi."`, `ANTHROPIC_AUTH_TOKEN` set to a dummy value,
non-essential traffic disabled). Only the structure is kept here: prompt text, tool
descriptions, metadata ids and the session id are omitted.

- One request: `POST /v1/messages?beta=true` (query string on the path).
- Headers: `anthropic-version: 2023-06-01`, `anthropic-beta:` a list (claude-code-20250219,
  interleaved-thinking-2025-05-14, context-management-2025-06-27, effort-2025-11-24,
  extended-cache-ttl-2025-04-11, mid-conversation-system-2026-04-07, …), `x-app: cli`,
  `X-Claude-Code-Session-Id`, `X-Stainless-*`, `User-Agent: claude-cli/2.1.211 (...)`.
- Body keys: `model`, `max_tokens: 64000`, `stream: true`,
  `thinking: {"type":"adaptive","display":"omitted"}`, `output_config: {"effort":"high"}`,
  `context_management: {"edits":[{"type":"clear_thinking_20251015","keep":"all"}]}`,
  `metadata: {"user_id": "<JSON string with device, account and session ids>"}`,
  `system`, `tools`, `messages`.
- `system`: an array of 3 text blocks; the last two carry
  `cache_control: {"type":"ephemeral","ttl":"1h"}`.
- `tools`: 23 entries, each only `name`, `description`, `input_schema` (no `type`).
- `messages`: `user` with 2 text blocks (the second with `cache_control`), then a message with
  **`role: "system"`** and string content (mid-conversation system, beta).
- `/v1/messages/count_tokens` was not called in this run.

## Codex (source: openai/codex `main` at c32c14c, 2026-12-03)

`codex-rs/codex-api/src/common.rs` `ResponsesApiRequest`, `codex-rs/tools/src/tool_spec.rs`
`ToolSpec`, `codex-rs/tools/src/responses_api.rs`, `codex-rs/protocol/src/models.rs`
`ResponseItem`.

- Body: `model`, `stream`, `input` (items), `tools`, `tool_choice` (string), 
  `parallel_tool_calls`, `reasoning` (`effort`, `summary`; may be null), `store`, `include`
  (list), optional `stream_options`, `prompt_cache_key`, `text` (`verbosity`, `format`),
  `client_metadata`, `service_tier`.
- Tool types (`ToolSpec`, tagged by `type`): `function` (`name`, `description`, `strict`,
  `parameters`), `custom` (freeform: `name`, `description`,
  `format: {"type":"grammar","syntax":"lark","definition": …}`; `apply_patch` is one),
  `web_search` (optional options), `namespace` (`name`, `description`, `tools`), `tool_search`.
  The older `local_shell` tool type is no longer in `ToolSpec`.
- Input item types (`ResponseItem`, snake_case `type`): `message`, `reasoning`,
  `function_call` / `function_call_output`, `custom_tool_call` (`call_id`, `name`, `input`
  string) / `custom_tool_call_output`, `web_search_call`, `tool_search_call` / `_output`,
  `local_shell_call`, `compaction`, and others.
