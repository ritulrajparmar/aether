# Upstream PR drafts

Generic engine fixes go to llama.cpp, not into an Aether fork. Each draft: problem, evidence
(links / captured payloads), proposed change, and the temporary adapter Aether carries until merge.

Candidates from research: router model pinning + per-model idle TTL; host-memory + mmproj
accounting in `--models-memory-margin`; Responses API tolerance for non-`function` tool types
(Codex); truncation / cache-reuse flags in response bodies.

Drafts:
- `router-child-auth.md`: router children serve without the API key (F-22).
- `responses-custom-tools.md`: `/v1/responses` drops `custom`/`web_search`/`namespace` tools,
  rejects `custom_tool_call` items and contentless `reasoning` items, and reports a
  `max_output_tokens` cut as `completed` (F-17, F-41, F-42).
