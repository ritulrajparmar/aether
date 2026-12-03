//! Phase 2 conformance, F-42: `/v1/responses` that runs into `max_output_tokens` reports
//! `status: "completed"` with no `incomplete_details`, so the cut looks like success. The
//! recorder compares `usage.output_tokens` with the request's `max_output_tokens` and records
//! `finish_reason: "max_output_tokens"` plus the warning `truncated_as_completed`. Payloads are
//! the captured b12774 responses in `docs/facts/raw-20261203-conformance/`.

use aetherd::clients::ClientStore;
use aetherd::gateway::{self, AppInner, Upstream};
use aetherd::inspect::{Observed, SseInspector};
use aetherd::recorder::Recorder;
use aetherd::scheduler::{Scheduler, SchedulerConfig};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

fn raw(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/facts/raw-20261203-conformance")
        .join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn nostream() -> Observed {
    let mut o = Observed::default();
    o.observe(&serde_json::from_str(&raw("resp-lengthcut-nostream.resp.txt")).unwrap());
    o
}

fn stream() -> Observed {
    let mut s = SseInspector::default();
    s.feed(raw("resp-lengthcut.resp.txt").as_bytes());
    s.obs
}

#[test]
fn engine_reports_the_cut_as_completed() {
    // The evidence itself: 40 of 40 tokens, status completed.
    for o in [nostream(), stream()] {
        assert_eq!(o.completion_tokens, Some(40));
        assert_eq!(o.finish_reason.as_deref(), Some("stop"));
        assert!(o.finished);
    }
}

#[test]
fn recorder_detects_a_cut_reported_as_completed() {
    for mut o in [nostream(), stream()] {
        o.apply_output_limit(Some(40));
        assert_eq!(o.finish_reason.as_deref(), Some("max_output_tokens"));
        assert!(o.hit_length_limit());
        assert!(o.warnings(false, true).contains(&"truncated_as_completed"));
    }
    // Below the limit, or no limit: a real stop.
    for limit in [Some(41), None] {
        let mut o = nostream();
        o.apply_output_limit(limit);
        assert_eq!(o.finish_reason.as_deref(), Some("stop"), "{limit:?}");
        assert!(o.warnings(false, true).is_empty(), "{limit:?}");
    }
    // An engine that does report `incomplete` keeps its own reason, without the warning.
    let mut o = Observed::default();
    o.observe(&json!({"object":"response","status":"incomplete",
        "incomplete_details":{"reason":"max_output_tokens"},"output":[],
        "usage":{"input_tokens":5,"output_tokens":40}}));
    o.apply_output_limit(Some(40));
    assert_eq!(o.finish_reason.as_deref(), Some("max_output_tokens"));
    assert!(!o.warnings(false, true).contains(&"truncated_as_completed"));
}

// ---- Through the gateway --------------------------------------------------------------------

const ADMIN: &str = "aether-test-admin-token-0123456789abcdef0123456789abcdef";
const PORT: u16 = 47615;

/// Answers `/v1/responses` with the captured cut response, streamed or not.
async fn engine() -> String {
    let app = Router::new().route(
        "/v1/responses",
        post(|Json(b): Json<Value>| async move {
            if b["stream"] == true {
                ([("content-type", "text/event-stream")], raw("resp-lengthcut.resp.txt")).into_response()
            } else {
                (
                    [("content-type", "application/json")],
                    raw("resp-lengthcut-nostream.resp.txt"),
                )
                    .into_response()
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn gateway_records_the_cut() {
    let dir = tempfile::tempdir().unwrap();
    let rec = Recorder::start(dir.path().join("aether.db"), 1000).unwrap();
    let app = gateway::router(Arc::new(AppInner {
        port: PORT,
        token: ADMIN.into(),
        clients: ClientStore::open(&dir.path().join("clients.db")).unwrap(),
        scheduler: Scheduler::new(SchedulerConfig::default()),
        upstream: Upstream::Fixed {
            base_url: engine().await,
            key: None,
        },
        http: gateway::http_client(),
        recorder: rec.clone(),
        logs: None,
    }));
    let cases = [
        (false, Some(40), "max_output_tokens", true),
        (true, Some(40), "max_output_tokens", true),
        (false, Some(500), "stop", false),
        (true, None, "stop", false),
    ];
    for (i, (stream, limit, _, want_warning)) in cases.iter().enumerate() {
        let mut body = json!({"model":"m","stream":stream,"input":"hi"});
        if let Some(l) = limit {
            body["max_output_tokens"] = json!(l);
        }
        let r = Request::builder()
            .method("POST")
            .uri("/v1/responses")
            .header("host", format!("127.0.0.1:{PORT}"))
            .header("authorization", format!("Bearer {ADMIN}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(r).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        if !stream {
            let h = resp
                .headers()
                .get("x-aether-warnings")
                .map(|v| v.to_str().unwrap().to_string())
                .unwrap_or_default();
            assert_eq!(h.contains("truncated_as_completed"), *want_warning, "case {i}: {h:?}");
        }
        axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    }
    let mut rows = Vec::new();
    for _ in 0..100 {
        rows = rec.recent(10).unwrap();
        if rows.len() == cases.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let rows: Vec<Value> = rows.iter().rev().map(|r| serde_json::to_value(r).unwrap()).collect();
    assert_eq!(rows.len(), cases.len());
    for (r, (stream, _, finish, want_warning)) in rows.iter().zip(cases) {
        assert_eq!(r["stream"], stream);
        assert_eq!(r["finish_reason"], finish, "{r}");
        let warned = r["warnings"]
            .as_array()
            .unwrap()
            .contains(&json!("truncated_as_completed"));
        assert_eq!(warned, want_warning, "{r}");
    }
}
