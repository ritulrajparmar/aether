# Upstream PR drafts

Generic engine fixes go to llama.cpp, not into an Aether fork. Each draft: problem, evidence
(links / captured payloads), proposed change, and the temporary adapter Aether carries until merge.

Candidates from research: router model pinning + per-model idle TTL; host-memory + mmproj
accounting in `--models-memory-margin`; Responses API tolerance for non-`function` tool types
(Codex); truncation / cache-reuse flags in response bodies.
