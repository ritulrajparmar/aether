//! Gateway gate tests (HANDOFF.md, Gate 1): auth, DNS-rebinding defence, header-preserving
//! passthrough, recorder warnings, engine-state handling.

use aetherd::clients::ClientStore;
use aetherd::gateway::{self, AppInner, Upstream};
use aetherd::recorder::Recorder;
use aetherd::scheduler::{Scheduler, SchedulerConfig};
use aetherd::supervisor::EngineState;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt;

const TOKEN: &str = "aether-test-token-0123456789abcdef0123456789abcdef";
const PORT: u16 = 47615;

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<HeaderMap>>>);

async fn mock_upstream(seen: Seen) -> String {
    let s1 = seen.clone();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let seen = s1.clone();
                async move {
                    seen.0.lock().unwrap().push(headers);
                    if body["stream"].as_bool().unwrap_or(false) {
                        let sse = concat!(
                            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"write\",\"arguments\":\"{\\\"path\\\": \\\"a\"}}]}}]}\n\n",
                            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"length\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n",
                            "data: [DONE]\n\n"
                        );
                        axum::response::Response::builder()
                            .header("content-type", "text/event-stream")
                            .header("x-upstream", "yes")
                            .body(Body::from(sse))
                            .unwrap()
                    } else {
                        axum::response::Response::builder()
                            .header("content-type", "application/json; charset=utf-8")
                            .header("x-upstream", "yes")
                            .body(Body::from(
                                json!({"choices":[{"message":{"content":"hi"},"finish_reason":"stop"}],
                                       "usage":{"prompt_tokens":3,"completion_tokens":1}})
                                .to_string(),
                            ))
                            .unwrap()
                    }
                }
            }),
        )
        .route("/v1/models", get(|| async { Json(json!({"object":"list","data":[{"id":"m1"}]})) }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

fn state(upstream: Upstream, recorder: Recorder) -> Arc<AppInner> {
    // These tests only use the admin token; an empty client store in a throwaway dir.
    let dir = tempfile::tempdir().unwrap();
    let clients = ClientStore::open(&dir.path().join("clients.db")).unwrap();
    std::mem::forget(dir);
    Arc::new(AppInner {
        port: PORT,
        token: TOKEN.into(),
        clients,
        scheduler: Scheduler::new(SchedulerConfig::default()),
        upstream,
        http: gateway::http_client(),
        recorder,
        logs: None,
    })
}

fn req(method: &str, path: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header("host", format!("127.0.0.1:{PORT}"))
}

async fn body_json(r: axum::response::Response) -> Value {
    let b = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&b).unwrap()
}

#[tokio::test]
async fn rejects_missing_or_bad_token() {
    let d = tempfile::tempdir().unwrap();
    let app = gateway::router(state(
        Upstream::Fixed {
            base_url: "http://127.0.0.1:9".into(),
            key: None,
        },
        Recorder::disabled(d.path().join("db")),
    ));
    let r = app
        .clone()
        .oneshot(req("GET", "/v1/models").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = app
        .clone()
        .oneshot(
            req("GET", "/v1/models")
                .header("authorization", "Bearer wrong")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    // health needs no token but still enforces Host
    let r = app
        .oneshot(req("GET", "/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
}

#[tokio::test]
async fn rejects_dns_rebinding_host_and_foreign_origin() {
    let d = tempfile::tempdir().unwrap();
    let app = gateway::router(state(
        Upstream::Fixed {
            base_url: "http://127.0.0.1:9".into(),
            key: None,
        },
        Recorder::disabled(d.path().join("db")),
    ));
    let forged = Request::builder()
        .uri("/health")
        .header("host", format!("attacker.example:{PORT}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(forged).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let cross = req("GET", "/v1/models")
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("origin", "https://evil.example")
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.oneshot(cross).await.unwrap().status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn x_api_key_accepted_and_unknown_v1_path_is_404() {
    let d = tempfile::tempdir().unwrap();
    let seen = Seen::default();
    let base = mock_upstream(seen).await;
    let app = gateway::router(state(
        Upstream::Fixed {
            base_url: base,
            key: None,
        },
        Recorder::disabled(d.path().join("db")),
    ));
    let r = app
        .clone()
        .oneshot(
            req("GET", "/v1/models")
                .header("x-api-key", TOKEN)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["data"][0]["id"], "m1");
    let r = app
        .oneshot(
            req("POST", "/v1/admin/load")
                .header("x-api-key", TOKEN)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn nonstream_json_passthrough_preserves_headers_and_swaps_key() {
    let d = tempfile::tempdir().unwrap();
    let seen = Seen::default();
    let base = mock_upstream(seen.clone()).await;
    let rec = Recorder::start(d.path().join("db"), 1000).unwrap();
    let app = gateway::router(state(
        Upstream::Fixed {
            base_url: base,
            key: Some("engine-key".into()),
        },
        rec.clone(),
    ));
    let r = app
        .oneshot(
            req("POST", "/v1/chat/completions")
                .header("authorization", format!("Bearer {TOKEN}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({"model":"m1","messages":[]}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        r.headers()["content-type"],
        "application/json; charset=utf-8",
        "must NOT be forced to text/event-stream"
    );
    assert_eq!(r.headers()["x-upstream"], "yes");
    assert!(r.headers().get("x-aether-warnings").is_none());
    assert_eq!(body_json(r).await["choices"][0]["message"]["content"], "hi");

    let h = seen.0.lock().unwrap()[0].clone();
    assert_eq!(
        h["authorization"], "Bearer engine-key",
        "client token must be replaced by engine key"
    );
    assert!(
        !format!("{h:?}").contains(TOKEN),
        "client token must never reach the engine"
    );

    let rows = wait_rows(&rec, 1).await;
    assert_eq!(rows[0]["model"], "m1");
    assert_eq!(rows[0]["prompt_tokens"], 3);
    assert_eq!(rows[0]["stream"], false);
}

#[tokio::test]
async fn stream_passthrough_is_byte_exact_and_records_warnings() {
    let d = tempfile::tempdir().unwrap();
    let base = mock_upstream(Seen::default()).await;
    let rec = Recorder::start(d.path().join("db"), 1000).unwrap();
    let app = gateway::router(state(
        Upstream::Fixed {
            base_url: base,
            key: None,
        },
        rec.clone(),
    ));
    let r = app
        .oneshot(
            req("POST", "/v1/chat/completions")
                .header("authorization", format!("Bearer {TOKEN}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model":"m1","stream":true,"messages":[]}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.headers()["content-type"], "text/event-stream");
    let b = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
    let text = String::from_utf8(b.to_vec()).unwrap();
    assert!(text.ends_with("data: [DONE]\n\n"));
    assert!(text.contains("finish_reason\":\"length"));

    let rows = wait_rows(&rec, 1).await;
    let w = rows[0]["warnings"].as_array().unwrap();
    assert!(w.iter().any(|x| x == "tool_call_cut_by_length"), "{rows:?}");
    assert!(w.iter().any(|x| x == "invalid_tool_call_json"), "{rows:?}");
    assert_eq!(rows[0]["tool_calls_valid"], false);
    assert!(rows[0]["ttft_ms"].is_number());
}

#[tokio::test]
async fn engine_states_map_to_503_and_502() {
    let d = tempfile::tempdir().unwrap();
    let (tx, rx) = tokio::sync::watch::channel(EngineState::Starting { pid: 1, attempt: 1 });
    let app = gateway::router(state(
        Upstream::Supervised {
            state: rx,
            key: "k".into(),
        },
        Recorder::disabled(d.path().join("db")),
    ));
    let mk = || {
        req("GET", "/v1/models")
            .header("authorization", format!("Bearer {TOKEN}"))
            .body(Body::empty())
            .unwrap()
    };
    let r = app.clone().oneshot(mk()).await.unwrap();
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.headers()["retry-after"], "2");
    tx.send_replace(EngineState::Failed {
        reason: "boom".into(),
        attempt: 1,
    });
    assert_eq!(app.oneshot(mk()).await.unwrap().status(), StatusCode::BAD_GATEWAY);
}

async fn wait_rows(rec: &Recorder, n: usize) -> Vec<Value> {
    for _ in 0..100 {
        let rows = rec.recent(10).unwrap();
        if rows.len() >= n {
            return rows;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("recorder did not receive {n} rows");
}
