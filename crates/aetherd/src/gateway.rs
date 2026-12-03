//! The gateway: the only port clients talk to.
//!
//! * Every request: Host allow-list (DNS rebinding), Origin allow-list, bearer token.
//!   The token is the admin token or a per-client token ([`crate::clients`]). Everything under
//!   `/v1/aether/` except `status` is admin-only.
//! * `/v1/*` passthrough to the engine with upstream status + headers preserved
//!   (never forces `text/event-stream`), engine key swapped in for the client token.
//! * Non-streaming responses get an `x-aether-warnings` header when the inspector finds a
//!   problem; every request becomes a flight-recorder row.

use crate::auth;
use crate::clients::{ClientError, ClientStore, Identity, Priority};
use crate::inspect::{Observed, SseInspector};
use crate::recorder::{Recorder, RequestRecord};
use crate::scheduler::{Permit, QueueError, Scheduler};
use crate::supervisor::EngineState;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post};
use axum::{Json, Router};
use futures::Stream;
use serde::Deserialize;
use serde_json::{Value, json};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

/// Request bodies are buffered (to read `model`/`stream` for the recorder). Long agent
/// contexts are a few MB; 256 MB leaves room for base64 images.
pub const MAX_REQUEST_BYTES: usize = 256 * 1024 * 1024;
/// Non-streaming responses are buffered to attach warning headers.
pub const MAX_BUFFERED_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

/// OpenAI / Anthropic compatible paths that are forwarded. Anything else under /v1 is 404,
/// so engine admin endpoints are never exposed by accident.
pub const PASSTHROUGH: &[&str] = &[
    "/v1/chat/completions",
    "/v1/completions",
    "/v1/responses",
    "/v1/messages",
    "/v1/messages/count_tokens",
    "/v1/embeddings",
    "/v1/rerank",
    "/v1/models",
];

/// Paths that occupy an engine slot and therefore go through the priority scheduler.
/// (`count_tokens` and `models` are cheap and bypass it.)
pub const SCHEDULED: &[&str] = &[
    "/v1/chat/completions",
    "/v1/completions",
    "/v1/responses",
    "/v1/messages",
    "/v1/embeddings",
    "/v1/rerank",
];

#[derive(Clone)]
pub enum Upstream {
    /// llama-server supervised by aetherd.
    Supervised {
        state: watch::Receiver<EngineState>,
        key: String,
    },
    /// Externally managed server (Llama App, oMLX, manual llama-server).
    Fixed { base_url: String, key: Option<String> },
}

impl Upstream {
    fn resolve(&self) -> Result<(String, Option<String>), Response> {
        match self {
            Upstream::Fixed { base_url, key } => Ok((base_url.clone(), key.clone())),
            Upstream::Supervised { state, key } => match &*state.borrow() {
                EngineState::Ready { base_url, .. } => Ok((base_url.clone(), Some(key.clone()))),
                EngineState::Starting { .. } => {
                    let mut r = api_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "engine_starting",
                        "llama-server is starting",
                    );
                    r.headers_mut()
                        .insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
                    Err(r)
                }
                EngineState::Failed { reason, .. } => Err(api_error(
                    StatusCode::BAD_GATEWAY,
                    "engine_failed",
                    &format!("llama-server unavailable: {reason}"),
                )),
                EngineState::Stopped => Err(api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "engine_stopped",
                    "llama-server is stopped",
                )),
            },
        }
    }

    /// The supervised router's pid (= its process group, F-23) once it is ready.
    fn engine_pid(&self) -> Option<u32> {
        match self {
            Upstream::Supervised { state, .. } => match &*state.borrow() {
                EngineState::Ready { pid, .. } => Some(*pid),
                _ => None,
            },
            Upstream::Fixed { .. } => None,
        }
    }

    pub fn status_json(&self) -> Value {
        match self {
            Upstream::Fixed { base_url, .. } => json!({"mode": "external", "base_url": base_url}),
            Upstream::Supervised { state, .. } => json!({"mode": "supervised", "engine": &*state.borrow()}),
        }
    }
}

pub struct AppInner {
    pub port: u16,
    /// Admin token (the `token` file).
    pub token: String,
    pub clients: ClientStore,
    /// Per-model priority admission (Phase 1 item 2).
    pub scheduler: Scheduler,
    pub upstream: Upstream,
    pub http: reqwest::Client,
    pub recorder: Recorder,
    pub logs: Option<crate::logring::LogRing>,
}

pub type AppState = Arc<AppInner>;

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(5))
        // No total timeout: long generations are legitimate. Upstream is loopback only.
        .no_proxy()
        .build()
        .expect("reqwest client")
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/v1/aether/status", get(status))
        .route("/v1/aether/requests", get(requests))
        .route("/v1/aether/logs", get(logs))
        .route("/v1/aether/clients", get(list_clients).post(create_client))
        .route("/v1/aether/clients/{name}", delete(revoke_client))
        .route("/v1/aether/models", get(list_models))
        .route("/v1/aether/models/sse", get(models_sse))
        .route("/v1/aether/models/{*rest}", post(model_action))
        .route("/v1/{*rest}", any(proxy))
        .fallback(|| async { api_error(StatusCode::NOT_FOUND, "not_found", "unknown route") })
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

pub fn api_error(status: StatusCode, kind: &str, msg: &str) -> Response {
    (status, Json(json!({"error": {"type": kind, "message": msg}}))).into_response()
}

/// Routes under `/v1/aether/` that any authenticated client may call. Everything else there is
/// admin-only.
const CLIENT_AETHER_ROUTES: &[&str] = &["/v1/aether/status"];

fn identify(s: &AppInner, headers: &HeaderMap) -> Option<Identity> {
    let t = auth::extract_token(headers)?;
    if auth::token_matches(t, &s.token) {
        return Some(Identity::Admin);
    }
    s.clients.authenticate(t).map(Identity::Client)
}

async fn guard(State(s): State<AppState>, mut req: Request, next: Next) -> Response {
    let h = req.headers();
    let host = h.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    if !auth::host_allowed(host, s.port) {
        return api_error(
            StatusCode::FORBIDDEN,
            "host_not_allowed",
            "Host header must be a loopback address for this port",
        );
    }
    if let Some(origin) = h.get(header::ORIGIN).and_then(|v| v.to_str().ok())
        && !auth::origin_allowed(origin, s.port)
    {
        return api_error(
            StatusCode::FORBIDDEN,
            "origin_not_allowed",
            "cross-origin requests are not allowed",
        );
    }
    let path = req.uri().path();
    if path == "/health" {
        return next.run(req).await;
    }
    let Some(id) = identify(&s, h) else {
        return api_error(StatusCode::UNAUTHORIZED, "unauthorized", "missing or invalid token");
    };
    if path.starts_with("/v1/aether/") && !CLIENT_AETHER_ROUTES.contains(&path) && !id.is_admin() {
        return api_error(StatusCode::FORBIDDEN, "forbidden", "this route needs the admin token");
    }
    req.extensions_mut().insert(id);
    next.run(req).await
}

async fn health() -> impl IntoResponse {
    Json(json!({"status": "ok"}))
}

async fn status(State(s): State<AppState>) -> impl IntoResponse {
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "upstream": s.upstream.status_json(),
        "scheduler": s.scheduler.stats(),
    }))
}

#[derive(Deserialize)]
struct LimitQ {
    limit: Option<u32>,
}

async fn requests(State(s): State<AppState>, Query(q): Query<LimitQ>) -> Response {
    let rec = s.recorder.clone();
    let limit = q.limit.unwrap_or(100);
    match tokio::task::spawn_blocking(move || rec.recent(limit)).await {
        Ok(Ok(rows)) => Json(json!({"data": rows})).into_response(),
        Ok(Err(e)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "recorder_error", &format!("{e:#}")),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "recorder_error", &e.to_string()),
    }
}

async fn logs(State(s): State<AppState>, Query(q): Query<LimitQ>) -> impl IntoResponse {
    let lines = s
        .logs
        .as_ref()
        .map(|l| l.tail(q.limit.unwrap_or(200).min(5000) as usize))
        .unwrap_or_default();
    Json(json!({"lines": lines}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateClientReq {
    name: String,
    priority: String,
}

fn client_error(e: ClientError) -> Response {
    match e {
        ClientError::Invalid(m) => api_error(StatusCode::BAD_REQUEST, "invalid_request", &m),
        ClientError::Conflict(m) => api_error(StatusCode::CONFLICT, "conflict", &m),
        ClientError::Internal(e) => {
            tracing::error!("client store: {e:#}");
            api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "client store error")
        }
    }
}

async fn list_clients(State(s): State<AppState>) -> impl IntoResponse {
    Json(json!({"data": s.clients.list()}))
}

/// Body is parsed by hand so every bad request is a 400 in our error shape (axum's `Json`
/// extractor would answer 415/422 in its own format).
async fn create_client(State(s): State<AppState>, body: Bytes) -> Response {
    let r: CreateClientReq = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                &format!("expected {{\"name\": …, \"priority\": \"interactive|agent|batch\"}}: {e}"),
            );
        }
    };
    let priority: Priority = match r.priority.parse() {
        Ok(p) => p,
        Err(e) => return client_error(e),
    };
    let store = s.clients.clone();
    match tokio::task::spawn_blocking(move || store.create(&r.name, priority)).await {
        Ok(Ok((c, token))) => (
            StatusCode::CREATED,
            Json(json!({
                "name": c.name,
                "priority": c.priority,
                "created_ms": c.created_ms,
                "token": token,
                "note": "store this token now; Aether keeps only its SHA-256 and cannot show it again",
            })),
        )
            .into_response(),
        Ok(Err(e)) => client_error(e),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", &e.to_string()),
    }
}

async fn revoke_client(State(s): State<AppState>, Path(name): Path<String>) -> Response {
    let store = s.clients.clone();
    match tokio::task::spawn_blocking(move || store.revoke(&name)).await {
        Ok(Ok(true)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(false)) => api_error(StatusCode::NOT_FOUND, "not_found", "no such client"),
        Ok(Err(e)) => client_error(e),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", &e.to_string()),
    }
}

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

fn copy_request_headers(src: &HeaderMap, dst: &mut HeaderMap) {
    for (k, v) in src {
        let n = k.as_str();
        if HOP_BY_HOP.contains(&n)
            || n == "host"
            || n == "authorization"
            || n == "x-api-key"
            || n == "content-length"
            || n == "origin"
        {
            continue;
        }
        dst.append(k.clone(), v.clone());
    }
}

fn copy_response_headers(src: &HeaderMap, dst: &mut HeaderMap, drop_length: bool) {
    for (k, v) in src {
        let n = k.as_str();
        if HOP_BY_HOP.contains(&n) || (drop_length && n == "content-length") {
            continue;
        }
        dst.append(k.clone(), v.clone());
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

struct ReqMeta {
    ts_ms: i64,
    started: Instant,
    method: String,
    path: String,
    model: Option<String>,
    stream: bool,
    client: String,
    priority: Option<Priority>,
    queue_ms: Option<i64>,
    /// The model's per-slot n_ctx as known when the request started.
    n_ctx: Option<i64>,
    /// Prompt fingerprint for `prompt_cache_miss` (chat, messages, responses).
    prefix: Option<crate::signals::PrefixKeys>,
    /// `/v1/responses` only: the request's `max_output_tokens` (F-42).
    max_output_tokens: Option<i64>,
}

impl ReqMeta {
    /// All warnings for a finished request: response-shape ones (success only), context
    /// signals, and `prompt_cache_miss` (success only; updates the cache history).
    fn warnings(
        &self,
        rec: &Recorder,
        status: u16,
        o: &Observed,
        is_stream: bool,
        completed: bool,
    ) -> Vec<&'static str> {
        let ok = (200..300).contains(&status);
        let mut w = if ok { o.warnings(is_stream, completed) } else { vec![] };
        w.extend(o.context_warnings(self.n_ctx));
        if ok
            && let (Some(keys), Some(model)) = (&self.prefix, &self.model)
            && rec.cache().check(
                &self.client,
                model,
                keys,
                o.prompt_tokens,
                o.cached_tokens,
                Instant::now(),
            )
        {
            w.push("prompt_cache_miss");
        }
        w
    }
}

fn make_record(
    m: &ReqMeta,
    status: u16,
    o: &Observed,
    ttft_ms: Option<i64>,
    completed: bool,
    warnings: Vec<&'static str>,
) -> RequestRecord {
    RequestRecord {
        ts_ms: m.ts_ms,
        client: m.client.clone(),
        method: m.method.clone(),
        path: m.path.clone(),
        model: m.model.clone(),
        stream: m.stream,
        status,
        prompt_tokens: o.prompt_tokens,
        completion_tokens: o.completion_tokens,
        cached_tokens: o.cached_tokens,
        finish_reason: o.finish_reason.clone(),
        tool_calls: o.tool_calls,
        tool_calls_valid: o.tool_calls_valid(),
        ttft_ms,
        total_ms: m.started.elapsed().as_millis() as i64,
        decode_tps: o.decode_tps,
        completed,
        warnings: warnings.into_iter().map(String::from).collect(),
        priority: m.priority.map(|p| p.as_str().to_string()),
        queue_ms: m.queue_ms,
        n_ctx: o.n_ctx(m.n_ctx),
    }
}

async fn proxy(State(s): State<AppState>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    if !PASSTHROUGH.contains(&path.as_str()) {
        return api_error(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("{path} is not proxied by Aether"),
        );
    }
    let (base, key) = match s.upstream.resolve() {
        Ok(v) => v,
        Err(r) => return r,
    };
    let method = req.method().clone();
    let path_q = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or(path.clone());
    let headers = req.headers().clone();
    let identity = req.extensions().get::<Identity>().cloned();
    let client = identity.as_ref().map(|i| i.name().to_string()).unwrap_or_default();
    let mut body = match axum::body::to_bytes(req.into_body(), MAX_REQUEST_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return api_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "request body too large",
            );
        }
    };
    let mut adapter: Option<crate::adapters::ResponsesAdapter> = None;
    let (model, wants_stream, prefix, max_output_tokens) = if method == Method::POST {
        match serde_json::from_slice::<Value>(&body) {
            Ok(mut v) => {
                let fields = (
                    v.get("model").and_then(Value::as_str).map(String::from),
                    v.get("stream").and_then(Value::as_bool).unwrap_or(false),
                    crate::signals::PrefixKeys::from_request(&path, &v),
                    (path == "/v1/responses")
                        .then(|| v.get("max_output_tokens").and_then(Value::as_i64))
                        .flatten(),
                );
                // Engine gaps for Codex (F-17, F-41): the body is re-sent only if it changed.
                if path == "/v1/responses" {
                    let a = crate::adapters::adapt_responses_request(&mut v);
                    if a.changed
                        && let Ok(b) = serde_json::to_vec(&v)
                    {
                        body = Bytes::from(b);
                        adapter = a.responses;
                    }
                }
                fields
            }
            Err(_) => (None, false, None, None),
        }
    } else {
        (None, false, None, None)
    };
    let n_ctx = model.as_deref().and_then(|m| s.scheduler.n_ctx(m)).map(i64::from);
    let mut meta = ReqMeta {
        ts_ms: now_ms(),
        started: Instant::now(),
        method: method.to_string(),
        path: path.clone(),
        model,
        stream: wants_stream,
        client,
        priority: None,
        queue_ms: None,
        n_ctx,
        prefix,
        max_output_tokens,
    };

    // Priority admission: wait for a slot on this model before touching the engine.
    let mut permit: Option<Permit> = None;
    if method == Method::POST
        && SCHEDULED.contains(&path.as_str())
        && let (Some(model), Some(id)) = (meta.model.clone(), identity.as_ref())
    {
        let p = id.priority();
        meta.priority = Some(p);
        let t0 = Instant::now();
        let got = s.scheduler.acquire(&model, p).await;
        meta.queue_ms = Some(t0.elapsed().as_millis() as i64);
        match got {
            Ok(g) => permit = Some(g),
            Err(e) => {
                s.recorder
                    .record(make_record(&meta, 503, &Observed::default(), None, false, vec![]));
                let (kind, msg) = match e {
                    QueueError::Timeout => (
                        "queue_timeout",
                        format!("no free slot for model {model:?} within the queue timeout"),
                    ),
                    QueueError::Closed => ("shutting_down", "Aether is shutting down".to_string()),
                };
                let mut r = api_error(StatusCode::SERVICE_UNAVAILABLE, kind, &msg);
                r.headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
                return r;
            }
        }
    }

    let mut up_headers = HeaderMap::new();
    copy_request_headers(&headers, &mut up_headers);
    if let Some(k) = &key
        && let Ok(v) = HeaderValue::from_str(&format!("Bearer {k}"))
    {
        up_headers.insert(header::AUTHORIZATION, v);
    }
    let upstream = s
        .http
        .request(method, format!("{base}{path_q}"))
        .headers(up_headers)
        .body(body)
        .send()
        .await;
    let resp = match upstream {
        Ok(r) => r,
        Err(e) => {
            let o = Observed::default();
            s.recorder.record(make_record(&meta, 502, &o, None, false, vec![]));
            return api_error(StatusCode::BAD_GATEWAY, "upstream_unreachable", &e.to_string());
        }
    };
    let status = resp.status();
    if status.is_success()
        && permit.is_some()
        && let Some(model) = meta.model.clone()
        && s.scheduler.wants_discovery(&model)
    {
        tokio::spawn(discover_slots(
            s.http.clone(),
            base.clone(),
            key.clone(),
            model,
            s.scheduler.clone(),
        ));
    }
    let is_sse = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|c| c.starts_with("text/event-stream"));

    if is_sse {
        let mut out = Response::builder().status(status);
        copy_response_headers(resp.headers(), out.headers_mut().expect("builder"), true);
        let stream = RecordingStream {
            inner: Box::pin(resp.bytes_stream()),
            rewriter: adapter.as_ref().filter(|_| status.is_success()).map(|a| a.sse()),
            ended: false,
            sse: SseInspector::default(),
            meta,
            status: status.as_u16(),
            ttft_ms: None,
            completed: false,
            recorder: s.recorder.clone(),
            done: false,
            permit,
        };
        return out
            .body(Body::from_stream(stream))
            .unwrap_or_else(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "response build failed"));
    }

    // Non-streaming: buffer (bounded), inspect, add warnings header, record.
    let up_headers = resp.headers().clone();
    let mut bytes = match read_bounded(resp, MAX_BUFFERED_RESPONSE_BYTES).await {
        Ok(b) => b,
        Err(e) => {
            s.recorder
                .record(make_record(&meta, 502, &Observed::default(), None, false, vec![]));
            return api_error(StatusCode::BAD_GATEWAY, "upstream_body_error", &e);
        }
    };
    let mut o = Observed::default();
    if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
        o.observe(&v);
    }
    o.apply_output_limit(meta.max_output_tokens);
    // The recorder saw the engine's answer; the client gets the adapted one (F-17).
    if status.is_success()
        && let Some(a) = &adapter
        && let Ok(mut v) = serde_json::from_slice::<Value>(&bytes)
        && a.rewrite_response(&mut v)
        && let Ok(b) = serde_json::to_vec(&v)
    {
        bytes = Bytes::from(b);
    }
    if let (Some((_, n)), Some(model)) = (o.context_overflow, &meta.model)
        && let Ok(n) = u32::try_from(n)
    {
        s.scheduler.set_n_ctx(model, n); // the engine just told us
    }
    let warnings = meta.warnings(&s.recorder, status.as_u16(), &o, false, true);
    let mut out = Response::builder().status(status);
    let h = out.headers_mut().expect("builder");
    copy_response_headers(&up_headers, h, true);
    // Error bodies pass through untouched; their signals are only recorded.
    if status.is_success()
        && !warnings.is_empty()
        && let Ok(v) = HeaderValue::from_str(&warnings.join(","))
    {
        h.insert(HeaderName::from_static("x-aether-warnings"), v);
    }
    s.recorder
        .record(make_record(&meta, status.as_u16(), &o, None, true, warnings));
    out.body(Body::from(bytes))
        .unwrap_or_else(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "response build failed"))
}

/// Ask the router how many slots `model` has, but only if `/models` says it is already loaded:
/// `/slots?model=` autoloads an unloaded model (F-25). Failures are silent; the default stays.
async fn discover_slots(http: reqwest::Client, base: String, key: Option<String>, model: String, sched: Scheduler) {
    let get = |url: String| {
        let mut r = http.get(url).timeout(std::time::Duration::from_secs(5));
        if let Some(k) = &key {
            r = r.bearer_auth(k);
        }
        r.send()
    };
    let Ok(r) = get(format!("{base}/models")).await else {
        return;
    };
    let Ok(v) = r.json::<Value>().await else { return };
    let entry = v["data"].as_array().and_then(|d| {
        d.iter()
            .find(|m| m["id"] == model.as_str() && m["status"]["value"] == "loaded")
    });
    let Some(entry) = entry else { return };
    // Per-slot context (F-38): what a single request can use.
    if let Some(n) = entry["meta"]["n_ctx"].as_u64().and_then(|n| u32::try_from(n).ok()) {
        sched.set_n_ctx(&model, n);
    }
    let mut url = reqwest::Url::parse(&format!("{base}/slots")).ok();
    if let Some(u) = url.as_mut() {
        u.query_pairs_mut().append_pair("model", &model);
    }
    let Some(url) = url else { return };
    let Ok(r) = get(url.to_string()).await else { return };
    if !r.status().is_success() {
        return;
    }
    if let Ok(Value::Array(slots)) = r.json::<Value>().await
        && !slots.is_empty()
    {
        tracing::info!(model, slots = slots.len(), "discovered engine slot count");
        sched.set_capacity(&model, slots.len() as u32);
    }
}

async fn read_bounded(resp: reqwest::Response, max: usize) -> Result<Bytes, String> {
    use futures::StreamExt;
    let mut s = resp.bytes_stream();
    let mut buf = bytes::BytesMut::new();
    while let Some(c) = s.next().await {
        let c = c.map_err(|e| e.to_string())?;
        if buf.len() + c.len() > max {
            return Err(format!("upstream response exceeded {max} bytes"));
        }
        buf.extend_from_slice(&c);
    }
    Ok(buf.freeze())
}

type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>;

/// Passes bytes through untouched while feeding an SSE inspector; records on end OR drop
/// (client disconnect), so aborted streams are visible in the recorder.
struct RecordingStream {
    inner: ByteStream,
    /// Rewrites the answer for the client after the recorder has seen it (adapters.rs).
    rewriter: Option<crate::adapters::SseRewriter>,
    /// The upstream stream has ended; it is not polled again.
    ended: bool,
    sse: SseInspector,
    meta: ReqMeta,
    status: u16,
    ttft_ms: Option<i64>,
    completed: bool,
    recorder: Recorder,
    done: bool,
    /// Engine slot held for the whole stream; freed when the stream ends or is dropped.
    permit: Option<Permit>,
}

impl RecordingStream {
    fn finish(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        self.permit = None;
        self.sse.obs.apply_output_limit(self.meta.max_output_tokens);
        let w = self
            .meta
            .warnings(&self.recorder, self.status, &self.sse.obs, true, self.completed);
        let rec = make_record(&self.meta, self.status, &self.sse.obs, self.ttft_ms, self.completed, w);
        self.recorder.record(rec);
    }
}

impl Stream for RecordingStream {
    type Item = Result<Bytes, reqwest::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        loop {
            if this.ended {
                return Poll::Ready(None);
            }
            match this.inner.as_mut().poll_next(cx) {
                Poll::Ready(Some(Ok(chunk))) => {
                    if this.ttft_ms.is_none() && !chunk.is_empty() {
                        this.ttft_ms = Some(this.meta.started.elapsed().as_millis() as i64);
                    }
                    this.sse.feed(&chunk);
                    let Some(rw) = this.rewriter.as_mut() else {
                        return Poll::Ready(Some(Ok(chunk)));
                    };
                    let out = rw.push(&chunk);
                    if !out.is_empty() {
                        return Poll::Ready(Some(Ok(out)));
                    } // else: the event is not complete yet (or was dropped); read on
                }
                Poll::Ready(Some(Err(e))) => {
                    this.finish();
                    return Poll::Ready(Some(Err(e)));
                }
                Poll::Ready(None) => {
                    this.ended = true;
                    this.completed = true;
                    this.finish();
                    let rest = this.rewriter.as_mut().map(|rw| rw.finish()).unwrap_or_default();
                    return Poll::Ready((!rest.is_empty()).then_some(Ok(rest)));
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

impl Drop for RecordingStream {
    fn drop(&mut self) {
        self.finish();
    }
}

// ---- Router control API (Phase 1 item 3, admin only via `guard`) ----------------------------

/// Call a router endpoint with the engine key. Connection errors become 502.
async fn router_call(
    s: &AppInner,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> Result<reqwest::Response, Response> {
    let (base, key) = s.upstream.resolve()?;
    let mut r = s.http.request(method, format!("{base}{path}"));
    if let Some(k) = &key {
        r = r.bearer_auth(k);
    }
    if let Some(b) = &body {
        r = r.json(b);
    }
    r.send().await.map_err(|e| {
        api_error(
            StatusCode::BAD_GATEWAY,
            "upstream_unreachable",
            &format!("router {path}: {e}"),
        )
    })
}

/// Pass a buffered router response through: status, headers and body unchanged.
async fn passthrough(r: reqwest::Response) -> Response {
    let status = StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let headers = r.headers().clone();
    match r.bytes().await {
        Ok(b) => {
            let mut out = Response::builder().status(status);
            copy_response_headers(&headers, out.headers_mut().expect("builder"), true);
            out.body(Body::from(b))
                .unwrap_or_else(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "response build failed"))
        }
        Err(e) => api_error(StatusCode::BAD_GATEWAY, "upstream_error", &e.to_string()),
    }
}

/// `GET /v1/aether/models`: the router's `/models` (F-10), each entry with
/// `aether.process` = `{pid, rss_bytes, footprint_bytes}` of its child when loaded, plus
/// `engine` = the router process itself. Memory is only known for a supervised engine.
async fn list_models(State(s): State<AppState>) -> Response {
    let r = match router_call(&s, reqwest::Method::GET, "/models", None).await {
        Ok(r) => r,
        Err(e) => return e,
    };
    if !r.status().is_success() {
        return passthrough(r).await;
    }
    let mut v: Value = match r.json().await {
        Ok(v) => v,
        Err(e) => {
            return api_error(
                StatusCode::BAD_GATEWAY,
                "upstream_error",
                &format!("router /models: {e}"),
            );
        }
    };
    let procs = match s.upstream.engine_pid() {
        Some(pid) => crate::procmem::sample(pid).await,
        None => Vec::new(),
    };
    let engine = s
        .upstream
        .engine_pid()
        .and_then(|pid| procs.iter().find(|p| p.pid == pid))
        .map(|p| json!(p))
        .unwrap_or(Value::Null);
    if let Some(data) = v.get_mut("data").and_then(Value::as_array_mut) {
        for m in data {
            let port = m["status"]["args"].as_array().and_then(|a| {
                let args: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
                crate::procmem::port_in(&args)
            });
            let process = port
                .and_then(|port| {
                    procs
                        .iter()
                        .find(|p| p.port == Some(port) && Some(p.pid) != s.upstream.engine_pid())
                })
                .map(|p| json!(p))
                .unwrap_or(Value::Null);
            if let Some(o) = m.as_object_mut() {
                o.insert("aether".into(), json!({ "process": process }));
            }
        }
    }
    if let Some(o) = v.as_object_mut() {
        o.insert("engine".into(), engine);
    }
    Json(v).into_response()
}

/// `POST /v1/aether/models/{id}/load|unload` → router `POST /models/load|unload {"model": id}`.
/// The id may contain `/` and `:` (cache ids like `org/repo:Q8_0`), raw or percent-encoded.
async fn model_action(State(s): State<AppState>, Path(rest): Path<String>) -> Response {
    let Some((id, action)) = rest.rsplit_once('/') else {
        return api_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "use /v1/aether/models/{id}/load or /unload",
        );
    };
    if !matches!(action, "load" | "unload") {
        return api_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "use /v1/aether/models/{id}/load or /unload",
        );
    }
    let id = id.trim_start_matches('/');
    if id.is_empty() {
        return api_error(StatusCode::BAD_REQUEST, "invalid_request", "model id is empty");
    }
    match router_call(
        &s,
        reqwest::Method::POST,
        &format!("/models/{action}"),
        Some(json!({"model": id})),
    )
    .await
    {
        Ok(r) => passthrough(r).await,
        Err(e) => e,
    }
}

/// `GET /v1/aether/models/sse`: the router's model event stream (F-36), relayed chunk by chunk.
/// It ends when the router closes it or when the daemon starts shutting down.
async fn models_sse(State(s): State<AppState>) -> Response {
    let r = match router_call(&s, reqwest::Method::GET, "/models/sse", None).await {
        Ok(r) => r,
        Err(e) => return e,
    };
    if !r.status().is_success() {
        return passthrough(r).await;
    }
    let status = StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::OK);
    let headers = r.headers().clone();
    let sched = s.scheduler.clone();
    use futures::StreamExt;
    let stream = r.bytes_stream().take_until(async move { sched.closed().await });
    let mut out = Response::builder().status(status);
    copy_response_headers(&headers, out.headers_mut().expect("builder"), true);
    out.body(Body::from_stream(stream))
        .unwrap_or_else(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "response build failed"))
}
