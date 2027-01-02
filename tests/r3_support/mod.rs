//! R3 local test doubles: contract-compatible FlowModus mock + OpenAI-compatible
//! loopback upstream mock + mock Tuck gateway (an UpstreamMock with tag). No
//! external network, no real keys; every hit is recorded.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

#[derive(Clone, Debug)]
pub struct ModelSpec {
    pub supplier_id: String,
    pub model_id: String,
    pub supplier_base_url: Option<String>,
    pub context_window: Option<u64>,
    pub max_output_tokens: Option<u64>,
}

impl ModelSpec {
    pub fn new(supplier: &str, model: &str, base_url: &str) -> Self {
        Self {
            supplier_id: supplier.into(),
            model_id: model.into(),
            supplier_base_url: Some(base_url.into()),
            context_window: Some(8192),
            max_output_tokens: Some(1024),
        }
    }
}

#[derive(Clone, Debug)]
pub struct RouteReply {
    pub supplier_id: String,
    pub model_id: String,
    pub endpoint_url: String,
    pub policy: String,
    pub group: Option<String>,
    pub reason: Option<String>,
    pub contract_digest: Option<String>,
}

impl RouteReply {
    pub fn new(supplier: &str, model: &str, endpoint_url: &str) -> Self {
        Self {
            supplier_id: supplier.into(),
            model_id: model.into(),
            endpoint_url: endpoint_url.into(),
            policy: "auto_text_pipeline".into(),
            group: None,
            reason: Some("mock route".into()),
            contract_digest: None,
        }
    }
    pub fn policy(mut self, policy: &str) -> Self {
        self.policy = policy.into();
        self
    }
    pub fn group(mut self, group: &str) -> Self {
        self.group = Some(group.into());
        self
    }
    pub fn digest(mut self, digest: &str) -> Self {
        self.contract_digest = Some(digest.into());
        self
    }
}

#[derive(Default)]
pub struct FlowState {
    pub registry_digest: String,
    pub models: Vec<ModelSpec>,
    pub route_replies: VecDeque<RouteReply>,
    pub fallback_route: Option<RouteReply>,
    pub route_error: Option<(u16, Value)>,
    pub contract_status: Option<u16>,
    pub route_requests: Vec<Value>,
    pub contract_calls: usize,
}

#[derive(Clone)]
pub struct FlowMock {
    pub base: String,
    pub state: Arc<Mutex<FlowState>>,
}

async fn contract_handler(State(st): State<Arc<Mutex<FlowState>>>) -> Response {
    let mut s = st.lock().unwrap();
    s.contract_calls += 1;
    if let Some(code) = s.contract_status {
        return (
            StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            "mock contract error",
        )
            .into_response();
    }
    let models: Vec<Value> = s
        .models
        .iter()
        .map(|m| {
            let mut obj = json!({
                "supplier_id": m.supplier_id,
                "model_id": m.model_id,
            });
            if let Some(u) = &m.supplier_base_url {
                obj["supplier_base_url"] = json!(u);
            }
            if m.context_window.is_some() || m.max_output_tokens.is_some() {
                obj["capabilities"] = json!({
                    "context_window": m.context_window,
                    "max_output_tokens": m.max_output_tokens,
                });
            }
            obj
        })
        .collect();
    Json(json!({"registry_digest": s.registry_digest, "models": models})).into_response()
}

async fn route_handler(
    State(st): State<Arc<Mutex<FlowState>>>,
    Json(body): Json<Value>,
) -> Response {
    let mut s = st.lock().unwrap();
    s.route_requests.push(body);
    if let Some((code, err)) = s.route_error.clone() {
        return (
            StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            Json(err),
        )
            .into_response();
    }
    let reply = s
        .route_replies
        .pop_front()
        .or_else(|| s.fallback_route.clone());
    let Some(reply) = reply else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": {"type": "no_route", "message": "mock has no route reply"}})),
        )
            .into_response();
    };
    let digest = reply
        .contract_digest
        .clone()
        .unwrap_or_else(|| s.registry_digest.clone());
    Json(json!({
        "contract_digest": digest,
        "supplier_id": reply.supplier_id,
        "model_id": reply.model_id,
        "endpoint_url": reply.endpoint_url,
        "policy": reply.policy,
        "group": reply.group,
        "reason": reply.reason,
    }))
    .into_response()
}

impl FlowMock {
    pub async fn start(models: Vec<ModelSpec>, registry_digest: &str) -> Self {
        let state = Arc::new(Mutex::new(FlowState {
            registry_digest: registry_digest.into(),
            models,
            ..Default::default()
        }));
        let router = Router::new()
            .route("/api/contract", get(contract_handler))
            .route("/api/route", post(route_handler))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self {
            base: format!("http://{addr}"),
            state,
        }
    }
    pub fn push_route(&self, reply: RouteReply) {
        self.state.lock().unwrap().route_replies.push_back(reply);
    }
    pub fn set_fallback_route(&self, reply: Option<RouteReply>) {
        self.state.lock().unwrap().fallback_route = reply;
    }
    pub fn set_route_error(&self, err: Option<(u16, Value)>) {
        self.state.lock().unwrap().route_error = err;
    }
    pub fn set_contract_status(&self, code: Option<u16>) {
        self.state.lock().unwrap().contract_status = code;
    }
    pub fn route_requests(&self) -> Vec<Value> {
        self.state.lock().unwrap().route_requests.clone()
    }
    pub fn route_calls(&self) -> usize {
        self.state.lock().unwrap().route_requests.len()
    }
    pub fn contract_calls(&self) -> usize {
        self.state.lock().unwrap().contract_calls
    }
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub path: String,
    pub authorization: Option<String>,
    pub route_tier: Option<String>,
    pub trace: Option<String>,
    pub body: Value,
}

#[derive(Default)]
pub struct UpstreamState {
    pub tag: String,
    pub hits: Vec<Hit>,
}

#[derive(Clone)]
pub struct UpstreamMock {
    pub base: String,
    pub root: String,
    pub state: Arc<Mutex<UpstreamState>>,
}

async fn upstream_handler(
    State(st): State<Arc<Mutex<UpstreamState>>>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let json_body = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let tag = {
        let mut s = st.lock().unwrap();
        s.hits.push(Hit {
            path: uri.path().to_string(),
            authorization: header("authorization"),
            route_tier: header("x-route-tier"),
            trace: header("x-tuck-trace"),
            body: json_body.clone(),
        });
        s.tag.clone()
    };
    let content = format!("R3-FAKE-REPLY-{tag}");
    if json_body.get("stream").and_then(Value::as_bool) == Some(true) {
        let chunk = json!({
            "id": format!("mock-{tag}"),
            "model": json_body.get("model").cloned().unwrap_or(Value::Null),
            "choices": [{"delta": {"content": content}}],
        });
        let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
        (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
            sse,
        )
            .into_response()
    } else {
        Json(json!({
            "id": format!("mock-{tag}"),
            "model": json_body.get("model").cloned().unwrap_or(Value::Null),
            "choices": [{"message": {"role": "assistant", "content": content}}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
        }))
        .into_response()
    }
}

impl UpstreamMock {
    pub async fn start(tag: &str) -> Self {
        let state = Arc::new(Mutex::new(UpstreamState {
            tag: tag.into(),
            hits: Vec::new(),
        }));
        let router = Router::new()
            .fallback(upstream_handler)
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self {
            base: format!("http://{addr}/v1"),
            root: format!("http://{addr}"),
            state,
        }
    }
    pub fn hits(&self) -> Vec<Hit> {
        self.state.lock().unwrap().hits.clone()
    }
    pub fn hit_count(&self) -> usize {
        self.state.lock().unwrap().hits.len()
    }
}

/// Allocate a loopback port then release it (real-process tests only).
pub fn free_loopback_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn make_temp_dir(tag: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("anaphase-r3-{tag}-{}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Plain path helper kept for long-lived evidence roots; work directories in
/// tests should use `temp_dir_guard` so cleanup also runs on assertion panics.
pub fn temp_dir(tag: &str) -> std::path::PathBuf {
    make_temp_dir(tag)
}

pub struct TempDir {
    path: std::path::PathBuf,
}

impl std::ops::Deref for TempDir {
    type Target = std::path::Path;
    fn deref(&self) -> &std::path::Path {
        &self.path
    }
}

impl AsRef<std::path::Path> for TempDir {
    fn as_ref(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub fn temp_dir_guard(tag: &str) -> TempDir {
    TempDir {
        path: make_temp_dir(tag),
    }
}
