//! Gate 1, Phase 1 item 5: recorder truncation and cache signals, tested with payloads captured
//! from b12774 (`docs/facts/raw-20261202T155243/`, `docs/facts/raw-20261203-signals/`).
//! * `context_overflow`: the 400 `exceed_context_size_error` (F-12), also for `stream: true`;
//! * `near_context_limit`: prompt + completion ≥ 95% of the model's per-slot n_ctx (F-38);
//! * `prompt_cache_miss`: a request that starts with a prompt the same client sent to the same
//!   model within the window, but reused less than half of it from the cache (F-39).

use aetherd::clients::ClientStore;
use aetherd::gateway::{self, AppInner, Upstream};
use aetherd::inspect::{Observed, SseInspector};
use aetherd::recorder::Recorder;
use aetherd::scheduler::{Scheduler, SchedulerConfig};
use aetherd::signals::{CacheTracker, PrefixKeys};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tower::ServiceExt;

fn raw(rel: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/facts")
        .join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// The JSON body of a curl transcript (`$ curl …`, headers, blank line, body).
fn transcript_body(rel: &str) -> Value {
    let t = raw(rel);
    let body = t.lines().rev().find(|l| l.trim_start().starts_with('{')).unwrap();
    serde_json::from_str(body.trim()).unwrap()
}

fn json_file(rel: &str) -> Value {
    serde_json::from_str(&raw(rel)).unwrap()
}

fn observe(v: &Value) -> Observed {
    let mut o = Observed::default();
    o.observe(v);
    o
}

#[test]
fn context_overflow_from_real_400() {
    for f in [
        "raw-20261202T155243/overflow.txt",
        "raw-20261202T155243/overflow-stream.txt",
    ] {
        let o = observe(&transcript_body(f));
        assert_eq!(o.context_overflow, Some((3009, 1024)), "{f}");
        assert_eq!(o.prompt_tokens, Some(3009), "{f}: the prompt size is recorded");
        assert_eq!(o.context_warnings(None), ["context_overflow"], "{f}");
        assert_eq!(
            o.context_warnings(Some(40960)),
            ["context_overflow"],
            "the error's own n_ctx wins"
        );
    }
}

#[test]
fn near_context_limit_from_real_generation() {
    // 909 prompt + 115 completion = 1024 = n_ctx, finish_reason length (F-12).
    let o = observe(&transcript_body("raw-20261202T155243/near-limit.txt"));
    assert_eq!((o.prompt_tokens, o.completion_tokens), (Some(909), Some(115)));
    assert_eq!(o.context_warnings(Some(1024)), ["near_context_limit"]);
    assert!(o.context_warnings(Some(40960)).is_empty());
    assert!(o.context_warnings(None).is_empty(), "unknown n_ctx: no guess");
    // 1363 of 2048 is not near.
    let o = observe(&json_file("raw-20261203-signals/resp-a-first.json"));
    assert!(o.context_warnings(Some(2048)).is_empty());
    // The 95% boundary.
    let mut o = Observed::default();
    o.observe(&json!({"usage": {"prompt_tokens": 1945, "completion_tokens": 0}}));
    assert!(o.context_warnings(Some(2048)).is_empty(), "1945 < 0.95 * 2048 = 1945.6");
    o.observe(&json!({"usage": {"prompt_tokens": 1946, "completion_tokens": 0}}));
    assert_eq!(o.context_warnings(Some(2048)), ["near_context_limit"]);
}

#[test]
fn usage_from_streams_without_usage_and_from_messages() {
    // No stream_options: only `timings` in the last chunk (F-39).
    let mut s = SseInspector::default();
    s.feed(raw("raw-20261203-signals/resp-a-stream-no-usage.txt").as_bytes());
    assert_eq!(s.obs.prompt_tokens, Some(1352), "cache_n + prompt_n");
    assert_eq!(s.obs.cached_tokens, Some(1351));
    assert_eq!(s.obs.completion_tokens, Some(11), "predicted_n");
    // Anthropic Messages: input_tokens excludes cache reads (F-39).
    let o = observe(&json!({"type":"message","stop_reason":"end_turn","content":[],
        "usage":{"cache_read_input_tokens":1351,"input_tokens":1,"output_tokens":11}}));
    assert_eq!((o.prompt_tokens, o.cached_tokens), (Some(1352), Some(1351)));
    // Chat usage wins over timings when both are present.
    let o = observe(&json_file("raw-20261203-signals/resp-a-repeat.json"));
    assert_eq!((o.prompt_tokens, o.cached_tokens), (Some(1352), Some(1351)));
}

fn keys(rel: &str) -> PrefixKeys {
    PrefixKeys::from_request("/v1/chat/completions", &json_file(rel)).unwrap()
}

fn cached(rel: &str) -> (Option<i64>, Option<i64>) {
    let o = observe(&json_file(rel));
    (o.prompt_tokens, o.cached_tokens)
}

#[test]
fn cache_miss_on_the_real_sequence() {
    let t = CacheTracker::new(Duration::from_secs(600));
    let now = Instant::now();
    let a = keys("raw-20261203-signals/req-a.json");
    let cont = keys("raw-20261203-signals/req-a-cont.json");
    let check = |k: &PrefixKeys, rel: &str, client: &str, model: &str, at: Instant| {
        let (p, c) = cached(rel);
        t.check(client, model, k, p, c, at)
    };
    assert!(
        !check(&a, "raw-20261203-signals/resp-a-first.json", "c", "m", now),
        "first: nothing to reuse"
    );
    assert!(
        !check(&a, "raw-20261203-signals/resp-a-repeat.json", "c", "m", now),
        "repeat: 1351 reused"
    );
    assert!(
        !check(&cont, "raw-20261203-signals/resp-a-cont.json", "c", "m", now),
        "continuation: 1352 reused"
    );
    assert!(
        check(&a, "raw-20261203-signals/resp-a-after-reload.json", "c", "m", now),
        "after reload: 0 of 1352 reused"
    );
    // A continuation after a reload is a miss too.
    let (p, _) = cached("raw-20261203-signals/resp-a-cont.json");
    assert!(t.check("c", "m", &cont, p, Some(0), now));
}

#[test]
fn cache_miss_needs_same_client_model_window_and_a_real_prefix() {
    let a = keys("raw-20261203-signals/req-a.json");
    let now = Instant::now();
    let fresh = || {
        let t = CacheTracker::new(Duration::from_secs(600));
        assert!(!t.check("c", "m", &a, Some(1352), Some(0), now));
        t
    };
    assert!(
        !fresh().check("other", "m", &a, Some(1352), Some(0), now),
        "other client"
    );
    assert!(
        !fresh().check("c", "other", &a, Some(1352), Some(0), now),
        "other model"
    );
    assert!(
        !fresh().check("c", "m", &a, Some(1352), Some(0), now + Duration::from_secs(601)),
        "outside the window"
    );
    assert!(fresh().check("c", "m", &a, Some(1352), Some(0), now + Duration::from_secs(599)));
    assert!(
        !fresh().check("c", "m", &a, Some(1352), None, now),
        "no cache field: no claim"
    );
    assert!(
        !fresh().check("c", "m", &a, Some(1352), Some(700), now),
        "over half reused"
    );
    assert!(
        fresh().check("c", "m", &a, Some(1352), Some(600), now),
        "under half reused"
    );
    // Small prompts are cheap to recompute: not worth a warning.
    let t = CacheTracker::new(Duration::from_secs(600));
    assert!(!t.check("c", "m", &a, Some(100), Some(0), now));
    assert!(!t.check("c", "m", &a, Some(100), Some(0), now));
    // A different conversation shares no full prompt with A.
    let mut b = json_file("raw-20261203-signals/req-a.json");
    b["messages"][1]["content"] = json!("something else");
    let b = PrefixKeys::from_request("/v1/chat/completions", &b).unwrap();
    assert!(!fresh().check("c", "m", &b, Some(1352), Some(0), now));
    // Tools are part of the prefix.
    let mut a2 = json_file("raw-20261203-signals/req-a.json");
    a2["tools"] = json!([{"type":"function","function":{"name":"f","parameters":{}}}]);
    let a2 = PrefixKeys::from_request("/v1/chat/completions", &a2).unwrap();
    assert!(!fresh().check("c", "m", &a2, Some(1352), Some(0), now));
}

#[test]
fn prefix_keys_per_api() {
    let msg = json!({"model":"m","system":"s","messages":[{"role":"user","content":"hi"}]});
    assert!(PrefixKeys::from_request("/v1/messages", &msg).is_some());
    let resp = json!({"model":"m","instructions":"s","input":[{"role":"user","content":"hi"}]});
    assert!(PrefixKeys::from_request("/v1/responses", &resp).is_some());
    let resp_str = json!({"model":"m","input":"hi"});
    assert!(PrefixKeys::from_request("/v1/responses", &resp_str).is_some());
    // No message list: nothing to compare.
    assert!(PrefixKeys::from_request("/v1/completions", &json!({"prompt":"hi"})).is_none());
    assert!(PrefixKeys::from_request("/v1/embeddings", &json!({"input":"hi"})).is_none());
    assert!(PrefixKeys::from_request("/v1/chat/completions", &json!({"messages":[]})).is_none());
}

// ---- Through the gateway --------------------------------------------------------------------

const ADMIN: &str = "aether-test-admin-token-0123456789abcdef0123456789abcdef";
const PORT: u16 = 47615;

/// Replays captured responses in order; `/models` reports n_ctx 1024 for model "small".
async fn replay_engine(responses: Vec<(u16, Value)>) -> String {
    let q = Arc::new(Mutex::new(responses.into_iter()));
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |Json(_b): Json<Value>| {
                let q = q.clone();
                async move {
                    let (s, v) = q.lock().unwrap().next().expect("unexpected request");
                    (StatusCode::from_u16(s).unwrap(), Json(v)).into_response()
                }
            }),
        )
        .route(
            "/models",
            get(|| async { Json(json!({"data":[{"id":"small","status":{"value":"loaded"},"meta":{"n_ctx":1024}}]})) }),
        )
        .route("/slots", get(|| async { Json(json!([{"id":0,"n_ctx":1024}])) }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

struct Env {
    app: Router,
    rec: Recorder,
    scheduler: Scheduler,
    _dir: tempfile::TempDir,
}

async fn env(responses: Vec<(u16, Value)>) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let base = replay_engine(responses).await;
    let rec = Recorder::start(dir.path().join("aether.db"), 1000).unwrap();
    let scheduler = Scheduler::new(SchedulerConfig::default());
    let app = gateway::router(Arc::new(AppInner {
        port: PORT,
        token: ADMIN.into(),
        clients: ClientStore::open(&dir.path().join("clients.db")).unwrap(),
        scheduler: scheduler.clone(),
        upstream: Upstream::Fixed {
            base_url: base,
            key: None,
        },
        http: gateway::http_client(),
        recorder: rec.clone(),
        logs: None,
    }));
    Env {
        app,
        rec,
        scheduler,
        _dir: dir,
    }
}

async fn chat(app: &Router, body: &Value) -> (StatusCode, String) {
    let r = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("host", format!("127.0.0.1:{PORT}"))
        .header("authorization", format!("Bearer {ADMIN}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(r).await.unwrap();
    let w = resp
        .headers()
        .get("x-aether-warnings")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    let s = resp.status();
    axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (s, w)
}

async fn rows(rec: &Recorder, n: usize) -> Vec<Value> {
    for _ in 0..100 {
        let r = rec.recent(20).unwrap();
        if r.len() >= n {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("recorder did not get {n} rows");
}

#[tokio::test]
async fn gateway_flags_a_cache_miss_and_records_it() {
    let e = env(vec![
        (200, json_file("raw-20261203-signals/resp-a-first.json")),
        (200, json_file("raw-20261203-signals/resp-a-repeat.json")),
        (200, json_file("raw-20261203-signals/resp-a-after-reload.json")),
    ])
    .await;
    let a = json_file("raw-20261203-signals/req-a.json");
    assert_eq!(chat(&e.app, &a).await, (StatusCode::OK, String::new()));
    assert_eq!(chat(&e.app, &a).await, (StatusCode::OK, String::new()));
    assert_eq!(
        chat(&e.app, &a).await,
        (StatusCode::OK, "prompt_cache_miss".to_string())
    );
    let r = rows(&e.rec, 3).await;
    assert_eq!(r[0]["warnings"], json!(["prompt_cache_miss"]), "newest first");
    assert_eq!(r[1]["warnings"], json!([]));
}

#[tokio::test]
async fn gateway_records_overflow_and_near_limit_with_n_ctx() {
    let overflow = transcript_body("raw-20261202T155243/overflow.txt");
    let near = transcript_body("raw-20261202T155243/near-limit.txt");
    let e = env(vec![(200, near.clone()), (400, overflow), (200, near)]).await;
    let req = json!({"model":"small","messages":[{"role":"user","content":"x"}]});

    // The first request teaches the gateway the model's n_ctx (from /models meta.n_ctx, F-38).
    chat(&e.app, &req).await;
    for _ in 0..100 {
        if e.scheduler.n_ctx("small").is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(e.scheduler.n_ctx("small"), Some(1024));

    let mut s = req.clone();
    s["stream"] = json!(true);
    let (st, w) = chat(&e.app, &s).await;
    assert_eq!(
        (st, w.as_str()),
        (StatusCode::BAD_REQUEST, ""),
        "errors pass through untouched"
    );
    // A different prompt, so this replayed 0-cached response is not also a cache miss.
    let other = json!({"model":"small","messages":[{"role":"user","content":"y"}]});
    let (st, w) = chat(&e.app, &other).await;
    assert_eq!((st, w.as_str()), (StatusCode::OK, "near_context_limit"));

    let r = rows(&e.rec, 3).await;
    assert_eq!(r[0]["warnings"], json!(["near_context_limit"]));
    assert_eq!(r[0]["n_ctx"], 1024);
    assert_eq!(r[1]["warnings"], json!(["context_overflow"]));
    assert_eq!(r[1]["status"], 400);
    assert_eq!(r[1]["prompt_tokens"], 3009);
    assert_eq!(r[1]["n_ctx"], 1024);
    assert_eq!(r[1]["stream"], true);
}
