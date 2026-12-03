# Draft: `/v1/responses` gaps that break Codex

**Status:** draft, not filed. **Facts:** F-17, F-41, F-42 in `docs/FACTS.md`. **Build:** b12774
(v1.1.0). **Evidence:** `docs/facts/raw-20261203-conformance/` (requests, responses, `probe.py`).

Codex (openai/codex, `codex-rs/codex-api/src/common.rs`, `codex-rs/tools/src/tool_spec.rs`,
`codex-rs/protocol/src/models.rs`) talks to a provider through the Responses API. Three things
in llama-server's implementation stop it from working well against a local model.

## 1. Freeform (`custom`) tools are dropped; `custom_tool_call` items are rejected

Codex declares its file-editing tool as

```json
{"type": "custom", "name": "apply_patch", "description": "…",
 "format": {"type": "grammar", "syntax": "lark", "definition": "start: begin_patch hunk+ end_patch …"}}
```

llama-server accepts the request but leaves the tool out of the prompt (`input_tokens` is
identical with and without it), so the model never sees `apply_patch`; asked to use it, it
calls another tool. On the next turn Codex replays `custom_tool_call` /
`custom_tool_call_output` input items, which fail with
`400 Cannot determine type of 'item'`. `web_search` and `namespace` tools are dropped the
same way (namespace groups functions, so dropping it hides real tools).

**Proposed change:** render a `custom` tool to the chat template as a function with one
string argument (or constrain its output with the given grammar), emit `custom_tool_call` output items with
the raw `input` and `response.custom_tool_call_input.delta` events, and accept the matching
input items. Flatten `namespace` tools into functions (prefixing names or returning the
`namespace` field on calls). Reject tool types it cannot serve with a 400 instead of dropping
them silently.

## 2. `reasoning` input items need a non-empty `content` array

```text
{"type":"reasoning","summary":[],"encrypted_content":null}            → 400 item['content'] is not an array
{"type":"reasoning","summary":[],"content":null,"encrypted_content":null} → same
{"type":"reasoning","summary":[],"content":[],"encrypted_content":null}   → 400 item['content'] is empty
```

Codex serializes `content: null` for reasoning without text, and OpenAI models return
reasoning as `summary` / `encrypted_content` only. **Proposed change:** treat a missing, null
or empty `content` as no reasoning text (skip the item, or use `summary` text if present).

## 3. A cut at `max_output_tokens` is reported as `completed`

With `max_output_tokens: 40` the answer stops at exactly 40 output tokens, but the final
object has `status: "completed"` and no `incomplete_details`, streamed or not. Clients
(Codex included) treat that as a finished answer. **Proposed change:** report
`status: "incomplete"`, `incomplete_details: {"reason": "max_output_tokens"}` and send
`response.incomplete` instead of `response.completed`, as `/v1/chat/completions` already reports
`finish_reason: "length"` and `/v1/messages` `stop_reason: "max_tokens"`.

## Aether's temporary position

`crates/aetherd/src/adapters.rs` covers 1 (custom tools only) and 2 by rewriting requests
and answers; the recorder flags 3 (`truncated_as_completed`). `web_search` and `namespace`
stay unsupported. The live checks are in `crates/aetherd/tests/conformance.rs`.
