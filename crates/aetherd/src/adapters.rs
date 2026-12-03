//! Minimal wire adapters for engine gaps found by the conformance suite (HANDOFF §6 Phase 2).
//! Each one rewrites only what the engine gets wrong and leaves every other byte alone.
//!
//! `/v1/responses` for Codex, on llama-server b12774:
//! * F-17: `custom` (freeform) tools are dropped, so Codex's `apply_patch` is invisible, and
//!   `custom_tool_call` / `custom_tool_call_output` input items get 400. A custom tool is sent
//!   as a `function` with one string parameter `input`; the items become `function_call`
//!   (`{"input": …}` arguments) / `function_call_output`; and in the answer a `function_call` to
//!   such a tool becomes a `custom_tool_call` with the raw `input` again.
//! * F-41: a `reasoning` input item without a non-empty `content` array gets 400 (Codex sends
//!   `content: null`). Such items carry nothing a local model can use, so they are dropped.
//!
//! Upstream drafts: `docs/upstream/responses-custom-tools.md`.

use bytes::Bytes;
use serde_json::{Value, json};
use std::collections::HashSet;

/// What `adapt_responses_request` did.
pub struct Adapted {
    /// The request body was changed and must be re-serialized.
    pub changed: bool,
    /// Set when the answer must be rewritten too (custom tools were turned into functions).
    pub responses: Option<ResponsesAdapter>,
}

/// Rewrites answers: `function_call`s to the named tools become `custom_tool_call`s.
#[derive(Debug, Clone)]
pub struct ResponsesAdapter {
    custom: HashSet<String>,
}

/// Adapt a `/v1/responses` request body in place (F-17, F-41).
pub fn adapt_responses_request(body: &mut Value) -> Adapted {
    let mut changed = false;
    let mut custom = HashSet::new();
    let Some(obj) = body.as_object_mut() else {
        return Adapted {
            changed,
            responses: None,
        };
    };
    if let Some(tools) = obj.get_mut("tools").and_then(Value::as_array_mut) {
        for t in tools.iter_mut() {
            if t["type"] == "custom"
                && let Some(name) = t["name"].as_str().map(String::from)
            {
                *t = custom_as_function(t, &name);
                custom.insert(name);
                changed = true;
            }
        }
    }
    if let Some(items) = obj.get_mut("input").and_then(Value::as_array_mut) {
        let before = items.len();
        items.retain(|i| !(i["type"] == "reasoning" && !has_content(i)));
        changed |= items.len() != before;
        for i in items.iter_mut() {
            match i["type"].as_str() {
                Some("custom_tool_call") => {
                    let mut f = json!({
                        "type": "function_call",
                        "call_id": i["call_id"],
                        "name": i["name"],
                        "arguments": json!({"input": i["input"].as_str().unwrap_or("")}).to_string(),
                    });
                    for k in ["id", "status"] {
                        if let Some(v) = i.get(k).filter(|v| !v.is_null()) {
                            f[k] = v.clone();
                        }
                    }
                    if let Some(n) = i["name"].as_str() {
                        custom.insert(n.to_string());
                    }
                    *i = f;
                    changed = true;
                }
                Some("custom_tool_call_output") => {
                    *i = json!({"type": "function_call_output", "call_id": i["call_id"], "output": i["output"]});
                    changed = true;
                }
                _ => {}
            }
        }
    }
    Adapted {
        changed,
        responses: (!custom.is_empty()).then_some(ResponsesAdapter { custom }),
    }
}

fn has_content(item: &Value) -> bool {
    item["content"].as_array().is_some_and(|c| !c.is_empty())
}

fn custom_as_function(t: &Value, name: &str) -> Value {
    let mut desc = t["description"].as_str().unwrap_or("").to_string();
    desc.push_str("\n\nPut the complete tool input in the `input` string.");
    if let Some(def) = t["format"]["definition"].as_str() {
        let syntax = t["format"]["syntax"].as_str().unwrap_or("");
        desc.push_str(&format!(" It must follow this {syntax} grammar:\n{def}"));
    }
    json!({
        "type": "function",
        "name": name,
        "description": desc,
        "strict": false,
        "parameters": {
            "type": "object",
            "properties": {"input": {"type": "string", "description": "The raw tool input."}},
            "required": ["input"],
            "additionalProperties": false,
        },
    })
}

impl ResponsesAdapter {
    /// A `function_call` item to one of our tools, as the `custom_tool_call` Codex expects.
    fn convert_item(&self, item: &mut Value) -> bool {
        if item["type"] != "function_call" || !item["name"].as_str().is_some_and(|n| self.custom.contains(n)) {
            return false;
        }
        let args = item["arguments"].as_str().unwrap_or("");
        let input = serde_json::from_str::<Value>(args)
            .ok()
            .and_then(|v| v["input"].as_str().map(String::from))
            .unwrap_or_else(|| args.to_string());
        let mut c =
            json!({"type": "custom_tool_call", "call_id": item["call_id"], "name": item["name"], "input": input});
        for k in ["id", "status"] {
            if let Some(v) = item.get(k).filter(|v| !v.is_null()) {
                c[k] = v.clone();
            }
        }
        *item = c;
        true
    }

    /// Rewrite a non-stream answer (a `response` object). Returns whether anything changed.
    pub fn rewrite_response(&self, resp: &mut Value) -> bool {
        let mut changed = false;
        if let Some(out) = resp.get_mut("output").and_then(Value::as_array_mut) {
            for item in out {
                changed |= self.convert_item(item);
            }
        }
        changed
    }

    pub fn sse(&self) -> SseRewriter {
        SseRewriter {
            adapter: self.clone(),
            ids: HashSet::new(),
            buf: Vec::new(),
        }
    }
}

/// Rewrites a Responses SSE stream event by event. Bytes are buffered only up to the end of
/// the current event.
pub struct SseRewriter {
    adapter: ResponsesAdapter,
    /// Output item ids that were converted, whose argument deltas are dropped.
    ids: HashSet<String>,
    buf: Vec<u8>,
}

impl SseRewriter {
    /// Feed upstream bytes; returns the rewritten complete events so far.
    pub fn push(&mut self, chunk: &[u8]) -> Bytes {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(end) = find_event_end(&self.buf) {
            let block: Vec<u8> = self.buf.drain(..end.1).collect();
            self.rewrite_block(&block[..end.0], &block[end.0..], &mut out);
        }
        Bytes::from(out)
    }

    /// The rest of the stream (an unterminated last event), rewritten if it parses.
    pub fn finish(&mut self) -> Bytes {
        let block = std::mem::take(&mut self.buf);
        let mut out = Vec::new();
        if !block.is_empty() {
            self.rewrite_block(&block, b"", &mut out);
        }
        Bytes::from(out)
    }

    fn rewrite_block(&mut self, block: &[u8], sep: &[u8], out: &mut Vec<u8>) {
        let Ok(text) = std::str::from_utf8(block) else {
            out.extend_from_slice(block);
            out.extend_from_slice(sep);
            return;
        };
        let data_line = text.lines().position(|l| l.starts_with("data: "));
        let parsed = data_line
            .and_then(|i| text.lines().nth(i))
            .and_then(|l| serde_json::from_str::<Value>(l["data: ".len()..].trim_end()).ok());
        let (Some(i), Some(mut v)) = (data_line, parsed) else {
            out.extend_from_slice(block);
            out.extend_from_slice(sep);
            return;
        };
        match self.rewrite_event(&mut v) {
            Edit::Drop => return,
            Edit::Keep => {
                out.extend_from_slice(block);
                out.extend_from_slice(sep);
                return;
            }
            Edit::Changed => {}
        }
        let lines: Vec<String> = text
            .lines()
            .enumerate()
            .map(|(n, l)| if n == i { format!("data: {v}") } else { l.to_string() })
            .collect();
        out.extend_from_slice(lines.join("\n").as_bytes());
        out.extend_from_slice(sep);
    }

    fn rewrite_event(&mut self, v: &mut Value) -> Edit {
        let changed = match v["type"].as_str() {
            Some("response.output_item.added" | "response.output_item.done") => {
                let id = v["item"]["id"].as_str().map(String::from);
                let c = self.adapter.convert_item(&mut v["item"]);
                if c && let Some(id) = id {
                    self.ids.insert(id);
                }
                c
            }
            Some("response.function_call_arguments.delta" | "response.function_call_arguments.done") => {
                if v["item_id"].as_str().is_some_and(|id| self.ids.contains(id)) {
                    return Edit::Drop;
                }
                false
            }
            Some("response.completed" | "response.incomplete") => self.adapter.rewrite_response(&mut v["response"]),
            _ => false,
        };
        if changed { Edit::Changed } else { Edit::Keep }
    }
}

enum Edit {
    Keep,
    Changed,
    Drop,
}

/// `(end of event, end of separator)` of the first complete event: `\n\n` or `\r\n\r\n`.
fn find_event_end(buf: &[u8]) -> Option<(usize, usize)> {
    let lf = buf.windows(2).position(|w| w == b"\n\n").map(|i| (i, i + 2));
    let crlf = buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| (i, i + 4));
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (a, b) => a.or(b),
    }
}
