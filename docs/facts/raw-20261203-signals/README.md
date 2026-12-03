# Recorder signal payloads (b12774, macOS arm64, 2026-12-03)

Router with preset `[m] model = <Qwen3-0.6B-Q8_0.gguf>, ctx-size = 2048` (4 slots, unified KV).
Requests are synthetic (a ~1350-token repeated system prompt); temperature 0.

| File | What |
|------|------|
| `req-a.json` | prompt A (system + user) |
| `resp-a-first.json` | A, first time: `cached_tokens` 0 of 1352 |
| `resp-a-repeat.json` | A again: 1351 cached |
| `req-a-cont.json` / `resp-a-cont.json` | A + assistant reply + new user turn: 1352 of 1376 cached |
| `resp-a-after-reload.json` | A after `/models/unload` + reload: 0 cached (a real prompt-cache miss) |
| `resp-a-stream-no-usage.txt` | A with `stream: true` and no `stream_options`: no `usage`, only `timings` in the last chunk |

Used by `tests/signals.rs` (F-38, F-39 in `docs/FACTS.md`).
