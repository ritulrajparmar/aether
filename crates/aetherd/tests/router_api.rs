//! Gate 1, Phase 1 item 3: router control API (admin only).
//! * `GET /v1/aether/models`: the router's `/models`, each entry with an `aether` object
//!   (process memory when aetherd supervises the engine);
//! * `POST /v1/aether/models/{id}/load|unload`: forwarded as `{"model": id}` with the engine
//!   key, the router's status and body passed through (F-35); ids may contain `/` and `:`;
//! * `GET /v1/aether/models/sse`: the router's event stream, relayed as it arrives (F-36), and
//!   ended when the daemon shuts down so graceful shutdown is not held open;
//! * client tokens get 403; a not-ready engine gets 503.

use aetherd::clients::ClientStore;
use aetherd::gateway::{self, AppInner, Upstream};
use aetherd::recorder::Recorder;
use aetherd::scheduler::{Scheduler, SchedulerConfig};
use aetherd::supervisor::EngineState;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::StreamExt;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt;

const ADMIN: &str = "aether-test-admin-token-0123456789abcdef0123456789abcdef";
const PORT: u16 = 47615;

/// What the mock router received: (path, authorization, body).
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(String, String, Value)>>>);

impl Seen {
    fn push(&self, path: &str, h: &HeaderMap, body: Value) {
        let auth = h
            .get("authorization")
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default();
        self.0.lock().unwrap().push((path.into(), auth, body));
    }
    fn all(&self) -> Vec<(String, String, Value)> {
        self.0.lock().unwrap().clone()
    }
}

fn models_json() -> Value {
    json!({"data": [
        {"id": "m", "object": "model",
         "status": {"value": "loaded", "args": ["llama-server", "--port", "61234", "--alias", "m"]}},
        {"id": "org/x:Q8_0", "object": "model",
         "status": {"value": "unloaded", "args": ["llama-server", "--port", "0"]}}
    ]})
}

/// A b12774-like router (F-35, F-36).
async fn mock_router(seen: Seen) -> String {
    let s1 = seen.clone();
    let s2 = seen.clone();
    let s3 = seen.clone();
    let s4 = seen.clone();
    let app = Router::new()
        .route(
            "/models",
            get(move |h: HeaderMap| {
                let s = s1.clone();
                async move {
                    s.push("/models", &h, Value::Null);
                    Json(models_json())
                }
            }),
        )
        .route(
            "/models/load",
            post(move |h: HeaderMap, Json(b): Json<Value>| {
                let s = s2.clone();
                async move {
                    s.push("/models/load", &h, b.clone());
                    if b["model"] == "m" {
                        (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error":{"code":400,"message":"model is already running","type":"invalid_request_error"}})),
                        )
                            .into_response()
                    } else {
                        Json(json!({"success": true})).into_response()
                    }
                }
            }),
        )
        .route(
            "/models/unload",
            post(move |h: HeaderMap, Json(b): Json<Value>| {
                let s = s3.clone();
                async move {
                    s.push("/models/unload", &h, b);
                    Json(json!({"success": true}))
                }
            }),
        )
        .route(
            "/models/sse",
            get(move |h: HeaderMap| {
                let s = s4.clone();
                async move {
                    s.push("/models/sse", &h, Value::Null);
                    let events = futures::stream::iter([
                        Ok::<_, std::io::Error>(bytes::Bytes::from(
                            "data: {\"model\":\"m\",\"event\":\"model_status\",\"data\":{\"status\":\"loading\"}}\n\n",
                        )),
                        Ok(bytes::Bytes::from(
                            "data: {\"model\":\"m\",\"event\":\"status_change\",\"data\":{\"status\":\"loaded\"}}\n\n",
                        )),
                    ])
                    // Like the real router: the stream stays open.
                    .chain(futures::stream::pending());
                    (
                        [("content-type", "text/event-stream"), ("x-accel-buffering", "no")],
                        Body::from_stream(events),
                    )
                }
            }),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

struct Env {
    app: Router,
    scheduler: Scheduler,
    seen: Seen,
    client: String,
    _dir: tempfile::TempDir,
}

async fn env_with(upstream: impl FnOnce(String) -> Upstream) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let seen = Seen::default();
    let base = mock_router(seen.clone()).await;
    let clients = ClientStore::open(&dir.path().join("clients.db")).unwrap();
    let (_, client) = clients.create("agent", "agent".parse().unwrap()).unwrap();
    let scheduler = Scheduler::new(SchedulerConfig::default());
    let app = gateway::router(Arc::new(AppInner {
        port: PORT,
        token: ADMIN.into(),
        clients,
        scheduler: scheduler.clone(),
        upstream: upstream(base),
        http: gateway::http_client(),
        recorder: Recorder::start(dir.path().join("aether.db"), 1000).unwrap(),
        logs: None,
    }));
    Env {
        app,
        scheduler,
        seen,
        client,
        _dir: dir,
    }
}

async fn env() -> Env {
    env_with(|base| Upstream::Fixed {
        base_url: base,
        key: Some("engine-key".into()),
    })
    .await
}

fn req(method: &str, path: &str, token: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("host", format!("127.0.0.1:{PORT}"))
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

async fn call(app: &Router, r: Request<Body>) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(r).await.unwrap();
    let status = resp.status();
    let b = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

#[tokio::test]
async fn client_tokens_cannot_control_models() {
    let e = env().await;
    for (m, p) in [
        ("GET", "/v1/aether/models"),
        ("GET", "/v1/aether/models/sse"),
        ("POST", "/v1/aether/models/m/load"),
        ("POST", "/v1/aether/models/m/unload"),
    ] {
        let (s, _) = call(&e.app, req(m, p, &e.client)).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{m} {p}");
    }
    assert!(e.seen.all().is_empty(), "nothing reached the router");
}

#[tokio::test]
async fn lists_router_models_with_an_aether_object() {
    let e = env().await;
    let (s, v) = call(&e.app, req("GET", "/v1/aether/models", ADMIN)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let data = v["data"].as_array().unwrap();
    assert_eq!(data.len(), 2);
    assert_eq!(data[0]["id"], "m");
    assert_eq!(data[0]["status"]["value"], "loaded", "router fields pass through");
    for m in data {
        assert!(m.get("aether").is_some(), "{m}");
        // An external upstream has no process aetherd can measure.
        assert!(m["aether"]["process"].is_null(), "{m}");
    }
    assert!(v["engine"].is_null(), "{v}");
    let seen = e.seen.all();
    assert_eq!(seen[0].0, "/models");
    assert_eq!(seen[0].1, "Bearer engine-key", "the engine key, never the admin token");
}

#[tokio::test]
async fn load_and_unload_are_forwarded() {
    let e = env().await;
    let (s, v) = call(&e.app, req("POST", "/v1/aether/models/org/x:Q8_0/load", ADMIN)).await;
    assert_eq!((s, v), (StatusCode::OK, json!({"success": true})));
    // Percent-encoded ids work too.
    let (s, _) = call(&e.app, req("POST", "/v1/aether/models/org%2Fx%3AQ8_0/unload", ADMIN)).await;
    assert_eq!(s, StatusCode::OK);
    // The router's own errors pass through unchanged (F-35).
    let (s, v) = call(&e.app, req("POST", "/v1/aether/models/m/load", ADMIN)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(v["error"]["message"], "model is already running");

    let seen = e.seen.all();
    assert_eq!(
        seen.iter()
            .map(|(p, a, b)| (p.as_str(), a.as_str(), b.clone()))
            .collect::<Vec<_>>(),
        vec![
            ("/models/load", "Bearer engine-key", json!({"model": "org/x:Q8_0"})),
            ("/models/unload", "Bearer engine-key", json!({"model": "org/x:Q8_0"})),
            ("/models/load", "Bearer engine-key", json!({"model": "m"})),
        ]
    );

    // Anything else is ours to reject, without calling the router.
    for (m, p, want) in [
        ("POST", "/v1/aether/models/m/restart", StatusCode::NOT_FOUND),
        ("POST", "/v1/aether/models/load", StatusCode::NOT_FOUND),
        ("POST", "/v1/aether/models//load", StatusCode::BAD_REQUEST),
        ("GET", "/v1/aether/models/m/load", StatusCode::METHOD_NOT_ALLOWED),
    ] {
        let (s, v) = call(&e.app, req(m, p, ADMIN)).await;
        assert_eq!(s, want, "{m} {p} -> {v}");
    }
    assert_eq!(e.seen.all().len(), 3);
}

#[tokio::test]
async fn sse_is_relayed_and_ends_on_shutdown() {
    let e = env().await;
    let resp = e
        .app
        .clone()
        .oneshot(req("GET", "/v1/aether/models/sse", ADMIN))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "text/event-stream");
    let mut body = resp.into_body().into_data_stream();
    let mut got = String::new();
    while !got.contains("\"loaded\"") {
        let chunk = tokio::time::timeout(Duration::from_secs(5), body.next())
            .await
            .expect("events arrive as they are sent, not at the end")
            .expect("stream open")
            .unwrap();
        got.push_str(std::str::from_utf8(&chunk).unwrap());
    }
    assert!(
        got.starts_with("data: {\"model\":\"m\",\"event\":\"model_status\""),
        "{got}"
    );
    assert_eq!(e.seen.all()[0].1, "Bearer engine-key");

    // The upstream never ends; daemon shutdown must end the relay.
    e.scheduler.close();
    let end = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(c) = body.next().await {
            c.unwrap();
        }
    })
    .await;
    assert!(end.is_ok(), "relay still open after shutdown");
}

#[tokio::test]
async fn engine_not_ready_is_503() {
    let e = env_with(|_| {
        let (_tx, rx) = tokio::sync::watch::channel(EngineState::Starting { pid: 1, attempt: 1 });
        std::mem::forget(_tx);
        Upstream::Supervised {
            state: rx,
            key: "engine-key".into(),
        }
    })
    .await;
    for (m, p) in [
        ("GET", "/v1/aether/models"),
        ("GET", "/v1/aether/models/sse"),
        ("POST", "/v1/aether/models/m/load"),
    ] {
        let (s, v) = call(&e.app, req(m, p, ADMIN)).await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{m} {p} -> {v}");
        assert_eq!(v["error"]["type"], "engine_starting");
    }
    assert!(e.seen.all().is_empty());
}
