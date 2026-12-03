//! Response inspection for the flight recorder. Understands OpenAI Chat Completions,
//! OpenAI Responses and Anthropic Messages, streaming (SSE) and non-streaming.
//!
//! Goal: turn failures that look like success (200 OK) into explicit warnings:
//! * `tool_call_cut_by_length`  — generation hit the token limit while emitting a tool call
//! * `invalid_tool_call_json`   — tool-call arguments are not valid JSON
//! * `incomplete_stream`        — stream ended without a finish signal (client abort / crash)
//! * `context_overflow`         — the engine refused the prompt as larger than n_ctx (F-12)
//! * `near_context_limit`       — prompt + completion used ≥ 95% of the per-slot n_ctx (F-38)
//! * `truncated_as_completed`   — a Responses request used all of `max_output_tokens` but the
//!   engine said `completed` (F-42); recorded as `finish_reason: max_output_tokens`
//!
//! `prompt_cache_miss` needs history across requests and lives in `signals.rs`.

use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Default, Clone, Serialize)]
pub struct Observed {
    pub prompt_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    /// Prompt tokens served from cache, from `usage.prompt_tokens_details.cached_tokens`,
    /// `usage.cache_read_input_tokens` or llama.cpp `timings.cache_n` (VERIFY F-13).
    pub cached_tokens: Option<i64>,
    pub finish_reason: Option<String>,
    pub decode_tps: Option<f64>,
    pub tool_calls: u32,
    /// key -> accumulated JSON argument text
    tool_args: BTreeMap<String, String>,
    /// non-stream tool calls whose arguments were already validated
    invalid_tool_calls: u32,
    /// saw a terminal event / finish reason
    pub finished: bool,
    /// `(n_prompt_tokens, n_ctx)` from a 400 `exceed_context_size_error` (F-12).
    pub context_overflow: Option<(i64, i64)>,
    /// The engine said `completed` although the output reached `max_output_tokens` (F-42).
    pub truncated_as_completed: bool,
}

/// Share of n_ctx at which `near_context_limit` is raised.
pub const NEAR_CONTEXT_RATIO: f64 = 0.95;

impl Observed {
    pub fn observe(&mut self, v: &Value) {
        // OpenAI Responses streaming envelope
        if let Some(t) = v.get("type").and_then(Value::as_str) {
            match t {
                "response.completed" | "response.incomplete" | "response.failed" => {
                    if let Some(r) = v.get("response") {
                        self.observe(r);
                    }
                    self.finished = true;
                    return;
                }
                "response.function_call_arguments.delta" => {
                    let key = format!("r:{}", v.get("item_id").and_then(Value::as_str).unwrap_or("?"));
                    self.add_tool_delta(key, v.get("delta").and_then(Value::as_str).unwrap_or(""));
                    return;
                }
                // Anthropic Messages streaming
                "message_start" => {
                    if let Some(m) = v.get("message") {
                        self.observe(m);
                    }
                    return;
                }
                "content_block_start" => {
                    let cb = v.get("content_block");
                    if cb.and_then(|c| c.get("type")).and_then(Value::as_str) == Some("tool_use") {
                        let key = format!("a:{}", v.get("index").and_then(Value::as_i64).unwrap_or(-1));
                        self.add_tool_delta(key, "");
                    }
                    return;
                }
                "content_block_delta" => {
                    let d = v.get("delta");
                    if d.and_then(|d| d.get("type")).and_then(Value::as_str) == Some("input_json_delta") {
                        let key = format!("a:{}", v.get("index").and_then(Value::as_i64).unwrap_or(-1));
                        let part = d
                            .and_then(|d| d.get("partial_json"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        self.add_tool_delta(key, part);
                    }
                    return;
                }
                "message_delta" => {
                    if let Some(r) = v.pointer("/delta/stop_reason").and_then(Value::as_str) {
                        self.finish_reason = Some(r.to_string());
                    }
                    self.observe_usage(v.get("usage"));
                    return;
                }
                "message_stop" => {
                    self.finished = true;
                    return;
                }
                _ => {}
            }
        }

        // llama.cpp context overflow (F-12): same JSON for stream and non-stream requests.
        if let Some(e) = v.get("error")
            && e.get("type").and_then(Value::as_str) == Some("exceed_context_size_error")
            && let (Some(p), Some(n)) = (
                e.get("n_prompt_tokens").and_then(Value::as_i64),
                e.get("n_ctx").and_then(Value::as_i64),
            )
        {
            self.context_overflow = Some((p, n));
            self.prompt_tokens = Some(p);
            return;
        }

        self.observe_usage(v.get("usage"));

        if let Some(t) = v.get("timings") {
            let get = |k: &str| t.get(k).and_then(Value::as_i64);
            if self.cached_tokens.is_none() {
                self.cached_tokens = get("cache_n");
            }
            // Streams without `include_usage` carry only timings (F-39); usage wins when present.
            if self.prompt_tokens.is_none()
                && let (Some(c), Some(p)) = (get("cache_n"), get("prompt_n"))
            {
                self.prompt_tokens = Some(c + p);
            }
            if self.completion_tokens.is_none() {
                self.completion_tokens = get("predicted_n");
            }
            if let Some(tps) = t.get("predicted_per_second").and_then(Value::as_f64) {
                self.decode_tps = Some(tps);
            }
        }

        // OpenAI Chat Completions (stream + non-stream)
        if let Some(choices) = v.get("choices").and_then(Value::as_array) {
            for (ci, c) in choices.iter().enumerate() {
                if let Some(fr) = c.get("finish_reason").and_then(Value::as_str) {
                    self.finish_reason = Some(fr.to_string());
                    self.finished = true;
                }
                if let Some(tcs) = c.pointer("/message/tool_calls").and_then(Value::as_array) {
                    for tc in tcs {
                        self.tool_calls += 1;
                        let args = tc.pointer("/function/arguments").and_then(Value::as_str).unwrap_or("");
                        if !args_valid(args) {
                            self.invalid_tool_calls += 1;
                        }
                    }
                }
                if let Some(tcs) = c.pointer("/delta/tool_calls").and_then(Value::as_array) {
                    for tc in tcs {
                        let idx = tc.get("index").and_then(Value::as_i64).unwrap_or(0);
                        let part = tc.pointer("/function/arguments").and_then(Value::as_str).unwrap_or("");
                        self.add_tool_delta(format!("c:{ci}:{idx}"), part);
                    }
                }
            }
        }

        // Anthropic non-stream
        if v.get("type").and_then(Value::as_str) == Some("message") {
            if let Some(r) = v.get("stop_reason").and_then(Value::as_str) {
                self.finish_reason = Some(r.to_string());
                self.finished = true;
            }
            if let Some(content) = v.get("content").and_then(Value::as_array) {
                self.tool_calls += content
                    .iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
                    .count() as u32;
            }
        }

        // OpenAI Responses non-stream (or the `response` object inside completion events)
        if v.get("object").and_then(Value::as_str) == Some("response") {
            match v.get("status").and_then(Value::as_str) {
                Some("completed") => {
                    self.finish_reason.get_or_insert_with(|| "stop".into());
                    self.finished = true;
                }
                Some("incomplete") => {
                    let reason = v
                        .pointer("/incomplete_details/reason")
                        .and_then(Value::as_str)
                        .unwrap_or("incomplete");
                    self.finish_reason = Some(reason.to_string());
                    self.finished = true;
                }
                _ => {}
            }
            if let Some(out) = v.get("output").and_then(Value::as_array) {
                let streamed = self.tool_args.keys().any(|k| k.starts_with("r:"));
                for item in out
                    .iter()
                    .filter(|i| i.get("type").and_then(Value::as_str) == Some("function_call"))
                {
                    if streamed {
                        continue; // already counted from deltas
                    }
                    self.tool_calls += 1;
                    if !args_valid(item.get("arguments").and_then(Value::as_str).unwrap_or("")) {
                        self.invalid_tool_calls += 1;
                    }
                }
            }
        }
    }

    fn observe_usage(&mut self, u: Option<&Value>) {
        let Some(u) = u.filter(|u| u.is_object()) else { return };
        let get = |k: &str| u.get(k).and_then(Value::as_i64);
        if let Some(p) = get("prompt_tokens") {
            self.prompt_tokens = Some(p);
        } else if let Some(i) = get("input_tokens") {
            // Anthropic counts cache reads/writes outside input_tokens (F-39); OpenAI Responses
            // includes them (its cached count is in input_tokens_details).
            let extra = get("cache_read_input_tokens").unwrap_or(0) + get("cache_creation_input_tokens").unwrap_or(0);
            self.prompt_tokens = Some(i + extra);
        }
        if let Some(c) = get("completion_tokens").or_else(|| get("output_tokens")) {
            self.completion_tokens = Some(c);
        }
        if let Some(c) = u
            .pointer("/prompt_tokens_details/cached_tokens")
            .or_else(|| u.pointer("/input_tokens_details/cached_tokens"))
            .or_else(|| u.get("cache_read_input_tokens"))
            .and_then(Value::as_i64)
        {
            self.cached_tokens = Some(c);
        }
    }

    fn add_tool_delta(&mut self, key: String, part: &str) {
        let e = self.tool_args.entry(key).or_insert_with(|| {
            self.tool_calls += 1;
            String::new()
        });
        e.push_str(part);
    }

    /// F-42: llama-server's Responses API reports a cut at `max_output_tokens` as `completed`.
    /// With the request's limit known, an output that used all of it is a cut, not a stop.
    pub fn apply_output_limit(&mut self, max_output_tokens: Option<i64>) {
        if let (Some(limit), Some(n)) = (max_output_tokens, self.completion_tokens)
            && n >= limit
            && self.finish_reason.as_deref() == Some("stop")
        {
            self.finish_reason = Some("max_output_tokens".into());
            self.truncated_as_completed = true;
        }
    }

    pub fn hit_length_limit(&self) -> bool {
        matches!(
            self.finish_reason.as_deref(),
            Some("length" | "max_tokens" | "max_output_tokens")
        )
    }

    pub fn tool_calls_valid(&self) -> Option<bool> {
        if self.tool_calls == 0 {
            return None;
        }
        let streamed_ok = self.tool_args.values().all(|a| args_valid(a));
        Some(streamed_ok && self.invalid_tool_calls == 0)
    }

    pub fn warnings(&self, is_stream: bool, completed: bool) -> Vec<&'static str> {
        let mut w = Vec::new();
        if self.tool_calls > 0 && self.hit_length_limit() {
            w.push("tool_call_cut_by_length");
        }
        if self.tool_calls_valid() == Some(false) {
            w.push("invalid_tool_call_json");
        }
        if self.truncated_as_completed {
            w.push("truncated_as_completed");
        }
        if is_stream && (!completed || !self.finished) {
            w.push("incomplete_stream");
        }
        w
    }
}

impl Observed {
    /// Context signals. `n_ctx` is the model's per-slot context if the gateway knows it; an
    /// overflow error carries its own.
    pub fn context_warnings(&self, n_ctx: Option<i64>) -> Vec<&'static str> {
        if self.context_overflow.is_some() {
            return vec!["context_overflow"];
        }
        let used = self.prompt_tokens.unwrap_or(0) + self.completion_tokens.unwrap_or(0);
        match n_ctx {
            Some(n) if n > 0 && self.prompt_tokens.is_some() && used as f64 >= NEAR_CONTEXT_RATIO * n as f64 => {
                vec!["near_context_limit"]
            }
            _ => vec![],
        }
    }

    /// The n_ctx to record: the overflow error's, else the gateway's.
    pub fn n_ctx(&self, known: Option<i64>) -> Option<i64> {
        self.context_overflow.map(|(_, n)| n).or(known)
    }
}

/// Empty arguments are treated as `{}` (common for zero-arg tools).
fn args_valid(s: &str) -> bool {
    let s = s.trim();
    s.is_empty() || serde_json::from_str::<Value>(s).is_ok()
}

/// Incremental SSE parser that feeds `data:` payloads into `Observed`.
/// Handles `\r\n`, partial chunks, and `[DONE]`. Lines longer than `MAX_LINE` are skipped.
#[derive(Default)]
pub struct SseInspector {
    line: Vec<u8>,
    overflow: bool,
    pub obs: Observed,
}

const MAX_LINE: usize = 16 * 1024 * 1024;

impl SseInspector {
    pub fn feed(&mut self, chunk: &[u8]) {
        for &b in chunk {
            if b == b'\n' {
                if !self.overflow {
                    self.process_line();
                }
                self.line.clear();
                self.overflow = false;
            } else if self.line.len() < MAX_LINE {
                self.line.push(b);
            } else {
                self.overflow = true;
            }
        }
    }

    fn process_line(&mut self) {
        let mut l: &[u8] = &self.line;
        if l.last() == Some(&b'\r') {
            l = &l[..l.len() - 1];
        }
        let Some(rest) = l.strip_prefix(b"data:") else { return };
        let payload = rest.strip_prefix(b" ").unwrap_or(rest);
        if payload == b"[DONE]" {
            self.obs.finished = true;
            return;
        }
        if let Ok(v) = serde_json::from_slice::<Value>(payload) {
            self.obs.observe(&v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chat_stream_tool_call_cut_by_length() {
        let mut s = SseInspector::default();
        let ev = |v: Value| format!("data: {v}\n\n");
        let body = [
            ev(json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"name":"write","arguments":"{\"path\":\"a."}}]}}]})),
            ev(json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"txt\",\"content\":\"hel"}}]}}]})),
            ev(json!({"choices":[{"index":0,"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":100,"completion_tokens":20}})),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();
        // feed in awkward chunk sizes
        for c in body.as_bytes().chunks(7) {
            s.feed(c);
        }
        let w = s.obs.warnings(true, true);
        assert!(w.contains(&"tool_call_cut_by_length"));
        assert!(w.contains(&"invalid_tool_call_json"));
        assert!(!w.contains(&"incomplete_stream"));
        assert_eq!(s.obs.prompt_tokens, Some(100));
        assert_eq!(s.obs.tool_calls, 1);
    }

    #[test]
    fn chat_nonstream_valid() {
        let mut o = Observed::default();
        o.observe(&json!({"choices":[{"message":{"tool_calls":[{"function":{"name":"x","arguments":"{\"a\":1}"}}]},"finish_reason":"tool_calls"}],
            "usage":{"prompt_tokens":5,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":4}},
            "timings":{"cache_n":4,"predicted_per_second":42.0}}));
        assert_eq!(o.tool_calls_valid(), Some(true));
        assert!(o.warnings(false, true).is_empty());
        assert_eq!(o.cached_tokens, Some(4));
        assert_eq!(o.decode_tps, Some(42.0));
    }

    #[test]
    fn anthropic_stream() {
        let mut s = SseInspector::default();
        let body = concat!(
            "event: message_start\r\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":50,\"output_tokens\":1}}}\r\n\r\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"name\":\"bash\",\"input\":{}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"cmd\\\": \\\"ls\\\"}\"}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":12}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        );
        s.feed(body.as_bytes());
        assert_eq!(s.obs.prompt_tokens, Some(50));
        assert_eq!(s.obs.completion_tokens, Some(12));
        assert_eq!(s.obs.tool_calls_valid(), Some(true));
        assert!(s.obs.warnings(true, true).is_empty());
    }

    #[test]
    fn responses_incomplete() {
        let mut o = Observed::default();
        o.observe(
            &json!({"object":"response","status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},
            "output":[{"type":"function_call","arguments":"{\"x\":"}],"usage":{"input_tokens":9,"output_tokens":9}}),
        );
        let w = o.warnings(false, true);
        assert!(w.contains(&"tool_call_cut_by_length"));
        assert!(w.contains(&"invalid_tool_call_json"));
    }

    #[test]
    fn truncated_stream_flagged() {
        let mut s = SseInspector::default();
        s.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n");
        assert!(s.obs.warnings(true, false).contains(&"incomplete_stream"));
    }

    /// Real llama-server b12774 payload (docs/facts/raw-20261202T155243/tool-call-length-nothink.txt):
    /// a tool call cut by max_tokens is returned as finish_reason "length" with partial arguments
    /// (F-14).
    #[test]
    fn real_b12774_nonstream_tool_call_cut_by_length() {
        let v: Value = serde_json::from_str(
            r#"{"choices":[{"finish_reason":"length","index":0,"message":{"role":"assistant","content":"","tool_calls":[{"type":"function","function":{"name":"write_file","arguments":"{\"path\": \"poem.txt\", \"content\": \"Once upon a time, there"},"id":"iG1cF3xmO22KsEdFBazUkBLYOHFi8syS"}]}}],"created":1796226785,"model":"probe","system_fingerprint":"b12774-171527522","object":"chat.completion","usage":{"completion_tokens":30,"prompt_tokens":163,"total_tokens":193,"prompt_tokens_details":{"cached_tokens":160}},"id":"chatcmpl-qms1wccGagAZ51L2CuZiTmeUzr5CdsxU","timings":{"cache_n":160,"prompt_n":3,"prompt_ms":9.619,"prompt_per_token_ms":3.2063333333333333,"prompt_per_second":311.88273209273314,"predicted_n":30,"predicted_ms":242.983,"predicted_per_token_ms":8.378724137931034,"predicted_per_second":119.34991336842495}}"#,
        )
        .unwrap();
        let mut o = Observed::default();
        o.observe(&v);
        assert_eq!(o.tool_calls, 1);
        assert_eq!(o.cached_tokens, Some(160), "F-13: cached tokens from the real payload");
        let w = o.warnings(false, true);
        assert!(w.contains(&"tool_call_cut_by_length"), "{w:?}");
        assert!(w.contains(&"invalid_tool_call_json"), "{w:?}");
    }
}
