//! Phase 2: the Responses adapter for Codex (F-17, F-41). llama-server b12774 drops `custom`
//! (freeform) tools and rejects `custom_tool_call*` items and `reasoning` items without content.
//! aetherd rewrites such requests and, when it turned custom tools into functions, the answers:
//! * a `custom` tool becomes a `function` with one string parameter `input`;
//! * `custom_tool_call` / `custom_tool_call_output` input items become `function_call` (with
//!   `{"input": …}` arguments) / `function_call_output`;
//! * `reasoning` input items without non-empty `content` are dropped;
//! * in the answer, a `function_call` to one of those tools becomes a `custom_tool_call` with the
//!   raw `input`, in `output_item.added` / `.done` and the final `output`; its argument deltas
//!   are dropped (Codex reads only finished items);
//! * anything else is left exactly as it was.
//!
//! Payloads are b12774 captures in `docs/facts/raw-20261203-conformance/`.

use aetherd::adapters::{ResponsesAdapter, adapt_responses_request};
use aetherd::clients::ClientStore;
use aetherd::gateway::{self, AppInner, Upstream};
use aetherd::recorder::Recorder;
use aetherd::scheduler::{Scheduler, SchedulerConfig};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt;

fn raw(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/facts/raw-20261203-conformance")
        .join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn json_file(name: &str) -> Value {
    serde_json::from_str(&raw(name)).unwrap()
}

/// `(event name, data)` for each SSE event.
fn sse_events(text: &str) -> Vec<(Option<String>, Value)> {
    text.split("\n\n")
        .filter(|b| !b.trim().is_empty())
        .map(|b| {
            let ev = b.lines().find_map(|l| l.strip_prefix("event: ")).map(String::from);
            let data = b.lines().find_map(|l| l.strip_prefix("data: ")).expect("data line");
            (ev, serde_json::from_str(data).expect("json data"))
        })
        .collect()
}

#[test]
fn custom_tools_become_functions() {
    let mut body = json_file("resp-custom-only-ask.req.json");
    let before = body.clone();
    let a = adapt_responses_request(&mut body);
    assert!(a.changed);
    assert!(a.responses.is_some(), "answers need rewriting");
    let tools = body["tools"].as_array().unwrap();
    assert_eq!(tools[0], before["tools"][0], "function tools unchanged");
    let t = &tools[1];
    assert_eq!(t["type"], "function");
    assert_eq!(t["name"], "apply_patch");
    let desc = t["description"].as_str().unwrap();
    assert!(
        desc.starts_with(before["tools"][1]["description"].as_str().unwrap()),
        "{desc}"
    );
    assert!(
        desc.contains(before["tools"][1]["format"]["definition"].as_str().unwrap()),
        "grammar kept: {desc}"
    );
    assert_eq!(t["parameters"]["properties"]["input"]["type"], "string");
    assert_eq!(t["parameters"]["required"], json!(["input"]));
    // Everything except tools is untouched.
    for k in [
        "input",
        "model",
        "stream",
        "reasoning",
        "store",
        "include",
        "tool_choice",
    ] {
        assert_eq!(body[k], before[k], "{k}");
    }
}

#[test]
fn custom_tool_items_become_function_items() {
    let mut body = json_file("resp-roundtrip-custom.req.json");
    let a = adapt_responses_request(&mut body);
    assert!(a.changed && a.responses.is_some());
    let input = body["input"].as_array().unwrap();
    let call = input
        .iter()
        .find(|i| i["call_id"] == "call_2" && i["type"] == "function_call")
        .unwrap();
    assert_eq!(call["name"], "apply_patch");
    let args: Value = serde_json::from_str(call["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(
        args,
        json!({"input": "*** Begin Patch\n*** Add File: a.txt\n+hi\n*** End Patch\n"})
    );
    let out = input.iter().find(|i| i["type"] == "function_call_output").unwrap();
    assert_eq!(
        out,
        &json!({"type":"function_call_output","call_id":"call_2","output":"Done!"})
    );
    assert!(!input.iter().any(|i| i["type"].as_str().unwrap().starts_with("custom_")));
}

#[test]
fn reasoning_without_content_is_dropped() {
    for (case, keep) in [
        ("resp-rt-reasoning-no-content.req.json", false),
        ("resp-rt-reasoning-empty-content.req.json", false),
        ("resp-rt-reasoning-content.req.json", true),
    ] {
        let mut body = json_file(case);
        let n = body["input"].as_array().unwrap().len();
        let a = adapt_responses_request(&mut body);
        let kept = body["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["type"] == "reasoning");
        assert_eq!(kept, keep, "{case}");
        assert_eq!(
            body["input"].as_array().unwrap().len(),
            if keep { n } else { n - 1 },
            "{case}"
        );
        assert_eq!(a.changed, !keep, "{case}");
        assert!(a.responses.is_none(), "{case}: no custom tools, answers pass through");
    }
    // `content: null` (what Codex sends) is dropped too.
    let mut body = json!({"input":[{"type":"reasoning","summary":[],"content":null,"encrypted_content":null},
        {"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}]});
    assert!(adapt_responses_request(&mut body).changed);
    assert_eq!(body["input"].as_array().unwrap().len(), 1);
}

#[test]
fn other_requests_are_untouched() {
    for case in [
        "resp-codex-function.req.json",
        "resp-codex-plus-web_search.req.json",
        "resp-rt-no-reasoning.req.json",
    ] {
        let mut body = json_file(case);
        let before = body.clone();
        let a = adapt_responses_request(&mut body);
        assert!(!a.changed && a.responses.is_none(), "{case}");
        assert_eq!(body, before, "{case}");
    }
    let mut s = json!("not an object");
    assert!(!adapt_responses_request(&mut s).changed);
}

fn adapter() -> ResponsesAdapter {
    let mut body = json_file("resp-custom-only-ask.req.json");
    adapt_responses_request(&mut body).responses.unwrap()
}

#[test]
fn answers_get_custom_tool_calls_back() {
    // The final response object of the captured stream, as a non-stream answer would carry it.
    let done = sse_events(&raw("adapt-custom-as-function.resp.txt"))
        .into_iter()
        .find(|(_, d)| d["type"] == "response.completed")
        .unwrap()
        .1;
    let mut resp = done["response"].clone();
    let before = resp.clone();
    adapter().rewrite_response(&mut resp);
    let out = resp["output"].as_array().unwrap();
    let call = out.iter().find(|o| o["name"] == "apply_patch").unwrap();
    let orig = before["output"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["name"] == "apply_patch")
        .unwrap();
    assert_eq!(call["type"], "custom_tool_call");
    assert_eq!(call["call_id"], orig["call_id"]);
    assert_eq!(call["id"], orig["id"]);
    assert_eq!(call["status"], "completed");
    assert_eq!(call["input"], "*** Begin Patch\nhi\n%import common.LF\n*** End Patch");
    assert!(call.get("arguments").is_none());
    assert_eq!(out[0], before["output"][0], "reasoning untouched");
    assert_eq!(resp["usage"], before["usage"]);

    // A call to an ordinary function, or arguments that are not {"input": string}, stay usable.
    let mut r = json!({"object":"response","output":[
        {"type":"function_call","id":"fc_1","call_id":"c1","name":"shell","arguments":"{\"command\":[\"ls\"]}","status":"completed"},
        {"type":"function_call","id":"fc_2","call_id":"c2","name":"apply_patch","arguments":"not json","status":"completed"}]});
    adapter().rewrite_response(&mut r);
    assert_eq!(r["output"][0]["type"], "function_call");
    assert_eq!(r["output"][1]["type"], "custom_tool_call");
    assert_eq!(r["output"][1]["input"], "not json", "raw arguments as a fallback");
}

#[test]
fn streams_are_rewritten_event_by_event() {
    let text = raw("adapt-custom-as-function.resp.txt");
    let orig = sse_events(&text);
    // Feed in awkward chunk sizes: events split across chunks must still be rewritten.
    for size in [1, 7, 4096] {
        let mut rw = adapter().sse();
        let mut out = Vec::new();
        for c in text.as_bytes().chunks(size) {
            out.extend_from_slice(&rw.push(c));
        }
        out.extend_from_slice(&rw.finish());
        let got = sse_events(std::str::from_utf8(&out).unwrap());

        let patch_id = orig
            .iter()
            .find(|(_, d)| d["type"] == "response.output_item.added" && d["item"]["name"] == "apply_patch")
            .map(|(_, d)| d["item"]["id"].clone())
            .unwrap();
        let dropped = orig
            .iter()
            .filter(|(_, d)| d["type"] == "response.function_call_arguments.delta" && d["item_id"] == patch_id)
            .count();
        assert!(dropped > 0);
        assert_eq!(got.len(), orig.len() - dropped, "chunk size {size}");
        for (ev, d) in &got {
            assert_eq!(ev.as_deref(), d["type"].as_str(), "event line matches data type");
            assert!(!(d["type"] == "response.function_call_arguments.delta" && d["item_id"] == patch_id));
        }
        let items: Vec<&Value> = got
            .iter()
            .filter(|(_, d)| {
                matches!(
                    d["type"].as_str(),
                    Some("response.output_item.added" | "response.output_item.done")
                ) && d["item"]["name"] == "apply_patch"
            })
            .map(|(_, d)| &d["item"])
            .collect();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|i| i["type"] == "custom_tool_call"));
        assert_eq!(
            items[1]["input"],
            "*** Begin Patch\nhi\n%import common.LF\n*** End Patch"
        );
        let completed = &got.iter().find(|(_, d)| d["type"] == "response.completed").unwrap().1;
        assert_eq!(completed["response"]["output"][1]["type"], "custom_tool_call");
        // Every other event is unchanged.
        let others = |v: &Vec<(Option<String>, Value)>| -> Vec<Value> {
            v.iter()
                .filter(|(_, d)| {
                    d["item_id"] != patch_id && d["item"]["name"] != "apply_patch" && d["type"] != "response.completed"
                })
                .map(|(_, d)| d.clone())
                .collect()
        };
        assert_eq!(others(&got), others(&orig), "chunk size {size}");
        // ...and byte for byte: blocks the adapter leaves alone are not re-serialized.
        let out_text = std::str::from_utf8(&out).unwrap();
        for block in text.split("\n\n").filter(|b| !b.trim().is_empty()) {
            if !block.contains("apply_patch") && !block.contains(patch_id.as_str().unwrap()) {
                assert!(out_text.contains(block), "chunk size {size}: block changed:\n{block}");
            }
        }
    }
}

// ---- Through the gateway --------------------------------------------------------------------

const ADMIN: &str = "aether-test-admin-token-0123456789abcdef0123456789abcdef";
const PORT: u16 = 47615;

/// Records the bodies it receives; answers with the captured apply_patch call.
async fn engine(seen: Arc<Mutex<Vec<Value>>>) -> String {
    let app = Router::new().route(
        "/v1/responses",
        post(move |Json(b): Json<Value>| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(b.clone());
                let mut text = raw("adapt-custom-as-function.resp.txt");
                if b["user"] == "unterminated" {
                    // The last event without its closing blank line.
                    text = text.trim_end().to_string();
                }
                if b["stream"] == true {
                    ([("content-type", "text/event-stream")], text).into_response()
                } else {
                    let done = sse_events(&text)
                        .into_iter()
                        .find(|(_, d)| d["type"] == "response.completed")
                        .unwrap()
                        .1;
                    Json(done["response"].clone()).into_response()
                }
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn gateway_adapts_both_directions() {
    let dir = tempfile::tempdir().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let rec = Recorder::start(dir.path().join("aether.db"), 1000).unwrap();
    let app = gateway::router(Arc::new(AppInner {
        port: PORT,
        token: ADMIN.into(),
        clients: ClientStore::open(&dir.path().join("clients.db")).unwrap(),
        scheduler: Scheduler::new(SchedulerConfig::default()),
        upstream: Upstream::Fixed {
            base_url: engine(seen.clone()).await,
            key: None,
        },
        http: gateway::http_client(),
        recorder: rec.clone(),
        logs: None,
    }));
    let send = |body: Value| {
        let app = app.clone();
        async move {
            let r = Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("host", format!("127.0.0.1:{PORT}"))
                .header("authorization", format!("Bearer {ADMIN}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let resp = app.oneshot(r).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let b = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
            String::from_utf8(b.to_vec()).unwrap()
        }
    };
    let mut body = json_file("resp-custom-only-ask.req.json");

    // Streamed.
    let text = send(body.clone()).await;
    let sent = seen.lock().unwrap()[0].clone();
    assert!(
        sent["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["type"] == "function"),
        "{sent}"
    );
    let done: Vec<Value> = sse_events(&text)
        .into_iter()
        .filter(|(_, d)| d["type"] == "response.output_item.done")
        .map(|(_, d)| d["item"].clone())
        .collect();
    assert!(
        done.iter()
            .any(|i| i["type"] == "custom_tool_call" && i["name"] == "apply_patch"),
        "{done:?}"
    );

    // A last event without its closing blank line still reaches the client.
    let mut b = body.clone();
    b["user"] = json!("unterminated");
    let text = send(b).await;
    let last = sse_events(&text).pop().unwrap().1;
    assert_eq!(last["type"], "response.completed", "{text:?}");
    assert_eq!(last["response"]["output"][1]["type"], "custom_tool_call");

    // Not streamed.
    body["stream"] = json!(false);
    let resp: Value = serde_json::from_str(&send(body).await).unwrap();
    assert!(
        resp["output"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["type"] == "custom_tool_call")
    );

    // An ordinary request is forwarded byte for byte.
    let plain = json_file("resp-codex-function.req.json");
    send(plain.clone()).await;
    assert_eq!(seen.lock().unwrap()[3], plain);

    // The recorder sees the engine's answer: one tool call with valid JSON arguments.
    let mut rows = Vec::new();
    for _ in 0..100 {
        rows = rec.recent(10).unwrap();
        if rows.len() == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(rows.len(), 4);
    for r in &rows[1..] {
        assert_eq!(r["tool_calls"], 1, "{r}");
        assert_eq!(r["tool_calls_valid"], true, "{r}");
    }
}
