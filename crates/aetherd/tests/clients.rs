//! Gate 1, Phase 1 item 1: per-client tokens.
//! * a client token can't call admin routes;
//! * a revoked token gets 401, also after a restart;
//! * only a SHA-256 of each token is stored;
//! * the client name is recorded in the flight recorder;
//! * client tokens are never forwarded upstream.

use aetherd::clients::ClientStore;
use aetherd::gateway::{self, AppInner, Upstream};
use aetherd::recorder::Recorder;
use aetherd::scheduler::{Scheduler, SchedulerConfig};
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt;

const ADMIN: &str = "aether-test-admin-token-0123456789abcdef0123456789abcdef";
const PORT: u16 = 47615;

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<HeaderMap>>>);

async fn mock_upstream(seen: Seen) -> String {
    let app = Router::new().route(
        "/v1/models",
        get(move |h: HeaderMap| {
            let seen = seen.clone();
            async move {
                seen.0.lock().unwrap().push(h);
                Json(json!({"object":"list","data":[{"id":"m1"}]}))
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
    rec: Recorder,
    seen: Seen,
    _dir: tempfile::TempDir,
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let seen = Seen::default();
    let base = mock_upstream(seen.clone()).await;
    let rec = Recorder::start(dir.path().join("aether.db"), 1000).unwrap();
    let clients = ClientStore::open(&dir.path().join("clients.db")).unwrap();
    let app = gateway::router(Arc::new(AppInner {
        port: PORT,
        token: ADMIN.into(),
        clients,
        scheduler: Scheduler::new(SchedulerConfig::default()),
        upstream: Upstream::Fixed {
            base_url: base,
            key: Some("engine-key".into()),
        },
        http: gateway::http_client(),
        recorder: rec.clone(),
        logs: None,
    }));
    Env {
        app,
        rec,
        seen,
        _dir: dir,
    }
}

fn req(method: &str, path: &str, token: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header("host", format!("127.0.0.1:{PORT}"))
        .header("authorization", format!("Bearer {token}"))
}

async fn call(app: &Router, r: Request<Body>) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(r).await.unwrap();
    let status = resp.status();
    let b = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

async fn create(app: &Router, body: Value) -> (StatusCode, Value) {
    call(
        app,
        req("POST", "/v1/aether/clients", ADMIN)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await
}

async fn new_client(app: &Router, name: &str, priority: &str) -> String {
    let (s, v) = create(app, json!({"name": name, "priority": priority})).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["name"], name);
    assert_eq!(v["priority"], priority);
    v["token"].as_str().expect("token returned once on create").to_string()
}

async fn get_status(app: &Router, path: &str, token: &str) -> StatusCode {
    call(app, req("GET", path, token).body(Body::empty()).unwrap()).await.0
}

#[tokio::test]
async fn client_token_cannot_call_admin_routes() {
    let e = env().await;
    let t = new_client(&e.app, "claude-code", "agent").await;

    // Proxied API and read-only status work.
    assert_eq!(get_status(&e.app, "/v1/models", &t).await, StatusCode::OK);
    assert_eq!(get_status(&e.app, "/v1/aether/status", &t).await, StatusCode::OK);

    // Admin routes are forbidden (authenticated, but not admin).
    for p in ["/v1/aether/clients", "/v1/aether/requests", "/v1/aether/logs"] {
        assert_eq!(get_status(&e.app, p, &t).await, StatusCode::FORBIDDEN, "{p}");
    }
    let (s, _) = call(
        &e.app,
        req("POST", "/v1/aether/clients", &t)
            .header("content-type", "application/json")
            .body(Body::from(json!({"name":"evil","priority":"interactive"}).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = call(
        &e.app,
        req("DELETE", "/v1/aether/clients/claude-code", &t)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // The admin can list; tokens and hashes are never listed.
    let (s, v) = call(
        &e.app,
        req("GET", "/v1/aether/clients", ADMIN).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["data"][0]["name"], "claude-code");
    assert_eq!(v["data"][0]["priority"], "agent");
    assert!(!v.to_string().contains(&t));
    assert!(v["data"][0].get("token").is_none() && v["data"][0].get("token_sha256").is_none());

    // The client token never reaches the engine; the engine key does.
    let h = e.seen.0.lock().unwrap()[0].clone();
    assert_eq!(h["authorization"], "Bearer engine-key");
    assert!(!format!("{h:?}").contains(&t));
}

#[tokio::test]
async fn revoked_token_gets_401_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("clients.db");
    let store = ClientStore::open(&db).unwrap();
    let (_, keep) = store.create("keep", "interactive".parse().unwrap()).unwrap();
    let (_, gone) = store.create("gone", "batch".parse().unwrap()).unwrap();
    assert_eq!(store.authenticate(&gone).unwrap().name, "gone");
    assert!(store.revoke("gone").unwrap());
    assert!(store.authenticate(&gone).is_none());
    assert!(!store.revoke("gone").unwrap(), "second revoke reports not found");

    // A restart (new store on the same file) keeps both facts.
    let store2 = ClientStore::open(&db).unwrap();
    assert_eq!(store2.authenticate(&keep).unwrap().name, "keep");
    assert!(store2.authenticate(&gone).is_none());

    // Through the gateway: works, revoke, then 401.
    let e = env().await;
    let t = new_client(&e.app, "aider", "batch").await;
    assert_eq!(get_status(&e.app, "/v1/models", &t).await, StatusCode::OK);
    let (s, _) = call(
        &e.app,
        req("DELETE", "/v1/aether/clients/aider", ADMIN)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(get_status(&e.app, "/v1/models", &t).await, StatusCode::UNAUTHORIZED);
    let (s, _) = call(
        &e.app,
        req("DELETE", "/v1/aether/clients/aider", ADMIN)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn only_token_hash_is_stored() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("clients.db");
    let store = ClientStore::open(&db).unwrap();
    let (_, token) = store.create("codex", "agent".parse().unwrap()).unwrap();
    drop(store);

    let raw = read_all_db_files(&db);
    assert!(!contains(&raw, token.as_bytes()), "plaintext token must not be on disk");
    let hash = aetherd::clients::token_hash(&token);
    assert!(contains(&raw, &hash), "SHA-256 of the token is what is stored");

    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&db).unwrap().permissions().mode() & 0o777, 0o600);
}

#[tokio::test]
async fn client_name_is_recorded() {
    let e = env().await;
    let t = new_client(&e.app, "continue", "interactive").await;
    assert_eq!(get_status(&e.app, "/v1/models", &t).await, StatusCode::OK);
    assert_eq!(get_status(&e.app, "/v1/models", ADMIN).await, StatusCode::OK);
    let rows = wait_rows(&e.rec, 2).await;
    // newest first
    assert_eq!(rows[0]["client"], "admin");
    assert_eq!(rows[1]["client"], "continue");
}

#[tokio::test]
async fn create_validates_input() {
    let e = env().await;
    new_client(&e.app, "opencode", "agent").await;
    let cases = [
        (json!({"name":"opencode","priority":"agent"}), StatusCode::CONFLICT),
        (json!({"name":"admin","priority":"agent"}), StatusCode::BAD_REQUEST),
        (json!({"name":"Bad Name!","priority":"agent"}), StatusCode::BAD_REQUEST),
        (json!({"name":"","priority":"agent"}), StatusCode::BAD_REQUEST),
        (
            json!({"name":"x".repeat(65),"priority":"agent"}),
            StatusCode::BAD_REQUEST,
        ),
        (json!({"name":"ok","priority":"urgent"}), StatusCode::BAD_REQUEST),
        (json!({"name":"ok"}), StatusCode::BAD_REQUEST),
        (
            json!({"name":"ok","priority":"agent","extra":1}),
            StatusCode::BAD_REQUEST,
        ),
    ];
    for (body, want) in cases {
        let (s, v) = create(&e.app, body.clone()).await;
        assert_eq!(s, want, "{body} -> {v}");
        assert!(v["error"]["type"].is_string(), "{v}");
    }
    let (s, _) = call(
        &e.app,
        req("POST", "/v1/aether/clients", ADMIN)
            .header("content-type", "application/json")
            .body(Body::from("not json"))
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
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

fn read_all_db_files(db: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    for suffix in ["", "-wal", "-shm"] {
        let p = format!("{}{suffix}", db.display());
        if let Ok(b) = std::fs::read(&p) {
            out.extend(b);
        }
    }
    out
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}
