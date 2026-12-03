//! Gate 1, Phase 1 item 2: priority classes.
//! "With N agent requests saturating the engine, an interactive request starts within one slot
//! turnover." The mock engine holds every request until the test releases a slot, and records
//! the order in which requests reach it.

use aetherd::clients::ClientStore;
use aetherd::gateway::{self, AppInner, Upstream};
use aetherd::recorder::Recorder;
use aetherd::scheduler::{Scheduler, SchedulerConfig};
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;
use tower::ServiceExt;

const ADMIN: &str = "aether-test-admin-token-0123456789abcdef0123456789abcdef";
const PORT: u16 = 47615;

/// A fake engine: every chat request records its `x-test-id`, then waits for a permit from
/// `release` before answering.
#[derive(Clone)]
struct Engine {
    arrivals: Arc<Mutex<Vec<String>>>,
    release: Arc<Semaphore>,
}

async fn mock_engine() -> (String, Engine) {
    let e = Engine {
        arrivals: Arc::default(),
        release: Arc::new(Semaphore::new(0)),
    };
    let e2 = e.clone();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |h: HeaderMap, Json(_b): Json<Value>| {
            let e = e2.clone();
            async move {
                let id = h["x-test-id"].to_str().unwrap().to_string();
                e.arrivals.lock().unwrap().push(id);
                e.release.acquire().await.unwrap().forget();
                Json(json!({"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}))
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (format!("http://{addr}"), e)
}

struct Env {
    app: Router,
    scheduler: Scheduler,
    engine: Engine,
    rec: Recorder,
    tokens: std::collections::HashMap<&'static str, String>,
    _dir: tempfile::TempDir,
}

async fn env(cfg: SchedulerConfig) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let (base, engine) = mock_engine().await;
    let clients = ClientStore::open(&dir.path().join("clients.db")).unwrap();
    let mut tokens = std::collections::HashMap::new();
    for (name, p) in [("agent", "agent"), ("batch", "batch"), ("chat", "interactive")] {
        tokens.insert(name, clients.create(name, p.parse().unwrap()).unwrap().1);
    }
    let rec = Recorder::start(dir.path().join("aether.db"), 1000).unwrap();
    let scheduler = Scheduler::new(cfg);
    let app = gateway::router(Arc::new(AppInner {
        port: PORT,
        token: ADMIN.into(),
        clients,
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
        scheduler,
        engine,
        rec,
        tokens,
        _dir: dir,
    }
}

fn cfg(slots: u32, reserve: u32) -> SchedulerConfig {
    SchedulerConfig {
        default_slots: slots,
        reserve_interactive: reserve,
        queue_timeout: Duration::from_secs(30),
        discover_slots: false,
    }
}

impl Env {
    /// Start a chat request as `who` in the background; returns its status when done.
    fn send(&self, who: &str, id: &str) -> tokio::task::JoinHandle<StatusCode> {
        let token = if who == "admin" {
            ADMIN.to_string()
        } else {
            self.tokens[who].clone()
        };
        let r = Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header("host", format!("127.0.0.1:{PORT}"))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header("x-test-id", id)
            .body(Body::from(json!({"model":"m","messages":[]}).to_string()))
            .unwrap();
        let app = self.app.clone();
        tokio::spawn(async move { app.oneshot(r).await.unwrap().status() })
    }

    fn arrivals(&self) -> Vec<String> {
        self.engine.arrivals.lock().unwrap().clone()
    }

    async fn status(&self) -> Value {
        let r = Request::builder()
            .uri("/v1/aether/status")
            .header("host", format!("127.0.0.1:{PORT}"))
            .header("authorization", format!("Bearer {ADMIN}"))
            .body(Body::empty())
            .unwrap();
        let resp = self.app.clone().oneshot(r).await.unwrap();
        let b = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&b).unwrap()
    }

    async fn waiting(&self) -> u64 {
        let s = self.status().await;
        let w = &s["scheduler"]["m"]["waiting"];
        ["interactive", "agent", "batch"]
            .iter()
            .map(|k| w[k].as_u64().unwrap_or(0))
            .sum()
    }

    /// Wait until the engine has seen `n` requests and the scheduler queue holds `q`.
    async fn settle(&self, n: usize, q: u64) {
        for _ in 0..200 {
            if self.arrivals().len() == n && self.waiting().await == q {
                // Give a wrongly admitted request a moment to show up.
                tokio::time::sleep(Duration::from_millis(30)).await;
                assert_eq!(self.arrivals().len(), n, "{:?}", self.arrivals());
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "expected {n} arrivals and {q} waiting, got {:?} and {}",
            self.arrivals(),
            self.waiting().await
        );
    }
}

#[tokio::test]
async fn interactive_starts_within_one_slot_turnover() {
    // No reserved slot: the strict-priority queue alone must give the guarantee.
    let e = env(cfg(2, 0)).await;
    let mut hs = Vec::new();
    for i in 1..=6 {
        hs.push(e.send("agent", &format!("a{i}")));
        e.settle(i.min(2), i.saturating_sub(2) as u64).await;
    }
    assert_eq!(e.arrivals(), ["a1", "a2"]);

    hs.push(e.send("chat", "i1"));
    e.settle(2, 5).await;

    // One slot turns over: the interactive request is next, ahead of four queued agents.
    e.engine.release.add_permits(1);
    e.settle(3, 4).await;
    assert_eq!(e.arrivals()[2], "i1");

    // Then the agents, in FIFO order.
    e.engine.release.add_permits(100);
    for h in hs {
        assert_eq!(h.await.unwrap(), StatusCode::OK);
    }
    assert_eq!(e.arrivals(), ["a1", "a2", "i1", "a3", "a4", "a5", "a6"]);

    let rows = e.rec.recent(20).unwrap();
    let i1 = rows.iter().find(|r| r["client"] == "chat").unwrap();
    assert_eq!(i1["priority"], "interactive");
    assert!(i1["queue_ms"].as_i64().unwrap() >= 0);
    assert!(
        rows.iter()
            .filter(|r| r["client"] == "agent")
            .all(|r| r["priority"] == "agent")
    );
}

#[tokio::test]
async fn reserved_slot_starts_interactive_immediately() {
    let e = env(cfg(2, 1)).await;
    let mut hs = vec![e.send("agent", "a1")];
    e.settle(1, 0).await;
    hs.push(e.send("agent", "a2"));
    e.settle(1, 1).await; // the second slot is reserved: a2 waits

    hs.push(e.send("admin", "i1")); // the admin token is interactive
    e.settle(2, 1).await;
    assert_eq!(e.arrivals(), ["a1", "i1"], "no release was needed");

    e.engine.release.add_permits(100);
    for h in hs {
        assert_eq!(h.await.unwrap(), StatusCode::OK);
    }
}

#[tokio::test]
async fn batch_yields_to_agent_and_agents_do_not_barge() {
    let e = env(cfg(1, 0)).await;
    let mut hs = vec![e.send("agent", "a1")];
    e.settle(1, 0).await;
    hs.push(e.send("batch", "b1"));
    e.settle(1, 1).await;
    hs.push(e.send("agent", "a2"));
    e.settle(1, 2).await;
    hs.push(e.send("agent", "a3"));
    e.settle(1, 3).await;
    e.engine.release.add_permits(100);
    for h in hs {
        assert_eq!(h.await.unwrap(), StatusCode::OK);
    }
    assert_eq!(e.arrivals(), ["a1", "a2", "a3", "b1"]);
}

#[tokio::test]
async fn queue_timeout_returns_503() {
    let mut c = cfg(1, 0);
    c.queue_timeout = Duration::from_millis(150);
    let e = env(c).await;
    let h1 = e.send("agent", "a1");
    e.settle(1, 0).await;
    let h2 = e.send("agent", "a2");
    assert_eq!(h2.await.unwrap(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(e.waiting().await, 0, "timed-out waiter is removed");
    e.engine.release.add_permits(100);
    assert_eq!(h1.await.unwrap(), StatusCode::OK);
    assert_eq!(e.arrivals(), ["a1"]);
}

#[tokio::test]
async fn shutdown_fails_queued_requests_but_not_running_ones() {
    let e = env(cfg(1, 0)).await;
    let running = e.send("agent", "a1");
    e.settle(1, 0).await;
    let queued = e.send("agent", "a2");
    e.settle(1, 1).await;

    e.scheduler.close();
    assert_eq!(queued.await.unwrap(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(e.send("chat", "late").await.unwrap(), StatusCode::SERVICE_UNAVAILABLE);
    e.engine.release.add_permits(100);
    assert_eq!(running.await.unwrap(), StatusCode::OK, "in-flight work drains");
    assert_eq!(e.arrivals(), ["a1"]);
}
