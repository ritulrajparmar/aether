# Wire-format conformance probes (b12774, Qwen3-0.6B Q8_0, ctx 8192, through aetherd)

`probe.py <gateway url> <admin token> <out dir> <group>` sends the requests; each case is saved as
`<case>.req.json` and `<case>.resp.txt`. Request shapes follow `../raw-20261203-clients/README.md`
(Claude Code captured, Codex from source). Results:

| Case | Status | Observation |
|---|---|---|
| msg-cc-full | 200 | Claude Code body accepted as is: `?beta=true`, `max_tokens` 64000 > n_ctx 8192, `thinking.type=adaptive`, `output_config`, `context_management`, `metadata`, `cache_control` ttl 1h, `role: "system"` mid-conversation (it is in the prompt: 276 vs 255 tokens). Output: `thinking` block, then `tool_use` Read `{"file_path": "/etc/hosts"}`, `stop_reason: tool_use` |
| msg-roundtrip | 200 | assistant `thinking` (empty `signature`) + `tool_use`, user `tool_result` → text answer, `end_turn` |
| msg-lengthcut | 200 | `max_tokens` 60 → `stop_reason: max_tokens` (stream and non-stream) |
| msg-count-tokens | 200 | `{"input_tokens":276}` = the prompt of msg-cc-full |
| resp-codex-function | 200 | `function_call` shell with valid JSON arguments |
| resp-codex-plus-custom / -web_search / -namespace | 200 | accepted, but `input_tokens` stays 192: the non-function tools are **dropped** |
| resp-custom-only-ask | 200 | asked to use `apply_patch` (custom), the model calls `shell` instead: it never saw it |
| resp-roundtrip-custom | 400 | `custom_tool_call` input item: `Cannot determine type of 'item'` |
| resp-rt-reasoning-no-content | 400 | `reasoning` item without `content` (or `null`): `item['content'] is not an array` |
| resp-rt-reasoning-empty-content | 400 | `content: []`: `item['content'] is empty` |
| resp-rt-reasoning-content / resp-rt-no-reasoning | 200 | with `content: [{"type":"reasoning_text",…}]`, or without the item, the round trip works |
| resp-lengthcut (-nostream) | 200 | `max_output_tokens` 40 reached: `status: "completed"`, no `incomplete_details`, `output_tokens` 40 |
| chat-tool / chat-roundtrip / chat-lengthcut | 200 | `finish_reason` `tool_calls` / `stop` / `length`, all correct |
