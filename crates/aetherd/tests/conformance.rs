//! Phase 2 conformance suite: the request shapes real coding agents send (Claude Code captured,
//! Codex from source; `docs/facts/raw-20261203-clients/`), replayed through aetherd and a real
//! llama-server, per wire format: tool call, tool-result round trip, long-prefix reuse and
//! length cut. Each check states the behaviour verified on b12774 (F-17, F-41…F-43,
//! `docs/facts/raw-20261203-conformance/`). Checks named `known gap` pin an engine bug that no
//! adapter covers: when one starts failing, the engine changed; update FACTS.md. Checks named
//! `adapter` verify aetherd's rewrites (`adapters.rs`) against the real engine.
//!
//! Runs only with a real engine (otherwise it prints why and passes):
//!   AETHER_E2E_LLAMA_SERVER=.engines/llama-b12774/llama-server \
//!   AETHER_E2E_MODEL=/path/to/Qwen3-0.6B-Q8_0.gguf   (or an hf repo like org/repo:Q8_0)
//!   cargo test --test conformance -- --nocapture
//! Requests add `temperature: 0` so small models answer the same way each run.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn facts(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/facts/raw-20261203-conformance")
        .join(name)
}

/// A captured request body, with `temperature: 0`.
fn req(case: &str) -> Value {
    let p = facts(&format!("{case}.req.json"));
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    v["temperature"] = json!(0);
    v
}

struct Daemon {
    child: Child,
    url: String,
    token: String,
    http: reqwest::Client,
    _home: tempfile::TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let pid = nix::unistd::Pid::from_raw(self.child.id() as i32);
        let _ = nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM);
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn start(engine: &Path, model: &str) -> Daemon {
    let home = tempfile::tempdir().unwrap();
    let port = free_port();
    let source = if model.starts_with('/') {
        format!("path = {model:?}")
    } else {
        format!("hf_repo = {model:?}")
    };
    // cargo runs tests in the crate directory; a relative path may mean the workspace root.
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let engine = std::fs::canonicalize(engine)
        .or_else(|_| std::fs::canonicalize(root.join(engine)))
        .expect("AETHER_E2E_LLAMA_SERVER");
    std::fs::write(
        home.path().join("config.toml"),
        format!(
            "gateway_port = {port}\n[engine]\nbinary = {:?}\n[[models]]\nname = \"m\"\n{source}\nctx_size = 8192\n",
            engine.display().to_string()
        ),
    )
    .unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_aetherd"))
        .arg("run")
        .env("AETHER_HOME", home.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let url = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::new();
    let mut d = Daemon {
        child,
        url,
        token: String::new(),
        http,
        _home: home,
    };
    let deadline = Instant::now() + Duration::from_secs(300); // may download the model
    loop {
        assert!(Instant::now() < deadline, "engine never became ready");
        if d.token.is_empty() {
            d.token = std::fs::read_to_string(d._home.path().join("token")).unwrap_or_default();
        }
        if !d.token.is_empty()
            && let Ok(r) = d
                .http
                .get(format!("{}/v1/aether/status", d.url))
                .bearer_auth(d.token.trim())
                .send()
                .await
            && r.text().await.unwrap_or_default().contains("\"ready\"")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    d.token = d.token.trim().to_string();
    d
}

impl Daemon {
    async fn post(&self, path: &str, body: &Value) -> (u16, String) {
        let r = self
            .http
            .post(format!("{}{path}", self.url))
            .bearer_auth(&self.token)
            .json(body)
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    }

    /// The recorder row of the last request.
    async fn last_row(&self) -> Value {
        tokio::time::sleep(Duration::from_millis(200)).await; // the recorder writes off-thread
        let v: Value = self
            .http
            .get(format!("{}/v1/aether/requests?limit=1", self.url))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        v["data"][0].clone()
    }
}

/// `data:` payloads of an SSE body, parsed; `[DONE]` skipped.
fn events(body: &str) -> Vec<Value> {
    body.lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter(|d| *d != "[DONE]")
        .filter_map(|d| serde_json::from_str(d).ok())
        .collect()
}

/// Messages SSE → (content blocks with accumulated text/json, stop_reason, usage from message_start).
fn messages(body: &str) -> (Vec<(String, String, String)>, String, Value) {
    let mut blocks: Vec<(String, String, String)> = Vec::new();
    let (mut stop, mut usage) = (String::new(), Value::Null);
    for e in events(body) {
        match e["type"].as_str().unwrap_or("") {
            "message_start" => usage = e["message"]["usage"].clone(),
            "content_block_start" => {
                let b = &e["content_block"];
                blocks.push((
                    b["type"].as_str().unwrap_or("").into(),
                    b["name"].as_str().unwrap_or("").into(),
                    String::new(),
                ));
            }
            "content_block_delta" => {
                let d = &e["delta"];
                let part = d["text"]
                    .as_str()
                    .or(d["thinking"].as_str())
                    .or(d["partial_json"].as_str());
                if let (Some(b), Some(p)) = (blocks.last_mut(), part) {
                    b.2.push_str(p);
                }
            }
            "message_delta" => stop = e["delta"]["stop_reason"].as_str().unwrap_or("").into(),
            _ => {}
        }
    }
    (blocks, stop, usage)
}

/// Responses SSE → the final `response` object.
fn response(body: &str) -> Value {
    events(body)
        .into_iter()
        .rfind(|e| e["type"] == "response.completed" || e["type"] == "response.incomplete")
        .map(|e| e["response"].clone())
        .unwrap_or(Value::Null)
}

/// Chat SSE → (finish_reason, content, tool-call arguments, usage).
fn chat(body: &str) -> (String, String, String, Value) {
    let (mut fin, mut content, mut args, mut usage) = (String::new(), String::new(), String::new(), Value::Null);
    for e in events(body) {
        if !e["usage"].is_null() {
            usage = e["usage"].clone();
        }
        for c in e["choices"].as_array().into_iter().flatten() {
            content.push_str(c["delta"]["content"].as_str().unwrap_or(""));
            for tc in c["delta"]["tool_calls"].as_array().into_iter().flatten() {
                args.push_str(tc["function"]["arguments"].as_str().unwrap_or(""));
            }
            if let Some(f) = c["finish_reason"].as_str() {
                fin = f.into();
            }
        }
    }
    (fin, content, args, usage)
}

fn is_json(s: &str) -> bool {
    serde_json::from_str::<Value>(s).is_ok()
}

#[derive(Default)]
struct Report(Vec<String>);

impl Report {
    fn check(&mut self, name: &str, ok: bool, detail: impl std::fmt::Display) {
        println!("{} {name}: {detail}", if ok { "PASS" } else { "FAIL" });
        if !ok {
            self.0.push(format!("{name}: {detail}"));
        }
    }
}

#[tokio::test]
async fn conformance() {
    let (Ok(engine), Ok(model)) = (
        std::env::var("AETHER_E2E_LLAMA_SERVER"),
        std::env::var("AETHER_E2E_MODEL"),
    ) else {
        eprintln!("conformance: skipped (set AETHER_E2E_LLAMA_SERVER and AETHER_E2E_MODEL)");
        return;
    };
    let d = start(Path::new(&engine), &model).await;
    let mut r = Report::default();

    // ---- Anthropic Messages (Claude Code) --------------------------------------------------
    let cc = req("msg-cc-full");
    let (s, body) = d.post("/v1/messages?beta=true", &cc).await;
    let (blocks, stop, usage) = messages(&body);
    let tool = blocks.iter().find(|b| b.0 == "tool_use");
    r.check(
        "messages: Claude Code request accepted as sent (F-43)",
        s == 200 && stop == "tool_use",
        format!("status {s}, stop_reason {stop:?}"),
    );
    r.check(
        "messages: tool_use with valid JSON input",
        tool.is_some_and(|t| t.1 == "Read" && is_json(&t.2)),
        format!("{tool:?}"),
    );
    let row = d.last_row().await;
    r.check(
        "messages: recorded as tool_use with valid tool calls",
        row["finish_reason"] == "tool_use" && row["tool_calls_valid"] == true && row["path"] == "/v1/messages",
        &row,
    );
    let prompt = usage["input_tokens"].as_i64().unwrap_or(0) + usage["cache_read_input_tokens"].as_i64().unwrap_or(0);
    let mut ct = cc.clone();
    for k in ["stream", "max_tokens", "temperature"] {
        ct.as_object_mut().unwrap().remove(k);
    }
    let (s, body) = d.post("/v1/messages/count_tokens", &ct).await;
    let counted = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| v["input_tokens"].as_i64());
    r.check(
        "messages: count_tokens equals the prompt (F-43)",
        s == 200 && counted == Some(prompt),
        format!("count_tokens {counted:?}, prompt {prompt}"),
    );
    // Long-prefix reuse: the same request again is served from the prompt cache.
    let (_, body) = d.post("/v1/messages", &cc).await;
    let (_, _, usage2) = messages(&body);
    let cached = usage2["cache_read_input_tokens"].as_i64().unwrap_or(0);
    r.check(
        "messages: repeated prefix reused from cache",
        cached + 2 >= prompt,
        format!("cache_read {cached} of {prompt}"),
    );
    let (s, body) = d.post("/v1/messages", &req("msg-roundtrip")).await;
    let (blocks, stop, _) = messages(&body);
    r.check(
        "messages: tool_result round trip (thinking with empty signature accepted)",
        s == 200 && stop == "end_turn" && blocks.iter().any(|b| b.0 == "text" && !b.2.trim().is_empty()),
        format!("status {s}, stop_reason {stop:?}"),
    );
    let (_, body) = d.post("/v1/messages", &req("msg-lengthcut")).await;
    let (_, stop, _) = messages(&body);
    let row = d.last_row().await;
    r.check(
        "messages: length cut reported as max_tokens and recorded",
        stop == "max_tokens" && row["finish_reason"] == "max_tokens",
        format!("stop_reason {stop:?}, recorded {}", row["finish_reason"]),
    );

    // ---- OpenAI Responses (Codex) ----------------------------------------------------------
    let (s, body) = d.post("/v1/responses", &req("resp-codex-function")).await;
    let resp = response(&body);
    let call = resp["output"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|o| o["type"] == "function_call");
    r.check(
        "responses: function tool called with valid JSON arguments",
        s == 200 && call.is_some_and(|c| c["name"] == "shell" && is_json(c["arguments"].as_str().unwrap_or(""))),
        format!("status {s}, {call:?}"),
    );
    let base_in = resp["usage"]["input_tokens"].as_i64();
    // F-17: aetherd sends `custom` tools as functions (adapters.rs), so the model sees them.
    let (s, body) = d.post("/v1/responses", &req("resp-codex-plus-custom")).await;
    let n = response(&body)["usage"]["input_tokens"].as_i64();
    r.check(
        "responses: adapter F-17, `custom` tool reaches the model",
        s == 200 && n > base_in,
        format!("status {s}, input_tokens {n:?} vs {base_in:?} without it"),
    );
    for t in ["web_search", "namespace"] {
        let (s, body) = d.post("/v1/responses", &req(&format!("resp-codex-plus-{t}"))).await;
        let n = response(&body)["usage"]["input_tokens"].as_i64();
        r.check(
            &format!("responses: known gap F-17, `{t}` tool accepted but dropped"),
            s == 200 && n == base_in,
            format!("status {s}, input_tokens {n:?} vs {base_in:?} without it"),
        );
    }
    let cached = response(&d.post("/v1/responses", &req("resp-codex-function")).await.1)["usage"]["input_tokens_details"]
        ["cached_tokens"]
        .as_i64()
        .unwrap_or(0);
    r.check(
        "responses: repeated prefix reused from cache",
        base_in.is_some_and(|b| cached + 2 >= b),
        format!("cached {cached} of {base_in:?}"),
    );
    // Asked to use apply_patch, the model now calls it, and Codex gets a custom_tool_call.
    for stream in [true, false] {
        let mut b = req("resp-custom-only-ask");
        b["stream"] = json!(stream);
        let (s, body) = d.post("/v1/responses", &b).await;
        let resp = if stream {
            response(&body)
        } else {
            serde_json::from_str(&body).unwrap_or(Value::Null)
        };
        let items: Vec<Value> = if stream {
            events(&body)
                .into_iter()
                .filter(|e| e["type"] == "response.output_item.done")
                .map(|e| e["item"].clone())
                .collect()
        } else {
            resp["output"].as_array().cloned().unwrap_or_default()
        };
        let call = items.iter().find(|i| i["name"] == "apply_patch");
        r.check(
            &format!("responses: adapter F-17, apply_patch returned as custom_tool_call (stream {stream})"),
            s == 200
                && call.is_some_and(|c| {
                    c["type"] == "custom_tool_call" && c["input"].as_str().is_some_and(|i| !i.is_empty())
                }),
            format!("status {s}, {call:?}"),
        );
    }
    let (s, _) = d.post("/v1/responses", &req("resp-roundtrip-custom")).await;
    r.check(
        "responses: adapter F-17, custom_tool_call input items accepted",
        s == 200,
        format!("status {s}"),
    );
    for case in [
        "resp-rt-reasoning-no-content",
        "resp-rt-reasoning-empty-content",
        "resp-rt-reasoning-content",
        "resp-rt-no-reasoning",
    ] {
        let (s, _) = d.post("/v1/responses", &req(case)).await;
        r.check(
            &format!("responses: adapter F-41, {case}"),
            s == 200,
            format!("status {s}"),
        );
    }
    for case in ["resp-lengthcut", "resp-lengthcut-nostream"] {
        let (s, body) = d.post("/v1/responses", &req(case)).await;
        let resp = if body.trim_start().starts_with('{') {
            serde_json::from_str(&body).unwrap_or(Value::Null)
        } else {
            response(&body)
        };
        let row = d.last_row().await;
        r.check(
            &format!("responses: known gap F-42, {case} reported as completed"),
            s == 200 && resp["status"] == "completed",
            format!("status {}", resp["status"]),
        );
        let warned = row["warnings"]
            .as_array()
            .is_some_and(|w| w.contains(&json!("truncated_as_completed")));
        r.check(
            &format!("responses: aetherd records {case} as max_output_tokens"),
            row["finish_reason"] == "max_output_tokens" && warned,
            format!("recorded {} {}", row["finish_reason"], row["warnings"]),
        );
    }

    // ---- OpenAI Chat Completions -----------------------------------------------------------
    let (s, body) = d.post("/v1/chat/completions", &req("chat-tool")).await;
    let (fin, _, args, usage) = chat(&body);
    r.check(
        "chat: tool call with valid JSON arguments",
        s == 200 && fin == "tool_calls" && is_json(&args),
        format!("status {s}, finish {fin:?}, args {args:?}"),
    );
    let prompt = usage["prompt_tokens"].as_i64().unwrap_or(0);
    let (_, body) = d.post("/v1/chat/completions", &req("chat-tool")).await;
    let cached = chat(&body).3["prompt_tokens_details"]["cached_tokens"]
        .as_i64()
        .unwrap_or(0);
    r.check(
        "chat: repeated prefix reused from cache",
        cached + 2 >= prompt,
        format!("cached {cached} of {prompt}"),
    );
    let (s, body) = d.post("/v1/chat/completions", &req("chat-roundtrip")).await;
    let (fin, content, _, _) = chat(&body);
    r.check(
        "chat: tool result round trip",
        s == 200 && fin == "stop" && !content.trim().is_empty(),
        format!("status {s}, finish {fin:?}"),
    );
    let (_, body) = d.post("/v1/chat/completions", &req("chat-lengthcut")).await;
    let (fin, _, _, _) = chat(&body);
    let row = d.last_row().await;
    r.check(
        "chat: length cut reported and recorded",
        fin == "length" && row["finish_reason"] == "length",
        format!("finish {fin:?}, recorded {}", row["finish_reason"]),
    );

    assert!(
        r.0.is_empty(),
        "{} conformance check(s) failed:\n{}",
        r.0.len(),
        r.0.join("\n")
    );
}
