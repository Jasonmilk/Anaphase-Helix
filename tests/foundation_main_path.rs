//! Foundation 2 main-path proof: the real `anaphase` binary is spawned with
//! `--runtime foundation`; its HTTP `POST /v1/chat` handler runs the kernel
//! runtime against local contract-compatible services (gRPC Mind/Tentacle,
//! FlowModus contract/route, Tuck `/v1/security/gate`, safety-audit fixture,
//! scripted model upstream). Synthetic credentials only; no paid API key.

mod common;

use anaphase::adapters::http_reasoning::HttpReasoningAdapter;
use anaphase::adapters::mind::GrpcMindAdapter;
use anaphase::adapters::security_gate::HttpSecurityGate;
use anaphase::adapters::tentacle::GrpcTentacleAdapter;
use anaphase::config::AnaphaseConfig;
use anaphase::helix_mind_api::helix_mind_server::{HelixMind, HelixMindServer};
use anaphase::helix_mind_api::{
    AdvancedQueryRequest, CognitiveMode, ForgetRequest, ForgetResponse, HelixConsolidateRequest,
    HelixConsolidateResult, HelixCraftRequest, HelixCraftResult, HelixQueryRequest,
    HelixQueryResult, Node, QueryKeywordsRequest, QueryKeywordsResponse, QueryRequest,
    QueryResponse, RememberRequest, RememberResponse,
};
use anaphase::hitl::{ApprovalOutcome, HITLApprover};
use anaphase::kernel::{JobStatus, Kernel, SessionJournal};
use anaphase::ledger::Clock;
use anaphase::model_preference::{save, ModelPreference};
use anaphase::runtime::{
    inspect_period, ControlChain, FoundationRuntime, TaskRequest, TentacleAction,
};
use anaphase::security::GateVerdict;
use anaphase::session_events::{try_allocate_period_id, SessionEventStream, EventType};
use anaphase::trace::Redaction;
use common::{spawn_mock_tentacle, MockTentacle};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status};

struct TempDir(PathBuf);

impl std::ops::Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_dir(name: &str) -> TempDir {
    let dir = std::env::temp_dir().join(format!("anaphase-mainpath-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    TempDir(dir)
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

// ---------- Mock Mind (gRPC) ----------

fn node() -> Node {
    Node {
        id: "n1".into(),
        node_type: "L3".into(),
        content_json: "context: seven plus seven is fourteen".into(),
        heat: 0.5,
        is_hypothetical: false,
        is_recessive: false,
        sensitivity: "private".into(),
        generation: 1,
        created_at: None,
        last_accessed_at: None,
        access_count: 0,
        initial_impact: 0.0,
        corrected_by: "".into(),
        notes: "".into(),
        derived_from: vec![],
        phase_state: "liquid".into(),
        subject_dependency: "low".into(),
        concentration: "medium".into(),
        tension: 0.0,
        abstract_provenance: String::new(),
    }
}

#[derive(Default)]
struct MockMind {
    queries: Arc<Mutex<Vec<String>>>,
}

fn unused<T>() -> Result<Response<T>, Status> {
    Err(Status::unimplemented("not used by foundation main-path test"))
}

#[tonic::async_trait]
impl HelixMind for MockMind {
    async fn helix_query(&self, request: Request<HelixQueryRequest>) -> Result<Response<HelixQueryResult>, Status> {
        let req = request.into_inner();
        self.queries.lock().unwrap().push(req.query.clone());
        Ok(Response::new(HelixQueryResult {
            effective_mode: CognitiveMode::Skilled as i32,
            mode_negotiation: "mock: deterministic test double".into(),
            nodes: vec![node()],
            edges: vec![],
            trace_id: "mock-mind-trace".into(),
            latency_ms: 1,
            tokens_consumed: 0,
            is_partial: false,
            exhaustion_reason: "".into(),
            impasse_level: 0,
            stages_attempted: 1,
            suggested_actions: vec![],
            activation_vector: vec![],
            traceparent: req.traceparent,
        }))
    }
    async fn query_keywords(&self, _: Request<QueryKeywordsRequest>) -> Result<Response<QueryKeywordsResponse>, Status> {
        Ok(Response::new(QueryKeywordsResponse { keywords: vec!["seven".into()] }))
    }
    async fn remember(&self, _: Request<RememberRequest>) -> Result<Response<RememberResponse>, Status> { unused() }
    async fn query(&self, _: Request<QueryRequest>) -> Result<Response<QueryResponse>, Status> { unused() }
    async fn advanced_query(&self, _: Request<AdvancedQueryRequest>) -> Result<Response<QueryResponse>, Status> { unused() }
    async fn forget(&self, _: Request<ForgetRequest>) -> Result<Response<ForgetResponse>, Status> { unused() }
    async fn helix_consolidate(&self, _: Request<HelixConsolidateRequest>) -> Result<Response<HelixConsolidateResult>, Status> { unused() }
    async fn ana_wakeup(&self, _: Request<anaphase::helix_mind_api::AnaWakeupRequest>) -> Result<Response<anaphase::helix_mind_api::AnaWakeupResult>, Status> { unused() }
    async fn ana_wakeup_ack(&self, _: Request<anaphase::helix_mind_api::AnaWakeupAckRequest>) -> Result<Response<anaphase::helix_mind_api::AnaWakeupAckResult>, Status> { unused() }
    async fn federated_dag_share(&self, _: Request<anaphase::helix_mind_api::FederatedDagShareRequest>) -> Result<Response<anaphase::helix_mind_api::FederatedDagShareResponse>, Status> { unused() }
    async fn trigger_reincarnation(&self, _: Request<anaphase::helix_mind_api::TriggerReincarnationRequest>) -> Result<Response<anaphase::helix_mind_api::TriggerReincarnationResponse>, Status> { unused() }
    async fn reload_gene_lock(&self, _: Request<anaphase::helix_mind_api::ReloadGeneLockRequest>) -> Result<Response<anaphase::helix_mind_api::ReloadGeneLockResponse>, Status> { unused() }
    async fn sync_human_view(&self, _: Request<anaphase::helix_mind_api::SyncHumanViewRequest>) -> Result<Response<anaphase::helix_mind_api::SyncHumanViewResponse>, Status> { unused() }
    async fn helix_craft(&self, _: Request<HelixCraftRequest>) -> Result<Response<HelixCraftResult>, Status> { unused() }
    async fn assemble_context(&self, _: Request<anaphase::helix_mind_api::AssembleContextRequest>) -> Result<Response<anaphase::helix_mind_api::AssembleContextResult>, Status> { unused() }
    async fn need_arbitration(&self, _: Request<anaphase::helix_mind_api::ArbitrationRequest>) -> Result<Response<anaphase::helix_mind_api::ArbitrationResult>, Status> { unused() }
    async fn lodestone_list(&self, _: Request<anaphase::helix_mind_api::LodestoneListRequest>) -> Result<Response<anaphase::helix_mind_api::LodestoneListResult>, Status> { unused() }
    async fn lodestone_read(&self, _: Request<anaphase::helix_mind_api::LodestoneReadRequest>) -> Result<Response<anaphase::helix_mind_api::LodestoneReadResult>, Status> { unused() }
    async fn lodestone_apply(&self, _: Request<anaphase::helix_mind_api::LodestoneApplyRequest>) -> Result<Response<anaphase::helix_mind_api::LodestoneApplyResult>, Status> { unused() }
    async fn conversation_append(&self, _: Request<anaphase::helix_mind_api::ConversationAppendRequest>) -> Result<Response<anaphase::helix_mind_api::ConversationAppendResult>, Status> { unused() }
    async fn conversation_tail(&self, _: Request<anaphase::helix_mind_api::ConversationTailRequest>) -> Result<Response<anaphase::helix_mind_api::ConversationTailResult>, Status> { unused() }
    async fn conversation_card(&self, _: Request<anaphase::helix_mind_api::ConversationCardRequest>) -> Result<Response<anaphase::helix_mind_api::ConversationCardResult>, Status> { unused() }
    async fn l2_claim_list(&self, _: Request<anaphase::helix_mind_api::L2ClaimListRequest>) -> Result<Response<anaphase::helix_mind_api::L2ClaimListResult>, Status> { unused() }
    async fn l2_claim_get(&self, _: Request<anaphase::helix_mind_api::L2ClaimGetRequest>) -> Result<Response<anaphase::helix_mind_api::L2ClaimGetResult>, Status> { unused() }
    async fn l2_verify_derivation(&self, _: Request<anaphase::helix_mind_api::L2VerifyDerivationRequest>) -> Result<Response<anaphase::helix_mind_api::L2VerifyDerivationResult>, Status> { unused() }
    async fn l2_admit_derivation(&self, _: Request<anaphase::helix_mind_api::L2AdmitDerivationRequest>) -> Result<Response<anaphase::helix_mind_api::L2AdmitDerivationResult>, Status> { unused() }
}

async fn spawn_mock_mind() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let queries = Arc::new(Mutex::new(Vec::new()));
    let svc = HelixMindServer::new(MockMind { queries: queries.clone() });
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = tonic::transport::Server::builder()
            .add_service(svc)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async { let _ = rx.await; })
            .await;
    });
    std::mem::forget(tx);
    (format!("http://{addr}"), queries)
}

// ---------- Minimal HTTP/1.1 contract server ----------

#[derive(Clone, Debug)]
struct HttpReq {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

impl HttpReq {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_ascii_lowercase()).map(String::as_str)
    }
}

fn parse_http(buf: &[u8]) -> Option<HttpReq> {
    let text = std::str::from_utf8(buf).ok()?;
    let pos = text.find("\r\n\r\n")?;
    let head = &text[..pos];
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split_whitespace();
    let method = first.next()?.to_string();
    let path = first.next()?.to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let start = pos + 4;
    if buf.len() < start + len {
        return None;
    }
    let body = String::from_utf8_lossy(&buf[start..start + len]).to_string();
    Some(HttpReq { method, path, headers, body })
}

type Handler = Arc<dyn Fn(&HttpReq) -> (u16, String) + Send + Sync>;

async fn serve_conn(mut stream: TcpStream, handler: Handler, requests: Arc<Mutex<Vec<HttpReq>>>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let n = match stream.read(&mut tmp).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        buf.extend_from_slice(&tmp[..n]);
        if let Some(req) = parse_http(&buf) {
            requests.lock().unwrap().push(req.clone());
            let (status, body) = handler(&req);
            let resp = format!(
                "HTTP/1.1 {status} Status\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(), body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
            return;
        }
        if buf.len() > 2_000_000 {
            return;
        }
    }
}

async fn spawn_http<F>(handler: F) -> (String, Arc<Mutex<Vec<HttpReq>>>)
where
    F: Fn(&HttpReq) -> (u16, String) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler: Handler = Arc::new(handler);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let reqs = requests.clone();
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let h = handler.clone();
                    let r = reqs.clone();
                    tokio::spawn(async move { serve_conn(stream, h, r).await; });
                }
                Err(_) => break,
            }
        }
    });
    (format!("http://{addr}"), requests)
}

// ---------- Scripted LLM / FlowModus / Tuck / Audit fixtures ----------

#[derive(Clone, Debug)]
enum LlmMode {
    SuccessNumbers,
    SuccessHighRisk,
    Aba,
}

#[derive(Clone)]
struct LlmState {
    mode: Arc<Mutex<LlmMode>>,
    aba_index: Arc<Mutex<usize>>,
}

fn llm_handler(state: LlmState) -> impl Fn(&HttpReq) -> (u16, String) + Send + Sync + 'static {
    move |req| {
        let mode = state.mode.lock().unwrap().clone();
        let content = match mode {
            LlmMode::SuccessNumbers => {
                if req.body.contains("Tool evidence:") {
                    "The answer is 14.".to_string()
                } else {
                    r#"{"calls":[{"tool":"numbers","args":{},"expect":"ok"}]}"#.to_string()
                }
            }
            LlmMode::SuccessHighRisk => {
                if req.body.contains("Tool evidence:") {
                    "Removal complete.".to_string()
                } else {
                    r#"{"calls":[{"tool":"rm","args":{},"expect":"ok"}]}"#.to_string()
                }
            }
            LlmMode::Aba => {
                let mut idx = state.aba_index.lock().unwrap();
                let i = *idx;
                *idx += 1;
                match i {
                    0 | 2 => r#"{"calls":[{"tool":"echo_a","args":{"v":"A"},"expect":"ok"}]}"#.to_string(),
                    1 => r#"{"calls":[{"tool":"echo_b","args":{"v":"B"},"expect":"ok"}]}"#.to_string(),
                    _ => "SHOULD_NOT_BE_CALLED".to_string(),
                }
            }
        };
        let body = json!({ "choices": [{ "message": { "content": content } }] }).to_string();
        (200, body)
    }
}

fn flowmodus_handler(llm_url: String) -> impl Fn(&HttpReq) -> (u16, String) + Send + Sync + 'static {
    move |req| {
        if req.method == "GET" && req.path == "/api/contract" {
            (200, json!({
                "registry_digest": "sha256:test-contract",
                "models": [{
                    "supplier_id": "local",
                    "model_id": "mock-model",
                    "supplier_base_url": llm_url,
                    "capabilities": { "context_window": 4096, "max_output_tokens": 512 }
                }]
            }).to_string())
        } else if req.method == "POST" && req.path == "/api/route" {
            (200, json!({
                "contract_digest": "sha256:test-contract",
                "supplier_id": "local",
                "model_id": "mock-model",
                "endpoint_url": llm_url,
                "policy": "manual_exact",
                "reason": "mock FlowModus route accepted"
            }).to_string())
        } else {
            (404, json!({"error":"not found"}).to_string())
        }
    }
}

fn gate_decision_requests(requests: &Arc<Mutex<Vec<HttpReq>>>) -> Vec<HttpReq> {
    requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/v1/security/gate")
        .cloned()
        .collect()
}

fn gate_decision_count(requests: &Arc<Mutex<Vec<HttpReq>>>) -> usize {
    gate_decision_requests(requests).len()
}

#[derive(Clone, Debug)]
enum GateMode {
    Pass,
    Reject,
    RejectRule,
    Observed,
    HardOverride,
    HitlRequired,
    Malformed,
    Status(u16),
}

#[derive(Clone)]
struct GateState { mode: Arc<Mutex<GateMode>> }

fn tuck_handler(state: GateState) -> impl Fn(&HttpReq) -> (u16, String) + Send + Sync + 'static {
    move |req| {
        // Read-only route capability probe (`gate_ok`/health) must not consume
        // the decision mode; only POST /v1/security/gate carries the mode.
        if req.method == "GET" && req.path == "/v1/security/gate" {
            return (200, json!({"decision":"pass","reason":"mock route probe"}).to_string());
        }
        let mode = state.mode.lock().unwrap().clone();
        match mode {
            GateMode::Pass => (200, json!({"decision":"pass","reason":"mock gate pass"}).to_string()),
            GateMode::Reject => (200, json!({"decision":"reject","reason":"mock policy denied"}).to_string()),
            GateMode::RejectRule => (200, json!({"decision":"reject","reason":"gate=installed; effect=Deny rule=deny-numbers observe_only=false"}).to_string()),
            GateMode::Observed => (200, json!({"decision":"pass","reason":"mock observe-only pass","observe_only":true,"effect":"Allow"}).to_string()),
            GateMode::HardOverride => (200, json!({"decision":"hard_override","reason":"mock emergency override"}).to_string()),
            GateMode::HitlRequired => (200, json!({"decision":"hitl_required","reason":"mock hitl required"}).to_string()),
            GateMode::Malformed => (200, "{not-json".to_string()),
            GateMode::Status(401) => (401, json!({"error":{"type":"unauthenticated","message":"missing or bad credential"}}).to_string()),
            GateMode::Status(403) => (403, json!({"error":{"type":"forbidden","message":"caller lacks scope"}}).to_string()),
            GateMode::Status(503) => (503, json!({"error":{"type":"unavailable","message":"gate backend down"}}).to_string()),
            GateMode::Status(other) => (other, json!({"error":{"type":"http","message":"other"}}).to_string()),
        }
    }
}

#[derive(Clone, Debug)]
enum AuditMode { Allow }

#[derive(Clone)]
struct AuditState { mode: Arc<Mutex<AuditMode>> }

fn audit_handler(state: AuditState) -> impl Fn(&HttpReq) -> (u16, String) + Send + Sync + 'static {
    move |_req| match state.mode.lock().unwrap().clone() {
        AuditMode::Allow => (200, json!({"allow":true}).to_string()),
    }
}

fn write_config(
    dir: &Path,
    port: u16,
    events_dir: &Path,
    mind_url: &str,
    tentacle_url: &str,
    llm_url: &str,
    flowmodus_url: &str,
    tuck_url: &str,
) -> PathBuf {
    let cfg = format!(
        r#"[anaphase]
cap_http_enabled = true
cap_http_port = {port}
mind_endpoint = "{mind_url}"
tentacle_endpoint = "{tentacle_url}"
tuck_endpoint = "{tuck_url}"
reasoning_endpoint = "{llm_url}"
reasoning_model = "mock-model"
reasoning_supplier_id = "local"
reasoning_api_key = "synthetic-test-key"
reasoning_route_binding = "direct"
flowmodus_contract_endpoint = "{flowmodus_url}"
session_events_path = "{}"
bind_state_path = "{}"
"#,
        events_dir.display(),
        dir.join("bind-state.json").display(),
    );
    let path = dir.join("config.toml");
    std::fs::write(&path, cfg).unwrap();
    path
}

fn write_config_with_gene_lock(
    dir: &Path,
    port: u16,
    events_dir: &Path,
    mind_url: &str,
    tentacle_url: &str,
    llm_url: &str,
    flowmodus_url: &str,
    tuck_url: &str,
    gene_lock: &Path,
) -> PathBuf {
    let path = write_config(dir, port, events_dir, mind_url, tentacle_url, llm_url, flowmodus_url, tuck_url);
    let mut cfg = std::fs::read_to_string(&path).unwrap();
    cfg.push_str(&format!("gene_lock_path = \"{}\"\n", gene_lock.display()));
    std::fs::write(&path, cfg).unwrap();
    path
}

struct ServiceFixture {
    mind_url: String,
    tentacle_url: String,
    llm_url: String,
    flowmodus_url: String,
    tuck_url: String,
    audit_url: String,
    mind_queries: Arc<Mutex<Vec<String>>>,
    llm_requests: Arc<Mutex<Vec<HttpReq>>>,
    gate_requests: Arc<Mutex<Vec<HttpReq>>>,
    audit_requests: Arc<Mutex<Vec<HttpReq>>>,
    flowmodus_requests: Arc<Mutex<Vec<HttpReq>>>,
    tentacle_probe: MockTentacle,
}

async fn spawn_services(tentacle_mock: MockTentacle) -> ServiceFixture {
    let (mind_url, mind_queries) = spawn_mock_mind().await;
    let tentacle_probe = tentacle_mock.clone_for_capture();
    let (tentacle_url, _captured_traces, shutdown_tx, handle) = spawn_mock_tentacle(tentacle_mock).await;
    common::keep_mock_alive(shutdown_tx);
    std::mem::forget(handle);
    let llm_state = LlmState {
        mode: Arc::new(Mutex::new(LlmMode::SuccessNumbers)),
        aba_index: Arc::new(Mutex::new(0)),
    };
    let (llm_url, llm_requests) = spawn_http(llm_handler(llm_state)).await;
    let (flowmodus_url, flowmodus_requests) = spawn_http(flowmodus_handler(llm_url.clone())).await;
    let gate_state = GateState { mode: Arc::new(Mutex::new(GateMode::Pass)) };
    let (tuck_url, gate_requests) = spawn_http(tuck_handler(gate_state)).await;
    let audit_state = AuditState { mode: Arc::new(Mutex::new(AuditMode::Allow)) };
    let (audit_url, audit_requests) = spawn_http(audit_handler(audit_state)).await;
    ServiceFixture {
        mind_url, tentacle_url, llm_url, flowmodus_url, tuck_url, audit_url,
        mind_queries, llm_requests, gate_requests, audit_requests, flowmodus_requests, tentacle_probe,
    }
}

async fn start_foundation_binary(
    config_path: &Path,
    audit_url: &str,
    port: u16,
) -> (tokio::process::Child, String, reqwest::Client) {
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_anaphase"))
        .arg("--config").arg(config_path)
        .arg("--runtime").arg("foundation")
        .env_remove("ANAPHASE_RUNTIME")
        .env_remove("ANAPHASE_SECURITY_GATE_URL")
        .env(anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED, "1")
        .env("ANAPHASE_SAFETY_AUDIT_URL", audit_url)
        .env("ANAPHASE_SECURITY_GATE_TOKEN", "synthetic-gate-token")
        .env("ANAPHASE_TENTACLE_CALLER_KEY", common::tentacle_caller_key_value())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    if !wait_http_ready(&client, &base).await {
        let _ = child.kill().await;
        let out = child.wait_with_output().await.unwrap();
        panic!("anaphase did not become ready; stderr={}", String::from_utf8_lossy(&out.stderr));
    }
    (child, base, client)
}

fn bodies_after(requests: &Arc<Mutex<Vec<HttpReq>>>, before: usize) -> Vec<String> {
    requests.lock().unwrap().iter().skip(before).map(|r| r.body.clone()).collect()
}

async fn wait_http_ready(client: &reqwest::Client, base: &str) -> bool {
    for _ in 0..80 {
        if let Ok(resp) = client.get(format!("{base}/v1/runtime/info")).send().await {
            if resp.status().is_success() {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn post_chat(client: &reqwest::Client, base: &str, body: Value) -> (u16, Value) {
    let resp = client.post(format!("{base}/v1/chat")).json(&body).send().await.unwrap();
    let status = resp.status().as_u16();
    let value = resp.json::<Value>().await.unwrap_or(Value::Null);
    (status, value)
}

/// Real consumers (`Cellrix/live-agent`) POST with `Accept: text/event-stream`
/// and read every `data:` line. Foundation returns one terminal data frame.
async fn post_chat_sse(client: &reqwest::Client, base: &str, body: Value) -> (u16, String) {
    let resp = client.post(format!("{base}/v1/chat"))
        .header("Accept", "text/event-stream")
        .json(&body).send().await.unwrap();
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    (status, text)
}

fn single_data_frame(raw: &str) -> &str {
    let frames: Vec<&str> = raw.lines().filter(|line| line.starts_with("data:")).collect();
    assert_eq!(frames.len(), 1, "Foundation SSE must emit one terminal data frame; raw={raw:?}");
    frames[0]
}

// Verbatim semantics copied from Cellrix/live-agent/src/main.rs parser helpers
// (job_of / reply_of / model_of / memory_of / tools_of); read-only contract check.
fn live_agent_job_of(line: &str) -> Option<String> {
    let v: Value = serde_json::from_str(line.strip_prefix("data:")?.trim()).ok()?;
    v.get("job_id").and_then(|j| j.as_str()).map(str::to_string)
}
fn live_agent_reply_of(line: &str) -> Option<String> {
    let v: Value = serde_json::from_str(line.strip_prefix("data:")?.trim()).ok()?;
    v.get("reply").and_then(|r| r.as_str()).map(str::to_string)
}
fn live_agent_model_of(line: &str) -> Option<String> {
    let v: Value = serde_json::from_str(line.strip_prefix("data:")?.trim()).ok()?;
    v.get("model").and_then(|m| m.as_str()).map(str::to_string)
}
fn live_agent_memory_json(line: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(line.strip_prefix("data:")?.trim()).ok()?;
    let raw = v.get("memory")?.as_str()?;
    serde_json::from_str(raw).ok()
}
fn live_agent_memory_of(line: &str) -> Option<String> {
    let m = live_agent_memory_json(line)?;
    let nodes = m.get("nodes")?.as_u64()?;
    let clock = m.get("newest").and_then(|t| t.as_str())
        .and_then(|t| t.split('T').nth(1)).map(|t| t.chars().take(5).collect::<String>())
        .unwrap_or_else(|| "-".to_string());
    Some(format!("记忆 {nodes} · {clock}"))
}
fn live_agent_tools_of(line: &str) -> Option<String> {
    let m = live_agent_memory_json(line)?;
    let arr = m.get("tools")?.as_array()?;
    if arr.is_empty() { return None; }
    let parts: Vec<String> = arr.iter().map(|t| {
        let name = t.get("tool").and_then(|v| v.as_str()).unwrap_or("?");
        let ok = t.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
        let ms = t.get("ms").and_then(|v| v.as_u64()).unwrap_or(0);
        format!("{name} {} {ms}ms", if ok { "✓" } else { "✗" })
    }).collect();
    Some(parts.join(" · "))
}

fn read_journal_rows(path: &str) -> Vec<Value> {
    std::fs::read_to_string(path).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

fn kinds(rows: &[Value]) -> Vec<String> {
    rows.iter().filter_map(|r| r.pointer("/data/kernel/event/kind").and_then(|v| v.as_str()).map(str::to_string)).collect()
}

fn event_file_count(events_dir: &Path) -> usize {
    std::fs::read_dir(events_dir).unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.path().is_file() && e.file_name().to_string_lossy().ends_with(".events.jsonl"))
        .count()
}

// ---------- Test 1: real binary HTTP main entry ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_chat_foundation_main_entry_controls_fail_closed_and_legacy_read_only() {
    let dir = temp_dir("http");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let (mind_url, mind_queries) = spawn_mock_mind().await;
    let tentacle_mock = MockTentacle::new()
        .with_tool("numbers", r#"{"series":[7,7]}"#)
        .with_tool("echo_a", r#"{"v":"A"}"#)
        .with_tool("echo_b", r#"{"v":"B"}"#);
    let tentacle_capture = tentacle_mock.clone();
    let (tentacle_url, captured_traces, shutdown_tx, handle) = spawn_mock_tentacle(tentacle_mock).await;
    common::keep_mock_alive(shutdown_tx);
    std::mem::forget(handle);

    let llm_state = LlmState { mode: Arc::new(Mutex::new(LlmMode::SuccessNumbers)), aba_index: Arc::new(Mutex::new(0)) };
    let (llm_url, llm_requests) = spawn_http(llm_handler(llm_state.clone())).await;
    let (flowmodus_url, flowmodus_requests) = spawn_http(flowmodus_handler(llm_url.clone())).await;
    let gate_state = GateState { mode: Arc::new(Mutex::new(GateMode::Pass)) };
    let (tuck_url, gate_requests) = spawn_http(tuck_handler(gate_state.clone())).await;
    let audit_state = AuditState { mode: Arc::new(Mutex::new(AuditMode::Allow)) };
    let (audit_url, audit_requests) = spawn_http(audit_handler(audit_state.clone())).await;

    // Explicit manual preference triggers the real FlowModus route path.
    save(&events_dir, None, ModelPreference::Manual { supplier_id: "local".into(), model_id: "mock-model".into() }, "2026-12-30T00:00:00Z").unwrap();

    let port = free_port();
    let config_path = write_config(&dir, port, &events_dir, &mind_url, &tentacle_url, &llm_url, &flowmodus_url, &tuck_url);
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_anaphase"))
        .arg("--config").arg(&config_path)
        .arg("--runtime").arg("foundation")
        .env_remove("ANAPHASE_RUNTIME")
        .env_remove("ANAPHASE_SECURITY_GATE_URL")
        .env(anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED, "1")
        .env("ANAPHASE_SAFETY_AUDIT_URL", &audit_url)
        .env("ANAPHASE_SECURITY_GATE_TOKEN", "synthetic-gate-token")
        .env("ANAPHASE_TENTACLE_CALLER_KEY", common::tentacle_caller_key_value())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    if !wait_http_ready(&client, &base).await {
        let _ = child.kill().await;
        let out = child.wait_with_output().await.unwrap();
        panic!("anaphase did not become ready; stderr={}", String::from_utf8_lossy(&out.stderr));
    }
    let info = client.get(format!("{base}/v1/runtime/info")).send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(info["runtime"], "foundation");

    // --- success path ---
    let (status, body) = post_chat(&client, &base, json!({
        "message": "What is 7 + 7?",
        "identity_labels": {"identity": "synthetic-caller", "tenant": "test"}
    })).await;
    assert_eq!(status, 200, "body={body}");
    assert_eq!(body["runtime"], "foundation");
    assert_eq!(body["done"], true, "body={body}");
    assert_eq!(body["success"], true);
    assert_eq!(body["reply"], "The answer is 14.");
    assert_eq!(body["reason"], "completed");
    assert_eq!(body["memory_node_ids"], json!(["n1"]));
    let route = &body["route"];
    assert_eq!(route["ok"], true, "route={route}");
    assert_eq!(route["mode"], "manual");
    assert_eq!(route["policy"], "manual_exact");
    assert_eq!(route["supplier_id"], "local");
    assert_eq!(route["model_id"], "mock-model");
    assert_eq!(body["evidence_ids"].as_array().unwrap().len(), 1);
    let period_id = body["period_id"].as_str().unwrap().to_string();
    let journal_path = body["journal_path"].as_str().unwrap().to_string();
    assert!(period_id.starts_with("run-"));
    assert_eq!(captured_traces.all(), vec![format!("{period_id}#0")]);

    let rows = read_journal_rows(&journal_path);
    assert!(rows.iter().all(|r| r.pointer("/data/kernel/schema") == Some(&json!(1))), "every row must carry data.kernel");
    let ks = kinds(&rows);
    for expected in ["model_routed", "safety_checked", "security_gate_checked", "step_started", "step_finished", "job_completed"] {
        assert!(ks.contains(&expected.to_string()), "missing {expected}; kinds={ks:?}");
    }
    let route_row = rows.iter().find(|r| r["type"] == "assistant/model_route").expect("model_route row");
    assert_eq!(route_row["data"]["kernel"]["event"]["observation"]["ok"], true);
    assert_eq!(route_row["data"]["kernel"]["event"]["observation"]["model_id"], "mock-model");
    let gate_row = rows.iter().find(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("security_gate_checked"))).unwrap();
    assert_eq!(gate_row["data"]["kernel"]["event"]["verdict"], "pass");
    assert_eq!(gate_row["data"]["kernel"]["event"]["permits"], true);
    let safety_row = rows.iter().find(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("safety_checked"))).unwrap();
    assert_eq!(safety_row["data"]["kernel"]["event"]["high_risk"], false);
    assert_eq!(safety_row["data"]["kernel"]["event"]["cleared"], true);
    assert_eq!(safety_row["data"]["kernel"]["event"]["hitl_outcome"], "allowed_once");
    assert_eq!(safety_row["data"]["kernel"]["event"]["audit_outcome"], "moved_to_tuck_gate");

    // replay must agree with live state
    let replay_journal = SessionJournal::open_replay(events_dir.clone(), &period_id).unwrap();
    struct ZeroClock;
    impl Clock for ZeroClock { fn now(&self) -> u64 { 0 } }
    let replayed = Kernel::replay(&replay_journal, Arc::new(ZeroClock)).unwrap();
    assert_eq!(replayed.state().status, JobStatus::Completed);
    assert_eq!(replayed.state().reply.as_deref(), Some("The answer is 14."));

    // Identity/tool probe degradation is recorded, not silently dropped.
    assert_eq!(body["job_id"], period_id);
    let degraded = body["identity_degraded"].as_array().expect("identity_degraded array");
    assert!(degraded.iter().any(|v| v == "gene_lock_not_configured"), "degraded={degraded:?}");
    assert!(degraded.iter().any(|v| v == "tentacle_tools_empty"), "degraded={degraded:?}");
    let identity_row = rows.iter().find(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("identity_assembled")))
        .expect("identity_assembled observation row");
    assert_eq!(identity_row["data"]["kernel"]["event"]["observation"]["degraded"], json!(degraded));
    assert!(llm_requests.lock().unwrap().iter().any(|r| r.body.contains("builtin: memory_search")),
        "degraded Tentacle must still fall back to builtin tools like legacy");
    assert!(llm_requests.lock().unwrap().iter().any(|r| r.body.contains("[source discipline — no silent guessing]")));

    // external control-chain observations
    let gate_reqs = gate_decision_requests(&gate_requests);
    assert_eq!(gate_reqs.len(), 1);
    let g = gate_reqs[0].json();
    assert_eq!(gate_reqs[0].path, "/v1/security/gate");
    assert_eq!(gate_reqs[0].header("authorization"), Some("Bearer synthetic-gate-token"));
    assert_eq!(g["tool"], "numbers");
    assert_eq!(g["args_json"], "{}");
    assert_eq!(g["job_id"], period_id);
    assert_eq!(g["index"], 0);
    assert_eq!(g["identity_labels"]["identity"], "synthetic-caller");
    assert_eq!(g["identity_labels"]["tenant"], "test");
    let tentacle_labels = tentacle_capture.captured_identity_labels.all();
    assert_eq!(tentacle_labels.len(), 1);
    assert_eq!(tentacle_labels[0].get("identity").map(String::as_str), Some("synthetic-caller"));
    assert_eq!(tentacle_labels[0].get("tenant").map(String::as_str), Some("test"));
    // R2-C2: the local safety-audit endpoint (still configured via env here)
    // must never be called by the Foundation path; the Tuck gate is the single
    // policy/audit gate.
    let audit_reqs = audit_requests.lock().unwrap().clone();
    assert!(audit_reqs.is_empty(), "Foundation C2 must not call the local safety audit: {audit_reqs:?}");
    let fm_reqs = flowmodus_requests.lock().unwrap().clone();
    assert!(fm_reqs.iter().any(|r| r.method == "GET" && r.path == "/api/contract"));
    assert!(fm_reqs.iter().any(|r| r.method == "POST" && r.path == "/api/route"));
    assert!(mind_queries.lock().unwrap().iter().any(|q| q.contains("What is 7 + 7")));

    // --- Tuck 401/403/503/reject: distinct SD-01 reasons, fail closed ---
    let cases = [
        (GateMode::Status(401), "blocked: gate_auth_failed:", "auth_failed:unauthenticated"),
        (GateMode::Status(403), "blocked: gate_insufficient_scope:", "auth_failed:insufficient_scope"),
        (GateMode::Status(503), "blocked: gate_unavailable:", "gate_unavailable"),
        (GateMode::Reject, "blocked: gate_reject: mock policy denied", "reject"),
    ];
    for (mode, prefix, verdict_label) in cases {
        *gate_state.mode.lock().unwrap() = mode;
        *audit_state.mode.lock().unwrap() = AuditMode::Allow;
        let before = captured_traces.all().len();
        let (status, body) = post_chat(&client, &base, json!({"message": "gate failure case"})).await;
        assert_eq!(status, 200, "body={body}");
        assert_eq!(body["runtime"], "foundation");
        assert_eq!(body["done"], false);
        let reason = body["reason"].as_str().unwrap_or("");
        assert!(reason.starts_with(prefix), "expected prefix {prefix:?}, got {reason:?}");
        assert_eq!(captured_traces.all().len(), before, "blocked call must never reach Tentacle");
        let rows = read_journal_rows(body["journal_path"].as_str().unwrap());
        let gate_row = rows.iter().find(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("security_gate_checked"))).unwrap();
        assert_eq!(gate_row["data"]["kernel"]["event"]["verdict"], verdict_label);
        assert_eq!(gate_row["data"]["kernel"]["event"]["permits"], false);
        let blocked = rows.iter().find(|r| r.pointer("/data/kernel/event/record/record_type") == Some(&json!("blocked")));
        assert!(blocked.is_some(), "blocked ledger record must be in journal; kinds={:?}", kinds(&rows));
        let blocked_reason = blocked.unwrap().pointer("/data/kernel/event/record/reason").and_then(|v| v.as_str()).unwrap_or("");
        assert!(blocked_reason.starts_with(prefix.trim_start_matches("blocked: ")), "blocked_reason={blocked_reason:?}");
    }

    // R2-C2: local audit modes no longer influence Foundation authorization.
    // Restore the Tuck gate to pass for the HITL/no-progress cases below.
    *gate_state.mode.lock().unwrap() = GateMode::Pass;

    // --- HITL unavailable (default approver): high-risk blocked, no gate/Tentacle ---
    *llm_state.mode.lock().unwrap() = LlmMode::SuccessHighRisk;
    let gate_before = gate_decision_count(&gate_requests);
    let tentacle_before = captured_traces.all().len();
    let (status, body) = post_chat(&client, &base, json!({"message": "please remove things"})).await;
    assert_eq!(status, 200, "body={body}");
    assert_eq!(body["done"], false);
    assert!(body["reason"].as_str().unwrap().starts_with("blocked: hitl_unavailable:"), "body={body}");
    assert_eq!(gate_decision_count(&gate_requests), gate_before);
    assert_eq!(captured_traces.all().len(), tentacle_before);

    // --- A→B→A no-progress early stop (bounded, no 4th model call) ---
    *llm_state.mode.lock().unwrap() = LlmMode::Aba;
    *llm_state.aba_index.lock().unwrap() = 0;
    let llm_before = llm_requests.lock().unwrap().len();
    let tentacle_before = captured_traces.all().len();
    let (status, body) = post_chat(&client, &base, json!({"message": "loop test"})).await;
    assert_eq!(status, 200, "body={body}");
    assert_eq!(body["done"], false);
    assert!(body["reason"].as_str().unwrap().starts_with("no_progress_stop:"), "body={body}");
    assert_eq!(llm_requests.lock().unwrap().len() - llm_before, 3, "must stop before a 4th model call");
    assert_eq!(captured_traces.all().len() - tentacle_before, 3, "A, B, A calls only");
    let rows = read_journal_rows(body["journal_path"].as_str().unwrap());
    let ks = kinds(&rows);
    assert!(ks.contains(&"no_progress_stop".to_string()) == false, "no_progress_stop is a checkpoint label, not event kind");
    let started: Vec<(String, String)> = rows.iter().filter(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("step_started")))
        .map(|r| (r["data"]["kernel"]["event"]["tool"].as_str().unwrap().to_string(), r["data"]["kernel"]["event"]["index"].to_string())).collect();
    assert_eq!(started, vec![("echo_a".into(), "0".into()), ("echo_b".into(), "1".into()), ("echo_a".into(), "2".into())]);
    let cps: Vec<&str> = rows.iter().filter(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("checkpointed")))
        .filter_map(|r| r.pointer("/data/kernel/event/label").and_then(|v| v.as_str())).collect();
    assert!(cps.contains(&"no_progress_stop"));
    assert!(ks.contains(&"round_planned".to_string()));
    let replay_journal = SessionJournal::open_replay(events_dir.clone(), body["period_id"].as_str().unwrap()).unwrap();
    let replayed = Kernel::replay(&replay_journal, Arc::new(ZeroClock)).unwrap();
    assert_eq!(replayed.state().status, JobStatus::Failed);

    // --- legacy period: read-only, MissingKernelPayload, never rewritten ---
    let legacy_pid = try_allocate_period_id("run-1e6a0c", 1_700_000_000).unwrap();
    {
        let mut stream = SessionEventStream::open(events_dir.clone(), &legacy_pid, "run-1e6a0c", Redaction::new(vec![])).unwrap();
        stream.emit("2026-12-30T00:00:00Z", EventType::TurnStart, json!({"job_id": "run-1e6a0c"})).unwrap();
        stream.emit("2026-12-30T00:00:01Z", EventType::TurnEnd, json!({"verdict": "Met"})).unwrap();
    }
    let legacy_path = events_dir.join(format!("{legacy_pid}.events.jsonl"));
    let legacy_bytes = std::fs::read(&legacy_path).unwrap();
    let resp = client.get(format!("{base}/v1/runtime/period?id={legacy_pid}")).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let inspected: Value = resp.json().await.unwrap();
    assert_eq!(inspected["status"], "legacy_read_only", "inspected={inspected}");
    assert_eq!(inspected["legacy_read_only"], true);
    assert_eq!(inspected["missing_kernel_payload"], true);
    assert!(inspected["reason"].as_str().unwrap().contains("MissingKernelPayload"));
    assert_eq!(inspected["rows"], 2);

    let llm_before = llm_requests.lock().unwrap().len();
    let (status, body) = post_chat(&client, &base, json!({"message": "resume old", "job_id": legacy_pid})).await;
    assert_eq!(status, 409, "body={body}");
    assert_eq!(body["error"], "legacy_read_only");
    assert_eq!(body["legacy_read_only"], true);
    assert!(body["detail"].as_str().unwrap().contains("MissingKernelPayload"));
    assert_eq!(llm_requests.lock().unwrap().len(), llm_before, "legacy period must not start model work");
    assert_eq!(std::fs::read(&legacy_path).unwrap(), legacy_bytes, "legacy file must stay byte-identical");

    let _ = child.kill().await;
    let out = child.wait_with_output().await.unwrap();
    let _ = out;
    let _ = handle;
}

// ---------- Test 1b: parent resolution is never silently downgraded; kernel periods continue as new periods ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_chat_rejects_unresolvable_parent_job_ids_and_continues_kernel_periods() {
    let dir = temp_dir("resume-boundary");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let (mind_url, _mind_queries) = spawn_mock_mind().await;
    let tentacle_mock = MockTentacle::new().with_tool("numbers", r#"{"series":[7,7]}"#);
    let tentacle_probe = tentacle_mock.clone_for_capture();
    let (tentacle_url, captured_traces, shutdown_tx, handle) = spawn_mock_tentacle(tentacle_mock).await;
    common::keep_mock_alive(shutdown_tx);
    std::mem::forget(handle);

    let llm_state = LlmState { mode: Arc::new(Mutex::new(LlmMode::SuccessNumbers)), aba_index: Arc::new(Mutex::new(0)) };
    let (llm_url, llm_requests) = spawn_http(llm_handler(llm_state)).await;
    let (flowmodus_url, flowmodus_requests) = spawn_http(flowmodus_handler(llm_url.clone())).await;
    let gate_state = GateState { mode: Arc::new(Mutex::new(GateMode::Pass)) };
    let (tuck_url, gate_requests) = spawn_http(tuck_handler(gate_state)).await;
    let audit_state = AuditState { mode: Arc::new(Mutex::new(AuditMode::Allow)) };
    let (audit_url, audit_requests) = spawn_http(audit_handler(audit_state)).await;
    save(&events_dir, None, ModelPreference::Manual { supplier_id: "local".into(), model_id: "mock-model".into() }, "2026-12-30T00:00:00Z").unwrap();

    // Two legacy periods share the same legal derived job id -> resolve_one is Ambiguous.
    let legacy_a = try_allocate_period_id("run-1e6a0c", 1_700_000_100).unwrap();
    let legacy_b = try_allocate_period_id("run-1e6a0c", 1_700_000_200).unwrap();
    for pid in [&legacy_a, &legacy_b] {
        let mut stream = SessionEventStream::open(events_dir.clone(), pid, "run-1e6a0c", Redaction::new(vec![])).unwrap();
        stream.emit("2026-12-30T00:00:00Z", EventType::TurnStart, json!({"job_id": "run-1e6a0c"})).unwrap();
        stream.emit("2026-12-30T00:00:01Z", EventType::TurnEnd, json!({"verdict": "Met"})).unwrap();
    }

    let port = free_port();
    let config_path = write_config(&dir, port, &events_dir, &mind_url, &tentacle_url, &llm_url, &flowmodus_url, &tuck_url);
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_anaphase"))
        .arg("--config").arg(&config_path)
        .arg("--runtime").arg("foundation")
        .env_remove("ANAPHASE_RUNTIME")
        .env_remove("ANAPHASE_SECURITY_GATE_URL")
        .env(anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED, "1")
        .env("ANAPHASE_SAFETY_AUDIT_URL", &audit_url)
        .env("ANAPHASE_SECURITY_GATE_TOKEN", "synthetic-gate-token")
        .env("ANAPHASE_TENTACLE_CALLER_KEY", common::tentacle_caller_key_value())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    if !wait_http_ready(&client, &base).await {
        let _ = child.kill().await;
        let out = child.wait_with_output().await.unwrap();
        panic!("anaphase did not become ready; stderr={}", String::from_utf8_lossy(&out.stderr));
    }

    let snapshot = |dir: &Path| {
        (
            event_file_count(dir),
            llm_requests.lock().unwrap().len(),
            gate_decision_count(&gate_requests),
            captured_traces.all().len(),
            audit_requests.lock().unwrap().len(),
            flowmodus_requests.lock().unwrap().len(),
            tentacle_probe.manifest_calls(),
        )
    };
    let check_conflict = |status: u16, body: &Value, code: &str| {
        assert_eq!(status, 409, "body={body}");
        assert_eq!(body["runtime"], "foundation");
        assert_eq!(body["done"], false);
        assert_eq!(body["success"], false);
        assert_eq!(body["legacy_read_only"], false, "must not masquerade as legacy_read_only: {body}");
        assert_eq!(body["error"], code, "body={body}");
    };

    let before_ambiguous = snapshot(&events_dir);
    assert_eq!(before_ambiguous.0, 2, "only the two legacy period files exist");
    let (status, body) = post_chat(&client, &base, json!({
        "message": "resume ambiguous old job", "job_id": "run-1e6a0c"
    })).await;
    check_conflict(status, &body, "parent_ambiguous");
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(detail.contains(&legacy_a) && detail.contains(&legacy_b), "detail must name candidates: {body}");
    assert!(body.get("period_id").is_none(), "ambiguous parent must not point at a chosen period: {body}");
    assert_eq!(snapshot(&events_dir), before_ambiguous, "ambiguous parent must cause zero side effects");

    let (status, body) = post_chat(&client, &base, json!({
        "message": "resume missing old job", "job_id": "run-deadbeef"
    })).await;
    check_conflict(status, &body, "parent_not_found");
    assert!(body["detail"].as_str().unwrap_or("").contains("run-deadbeef"), "body={body}");
    assert!(body.get("period_id").is_none());
    assert_eq!(snapshot(&events_dir), before_ambiguous, "missing parent must cause zero side effects");

    // A directory named *.events.jsonl makes job-id resolution fail while reading.
    let broken = events_dir.join("broken.events.jsonl");
    std::fs::create_dir(&broken).unwrap();
    let (status, body) = post_chat(&client, &base, json!({
        "message": "resume with unreadable event rows", "job_id": "run-deadbeef"
    })).await;
    check_conflict(status, &body, "parent_resolution_failed");
    assert!(body["detail"].as_str().unwrap_or("").contains("resolve parent job_id"), "body={body}");
    assert!(body.get("period_id").is_none());
    assert_eq!(snapshot(&events_dir), before_ambiguous, "resolution failure must cause zero side effects");
    std::fs::remove_dir(&broken).unwrap();

    // A real completed request creates a kernel period; passing its unique
    // period_id as job_id now starts a continuation period (no 409 gap).
    let (status, body) = post_chat(&client, &base, json!({"message": "create kernel period for resume check"})).await;
    assert_eq!(status, 200, "body={body}");
    assert_eq!(body["done"], true, "body={body}");
    let kernel_pid = body["period_id"].as_str().unwrap().to_string();
    let after_success = snapshot(&events_dir);
    assert_eq!(after_success.0, before_ambiguous.0 + 1, "success creates exactly one kernel period file");

    let (status, body) = post_chat(&client, &base, json!({
        "message": "resume kernel period", "job_id": kernel_pid
    })).await;
    assert_eq!(status, 200, "body={body}");
    assert_eq!(body["done"], true, "body={body}");
    assert_eq!(body["success"], true, "body={body}");
    assert_eq!(body["parent_period_id"], kernel_pid);
    let resumed_pid = body["period_id"].as_str().unwrap().to_string();
    assert_ne!(resumed_pid, kernel_pid, "continuation is a new period with lineage");
    assert_eq!(body["job_id"], resumed_pid, "response job_id is the unique next-turn anchor");
    let after_continuation = snapshot(&events_dir);
    assert_eq!(after_continuation.0, after_success.0 + 1, "continuation creates exactly one new period file");

    // Blank job_id is still treated as absent and starts a normal new kernel period.
    let (status, body) = post_chat(&client, &base, json!({"message": "What is 7 + 7?", "job_id": "   "})).await;
    assert_eq!(status, 200, "body={body}");
    assert_eq!(body["done"], true, "body={body}");
    assert_eq!(body["success"], true, "body={body}");
    assert_eq!(event_file_count(&events_dir), after_continuation.0 + 1, "blank job_id behaves as a fresh period");

    let _ = child.kill().await;
    let out = child.wait_with_output().await.unwrap();
    let _ = out;
}

// ---------- Test 1c: three-turn kernel continuation + identity/tools + live-agent contract ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_chat_foundation_three_turn_continuation_identity_tools_and_live_agent_contract() {
    let dir = temp_dir("three-turn");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let gene_lock = dir.join("gene_lock.md");
    std::fs::write(
        &gene_lock,
        "# Gene Lock\nLineage Name: Kestrel\nImmutable principle: stay honest.\n",
    ).unwrap();
    let tentacle_mock = MockTentacle::new()
        .with_tool("numbers", r#"{"series":[7,7]}"#)
        .with_manifest("numbers", "test arithmetic", &["expression"], &["fixture"]);
    let services = spawn_services(tentacle_mock).await;
    let port = free_port();
    let config_path = write_config_with_gene_lock(
        &dir, port, &events_dir, &services.mind_url, &services.tentacle_url,
        &services.llm_url, &services.flowmodus_url, &services.tuck_url, &gene_lock,
    );
    let (mut child, base, client) = start_foundation_binary(&config_path, &services.audit_url, port).await;

    struct ZeroClock;
    impl Clock for ZeroClock { fn now(&self) -> u64 { 0 } }

    // ---------- Round 1: fresh kernel period ----------
    let llm_before = services.llm_requests.lock().unwrap().len();
    let (status, raw1) = post_chat_sse(&client, &base, json!({"message": "What is 7 + 7?"})).await;
    assert_eq!(status, 200, "raw={raw1}");
    let frame1 = single_data_frame(&raw1);
    let p1: Value = serde_json::from_str(frame1.strip_prefix("data:").unwrap().trim()).unwrap();
    assert_eq!(p1["done"], true, "p1={p1}");
    assert_eq!(p1["success"], true, "p1={p1}");
    let period1 = p1["period_id"].as_str().unwrap().to_string();
    assert_eq!(p1["job_id"], period1, "response job_id is the unique continuation anchor");
    assert_eq!(
        p1["replay_job_id"],
        anaphase::contract::derive_job_id("What is 7 + 7?"),
        "replay_job_id keeps the deterministic content digest"
    );
    assert!(p1["parent_period_id"].is_null(), "first turn has no parent");
    assert_eq!(p1["identity_degraded"], json!([]), "complete gene lock + manifest has no degradation");
    assert_eq!(live_agent_job_of(frame1).as_deref(), Some(period1.as_str()));
    assert_eq!(live_agent_reply_of(frame1).as_deref(), Some("The answer is 14."));
    assert_eq!(live_agent_model_of(frame1).as_deref(), Some("mock-model"));
    assert_eq!(live_agent_memory_of(frame1).as_deref(), Some("记忆 1 · -"));
    assert_eq!(live_agent_tools_of(frame1).as_deref(), Some("numbers ✓ 1ms"));
    let mem1 = live_agent_memory_json(frame1).unwrap();
    assert_eq!(mem1["nodes"], 1);
    assert_eq!(mem1["tools"][0]["tool"], "numbers");
    assert_eq!(mem1["tools"][0]["ok"], true);
    assert_eq!(mem1["tools"][0]["ms"], 1);
    let bodies1 = bodies_after(&services.llm_requests, llm_before);
    assert!(!bodies1.is_empty());
    for b in &bodies1 {
        assert!(b.contains("[identity — gene lock, immutable]"), "missing gene lock in system prompt");
        assert!(b.contains("Lineage Name: Kestrel"));
        assert!(b.contains("[identity directive — you are Kestrel"));
        assert!(b.contains("[tools available"));
        assert!(b.contains("tool numbers(expression) — test arithmetic"));
        assert!(b.contains("builtin: memory_search"));
        assert!(!b.contains("[previous conversation — from session event journal, oldest first]"));
    }
    let rows1 = read_journal_rows(p1["journal_path"].as_str().unwrap());
    assert!(rows1.iter().all(|r| r.pointer("/data/kernel/schema") == Some(&json!(1))));
    let identity_row = rows1.iter().find(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("identity_assembled")))
        .expect("identity_assembled row");
    assert_eq!(identity_row["data"]["kernel"]["event"]["observation"]["degraded"], json!([]));
    assert_eq!(identity_row["data"]["kernel"]["event"]["observation"]["tools"], json!(["numbers"]));
    assert_eq!(identity_row["data"]["kernel"]["event"]["observation"]["tool_count"], 1);
    let ks1 = kinds(&rows1);
    assert!(ks1.contains(&"identity_assembled".to_string()));
    assert!(ks1.contains(&"job_completed".to_string()));

    // ---------- Round 2: use round-1 response job_id as the next anchor ----------
    let llm_before = services.llm_requests.lock().unwrap().len();
    let (status, raw2) = post_chat_sse(&client, &base, json!({
        "message": "Now add one more to that", "job_id": period1
    })).await;
    assert_eq!(status, 200, "raw={raw2}");
    let frame2 = single_data_frame(&raw2);
    let p2: Value = serde_json::from_str(frame2.strip_prefix("data:").unwrap().trim()).unwrap();
    assert_eq!(p2["done"], true, "p2={p2}");
    assert_eq!(p2["success"], true, "p2={p2}");
    let period2 = p2["period_id"].as_str().unwrap().to_string();
    assert_ne!(period2, period1, "continuation creates a new period");
    assert_eq!(p2["job_id"], period2);
    assert_eq!(
        p2["replay_job_id"],
        anaphase::contract::derive_job_id("Now add one more to that"),
        "replay_job_id keeps the deterministic content digest on continuation"
    );
    assert_eq!(p2["parent_period_id"], period1);
    assert_eq!(live_agent_job_of(frame2).as_deref(), Some(period2.as_str()));
    assert_eq!(live_agent_reply_of(frame2).as_deref(), Some("The answer is 14."));
    assert_eq!(live_agent_model_of(frame2).as_deref(), Some("mock-model"));
    assert_eq!(live_agent_memory_of(frame2).as_deref(), Some("记忆 1 · -"));
    assert_eq!(live_agent_tools_of(frame2).as_deref(), Some("numbers ✓ 1ms"));
    let bodies2 = bodies_after(&services.llm_requests, llm_before);
    assert!(!bodies2.is_empty());
    for b in &bodies2 {
        assert!(b.contains("[identity — gene lock, immutable]"));
        assert!(b.contains("tool numbers(expression) — test arithmetic"));
        assert!(b.contains("[previous conversation — from session event journal, oldest first]"), "oldest-first history");
        assert!(b.contains("User: What is 7 + 7?"), "round-2 prompt must carry round-1 user input");
        assert!(b.contains("Assistant: The answer is 14."), "round-2 prompt must carry round-1 reply");
        assert!(!b.contains("User: Now add one more to that"), "current turn is not duplicated in history");
    }
    let rows2 = read_journal_rows(p2["journal_path"].as_str().unwrap());
    assert!(rows2.iter().all(|r| r.pointer("/data/kernel/schema") == Some(&json!(1))));
    let continuation2 = rows2.iter().find(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("continuation_recorded")))
        .expect("continuation_recorded row");
    assert_eq!(continuation2["data"]["resume_from"], period1);
    assert_eq!(continuation2["data"]["kernel"]["event"]["parent_period_id"], period1);
    let replay2 = Kernel::replay(
        &SessionJournal::open_replay(events_dir.clone(), &period2).unwrap(),
        Arc::new(ZeroClock),
    ).unwrap();
    assert_eq!(replay2.state().status, JobStatus::Completed);
    assert_eq!(replay2.state().parent_period_id.as_deref(), Some(period1.as_str()));
    assert_eq!(replay2.state().reply.as_deref(), Some("The answer is 14."));
    assert!(replay2.state().checkpoints.iter().any(|c| c.label == "job_started"));

    // ---------- Round 3: chain continues via period2's response job_id ----------
    let llm_before = services.llm_requests.lock().unwrap().len();
    let (status, raw3) = post_chat_sse(&client, &base, json!({
        "message": "And one more after that", "job_id": period2
    })).await;
    assert_eq!(status, 200, "raw={raw3}");
    let frame3 = single_data_frame(&raw3);
    let p3: Value = serde_json::from_str(frame3.strip_prefix("data:").unwrap().trim()).unwrap();
    assert_eq!(p3["done"], true, "p3={p3}");
    assert_eq!(p3["success"], true, "p3={p3}");
    let period3 = p3["period_id"].as_str().unwrap().to_string();
    assert_eq!(p3["job_id"], period3);
    assert_eq!(
        p3["replay_job_id"],
        anaphase::contract::derive_job_id("And one more after that"),
        "replay_job_id keeps the deterministic content digest on round 3"
    );
    assert_eq!(p3["parent_period_id"], period2);
    assert_eq!(live_agent_job_of(frame3).as_deref(), Some(period3.as_str()));
    assert_eq!(live_agent_reply_of(frame3).as_deref(), Some("The answer is 14."));
    assert_eq!(live_agent_model_of(frame3).as_deref(), Some("mock-model"));
    assert_eq!(live_agent_memory_of(frame3).as_deref(), Some("记忆 1 · -"));
    assert_eq!(live_agent_tools_of(frame3).as_deref(), Some("numbers ✓ 1ms"));
    let bodies3 = bodies_after(&services.llm_requests, llm_before);
    assert!(!bodies3.is_empty());
    for b in &bodies3 {
        assert!(b.contains("[previous conversation — from session event journal, oldest first]"));
        assert!(b.contains("User: What is 7 + 7?"));
        assert!(b.contains("User: Now add one more to that"));
        assert!(b.contains("Assistant: The answer is 14."));
        let first = b.find("User: What is 7 + 7?").unwrap();
        let second = b.find("User: Now add one more to that").unwrap();
        assert!(first < second, "history must be oldest-first");
        assert!(b.contains("tool numbers(expression) — test arithmetic"));
    }
    let rows3 = read_journal_rows(p3["journal_path"].as_str().unwrap());
    assert!(rows3.iter().all(|r| r.pointer("/data/kernel/schema") == Some(&json!(1))));
    let continuation3 = rows3.iter().find(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("continuation_recorded")))
        .expect("continuation_recorded row");
    assert_eq!(continuation3["data"]["resume_from"], period2);
    let replay3 = Kernel::replay(
        &SessionJournal::open_replay(events_dir.clone(), &period3).unwrap(),
        Arc::new(ZeroClock),
    ).unwrap();
    assert_eq!(replay3.state().status, JobStatus::Completed);
    assert_eq!(replay3.state().parent_period_id.as_deref(), Some(period2.as_str()));

    // Existing session reader groups the three periods into one conversation.
    let summaries = anaphase::session_events::list_periods(&events_dir, usize::MAX).unwrap();
    let groups = anaphase::session_events::group_into_conversations(summaries);
    let group = groups.iter().find(|g| g.root.as_deref() == Some(period1.as_str()))
        .unwrap_or_else(|| panic!("period1 {period1} must be a conversation root; groups={groups:?}"));
    let ids: Vec<&str> = group.periods.iter().map(|p| p.period_id.as_str()).collect();
    for pid in [&period1, &period2, &period3] {
        assert!(ids.contains(&pid.as_str()), "group must include {pid}; ids={ids:?}");
    }

    // Mind was queried for all three turns.
    let queries = services.mind_queries.lock().unwrap().clone();
    for needle in ["What is 7 + 7?", "Now add one more to that", "And one more after that"] {
        assert!(queries.iter().any(|q| q.contains(needle)), "missing Mind query for {needle}");
    }

    // ---------- Repeated identical input: unique anchors, same replay digest ----------
    let dup_message = "What is 7 + 7?";
    let expected_digest = anaphase::contract::derive_job_id(dup_message);
    let (status, raw_dup1) = post_chat_sse(&client, &base, json!({"message": dup_message})).await;
    assert_eq!(status, 200, "raw={raw_dup1}");
    let frame_dup1 = single_data_frame(&raw_dup1);
    let dup1: Value = serde_json::from_str(frame_dup1.strip_prefix("data:").unwrap().trim()).unwrap();
    assert_eq!(dup1["done"], true, "dup1={dup1}");
    let dup_pid1 = dup1["period_id"].as_str().unwrap().to_string();
    let dup_job1 = dup1["job_id"].as_str().unwrap().to_string();
    assert_eq!(dup_job1, dup_pid1, "duplicate 1 response job_id is its unique period id");
    assert_eq!(dup1["replay_job_id"], expected_digest, "duplicate 1 keeps derived digest in replay_job_id");
    assert!(dup1["parent_period_id"].is_null(), "duplicate 1 is a fresh root");
    assert_eq!(live_agent_job_of(frame_dup1).as_deref(), Some(dup_pid1.as_str()));
    assert_eq!(live_agent_reply_of(frame_dup1).as_deref(), Some("The answer is 14."));

    let (status, raw_dup2) = post_chat_sse(&client, &base, json!({"message": dup_message})).await;
    assert_eq!(status, 200, "raw={raw_dup2}");
    let frame_dup2 = single_data_frame(&raw_dup2);
    let dup2: Value = serde_json::from_str(frame_dup2.strip_prefix("data:").unwrap().trim()).unwrap();
    assert_eq!(dup2["done"], true, "dup2={dup2}");
    let dup_pid2 = dup2["period_id"].as_str().unwrap().to_string();
    let dup_job2 = dup2["job_id"].as_str().unwrap().to_string();
    assert_eq!(dup_job2, dup_pid2, "duplicate 2 response job_id is its unique period id");
    assert_ne!(dup_pid2, dup_pid1, "same input produces distinct period ids");
    assert_ne!(dup_job2, dup_job1, "same input produces distinct response anchors");
    assert_eq!(dup2["replay_job_id"], expected_digest, "duplicate 2 keeps the same derived digest");
    assert_eq!(dup2["replay_job_id"], dup1["replay_job_id"], "replay digest repeats while job_id does not");
    assert!(dup2["parent_period_id"].is_null(), "duplicate 2 is a fresh root");
    assert_eq!(live_agent_job_of(frame_dup2).as_deref(), Some(dup_pid2.as_str()));
    assert_eq!(live_agent_reply_of(frame_dup2).as_deref(), Some("The answer is 14."));

    let (status, raw_dup_next) = post_chat_sse(&client, &base, json!({
        "message": "Continue from the duplicate anchor", "job_id": dup_job2
    })).await;
    assert_eq!(status, 200, "raw={raw_dup_next}");
    let frame_dup_next = single_data_frame(&raw_dup_next);
    let dup_next: Value = serde_json::from_str(frame_dup_next.strip_prefix("data:").unwrap().trim()).unwrap();
    assert_eq!(dup_next["done"], true, "dup_next={dup_next}");
    assert_eq!(dup_next["success"], true, "dup_next={dup_next}");
    let dup_next_pid = dup_next["period_id"].as_str().unwrap().to_string();
    assert_ne!(dup_next_pid, dup_pid2);
    assert_eq!(dup_next["job_id"], dup_next_pid);
    assert_eq!(dup_next["parent_period_id"], dup_pid2, "next turn continues from the duplicate session anchor");
    assert_eq!(live_agent_job_of(frame_dup_next).as_deref(), Some(dup_next_pid.as_str()));

    // /v1/sessions still exposes period_id as identity and the derived digest as job_id.
    let sessions_resp = client.get(format!("{base}/v1/sessions?limit=50")).send().await.unwrap();
    assert_eq!(sessions_resp.status().as_u16(), 200);
    let sessions_json: Value = sessions_resp.json().await.unwrap();
    let dup_summaries: Vec<&Value> = sessions_json["periods"].as_array().unwrap().iter()
        .filter(|p| p["period_id"] == dup_pid1.as_str() || p["period_id"] == dup_pid2.as_str())
        .collect();
    assert_eq!(dup_summaries.len(), 2, "both duplicate periods are listed; sessions={sessions_json}");
    assert_ne!(dup_summaries[0]["period_id"], dup_summaries[1]["period_id"]);
    assert_eq!(dup_summaries[0]["job_id"], expected_digest, "/v1/sessions job_id remains the derived digest");
    assert_eq!(dup_summaries[1]["job_id"], expected_digest, "/v1/sessions job_id repeats for duplicate input");

    // /v1/runtime/period exposes the documented read-only input/parent fields.
    let resp = client.get(format!("{base}/v1/runtime/period?id={dup_pid2}")).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let inspected: Value = resp.json().await.unwrap();
    assert_eq!(inspected["ok"], true);
    assert_eq!(inspected["status"], "kernel");
    assert_eq!(inspected["period_id"], dup_pid2);
    assert_eq!(inspected["legacy_read_only"], false);
    assert_eq!(inspected["input"], dup_message);
    assert!(inspected["parent_period_id"].is_null());
    let resp = client.get(format!("{base}/v1/runtime/period?id={dup_next_pid}")).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let inspected_next: Value = resp.json().await.unwrap();
    assert_eq!(inspected_next["input"], "Continue from the duplicate anchor");
    assert_eq!(inspected_next["parent_period_id"], dup_pid2);

    // ---------- Legacy period stays read-only byte-identical ----------
    let legacy_pid = try_allocate_period_id("run-1e6a0c", 1_700_000_500).unwrap();
    let legacy_path = events_dir.join(format!("{legacy_pid}.events.jsonl"));
    {
        let mut stream = SessionEventStream::open(events_dir.clone(), &legacy_pid, "run-legacyjob", Redaction::new(vec![])).unwrap();
        stream.emit("2026-12-30T00:00:00Z", EventType::TurnStart, json!({"job_id": "run-legacyjob"})).unwrap();
        stream.emit("2026-12-30T00:00:01Z", EventType::TurnEnd, json!({"verdict": "Met"})).unwrap();
    }
    let legacy_bytes = std::fs::read(&legacy_path).unwrap();
    let llm_before = services.llm_requests.lock().unwrap().len();
    let traces_before = services.tentacle_probe.captured_trace_ids.all().len();
    let (status, body) = post_chat(&client, &base, json!({"message": "resume old", "job_id": legacy_pid})).await;
    assert_eq!(status, 409, "body={body}");
    assert_eq!(body["error"], "legacy_read_only");
    assert_eq!(body["legacy_read_only"], true);
    assert!(body["detail"].as_str().unwrap_or("").contains("MissingKernelPayload"));
    assert_eq!(std::fs::read(&legacy_path).unwrap(), legacy_bytes, "legacy bytes unchanged");
    assert_eq!(services.llm_requests.lock().unwrap().len(), llm_before);
    assert_eq!(services.tentacle_probe.captured_trace_ids.all().len(), traces_before);

    let _ = child.kill().await;
    let _out = child.wait_with_output().await.unwrap();
}

// ---------- Test 1d: parent_unreadable is a named 409 with zero side effects ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_chat_parent_unreadable_is_named_409_with_zero_side_effects() {
    let dir = temp_dir("parent-unreadable");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let bad_job = "run-deadbeef";
    let bad_pid = try_allocate_period_id(bad_job, 1_700_000_000).unwrap();
    {
        let mut stream = SessionEventStream::open(
            events_dir.clone(), &bad_pid, bad_job, Redaction::new(vec![]),
        ).unwrap();
        stream.emit("2026-12-30T00:00:00Z", EventType::TurnStart, json!({
            "job_id": bad_job,
            "kernel": {
                "schema": 999,
                "event": {"kind": "job_started", "job_id": bad_job, "at": 1700000000u64}
            }
        })).unwrap();
    }
    let services = spawn_services(
        MockTentacle::new().with_tool("numbers", r#"{"series":[7,7]}"#),
    ).await;
    let port = free_port();
    let config_path = write_config(
        &dir, port, &events_dir, &services.mind_url, &services.tentacle_url,
        &services.llm_url, &services.flowmodus_url, &services.tuck_url,
    );
    let (mut child, base, client) = start_foundation_binary(&config_path, &services.audit_url, port).await;
    let snapshot = || (
        event_file_count(&events_dir),
        services.llm_requests.lock().unwrap().len(),
        gate_decision_count(&services.gate_requests),
        services.audit_requests.lock().unwrap().len(),
        services.flowmodus_requests.lock().unwrap().len(),
        services.tentacle_probe.manifest_calls(),
        services.tentacle_probe.captured_trace_ids.all().len(),
    );
    let before = snapshot();
    let (status, body) = post_chat(&client, &base, json!({
        "message": "resume unreadable kernel period", "job_id": bad_pid
    })).await;
    assert_eq!(status, 409, "body={body}");
    assert_eq!(body["runtime"], "foundation");
    assert_eq!(body["done"], false);
    assert_eq!(body["success"], false);
    assert_eq!(body["legacy_read_only"], false);
    assert_eq!(body["error"], "parent_unreadable", "body={body}");
    assert_eq!(body["period_id"], bad_pid);
    assert!(body["detail"].as_str().unwrap_or("").contains("UnsupportedSchema"), "body={body}");
    assert_eq!(snapshot(), before, "parent_unreadable rejection must cause zero side effects");
    let _ = child.kill().await;
    let _out = child.wait_with_output().await.unwrap();
}

// ---------- Test 2: synthetic HITL approver over the same runtime path ----------

struct FixedClock(u64);
impl Clock for FixedClock { fn now(&self) -> u64 { self.0 } }

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runtime_hitl_outcomes_keep_closed_set_and_only_allow_executes() {
    let dir = temp_dir("hitl");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let (mind_url, _) = spawn_mock_mind().await;
    let tentacle_mock = MockTentacle::new().with_tool("rm", r#"{"removed":true}"#);
    let (tentacle_url, captured_traces, shutdown_tx, handle) = spawn_mock_tentacle(tentacle_mock).await;
    common::keep_mock_alive(shutdown_tx);
    std::mem::forget(handle);
    let llm_state = LlmState { mode: Arc::new(Mutex::new(LlmMode::SuccessHighRisk)), aba_index: Arc::new(Mutex::new(0)) };
    let (llm_url, _) = spawn_http(llm_handler(llm_state)).await;
    let gate_state = GateState { mode: Arc::new(Mutex::new(GateMode::Pass)) };
    let (tuck_url, gate_requests) = spawn_http(tuck_handler(gate_state)).await;
    let outcomes = [
        (ApprovalOutcome::AllowedOnce, None, "allowed_once"),
        (ApprovalOutcome::Rejected, Some("blocked: hitl_rejected:"), "rejected"),
        (ApprovalOutcome::Cancelled, Some("blocked: hitl_cancelled:"), "cancelled"),
        (ApprovalOutcome::Unavailable, Some("blocked: hitl_unavailable:"), "unavailable"),
    ];
    for (i, (outcome, expected_block, label)) in outcomes.into_iter().enumerate() {
        let mut cfg = AnaphaseConfig::default();
        cfg.reasoning_endpoint = Some(llm_url.clone());
        cfg.reasoning_model = Some("mock-model".into());
        let mind = GrpcMindAdapter::new(&mind_url, Default::default()).await.unwrap();
        let reason = HttpReasoningAdapter::new(&cfg, None);
        let tentacle = GrpcTentacleAdapter::new(&tentacle_url, common::tentacle_credential()).await.unwrap();
        let hitl = HITLApprover::new(Arc::new(move |_cmd: &str, _args: &[String]| outcome));
        let gate = HttpSecurityGate::new(&format!("{tuck_url}/v1/security/gate"), Duration::from_millis(800));
        let control = ControlChain {
            route: None,
            hitl,
            gate: Some(Arc::new(gate)),
            scope: "anaphase".into(),
            max_rounds: 3,
        };
        let runtime = FoundationRuntime::new(
            Arc::new(mind),
            Arc::new(reason),
            Arc::new(TentacleAction::new(tentacle)),
            events_dir.clone(),
            Redaction::new(vec![]),
            Arc::new(FixedClock(1_800_000_000 + i as u64)),
            BTreeMap::from([("identity".to_string(), "synthetic-caller".to_string())]),
        ).with_control(control);
        let before = captured_traces.all().len();
        let gate_before = gate_decision_count(&gate_requests);
        let report = runtime.run_task(TaskRequest { input: format!("remove case {i}") }).await.unwrap();
        let rows = read_journal_rows(&report.journal_path);
        let safety = rows.iter().find(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("safety_checked"))).expect("safety row");
        assert_eq!(safety["data"]["kernel"]["event"]["high_risk"], true);
        assert_eq!(safety["data"]["kernel"]["event"]["hitl_outcome"], label);
        assert_eq!(safety["data"]["kernel"]["event"]["audit_outcome"], "moved_to_tuck_gate");
        match expected_block {
            None => {
                assert_eq!(report.status, JobStatus::Completed, "report={report:?}");
                assert_eq!(captured_traces.all().len(), before + 1, "approved high-risk reaches Tentacle once");
                assert_eq!(gate_decision_count(&gate_requests), gate_before + 1);
                assert_eq!(safety["data"]["kernel"]["event"]["cleared"], true);
            }
            Some(prefix) => {
                assert_eq!(report.status, JobStatus::Failed);
                assert!(report.failure_reason.as_deref().unwrap_or("").starts_with(prefix), "report={report:?}");
                assert_eq!(captured_traces.all().len(), before, "blocked high-risk never reaches Tentacle");
                assert_eq!(gate_decision_count(&gate_requests), gate_before, "HITL block stops before Tuck check");
                assert_eq!(safety["data"]["kernel"]["event"]["cleared"], false);
            }
        }
        let inspected = inspect_period(&events_dir, &report.period_id).unwrap();
        assert_eq!(inspected.status, "kernel");
    }
}

// ---------- R2-C2: Foundation single Tuck gate boundary ----------

struct C2Run {
    report: anaphase::runtime::TaskReport,
    rows: Vec<Value>,
    gate_before: usize,
    gate_after: usize,
    tentacle_before: usize,
    tentacle_after: usize,
}

async fn run_c2_runtime(
    tag: &str,
    gate_mode: GateMode,
    include_gate: bool,
    hitl: HITLApprover,
    llm_mode: LlmMode,
) -> C2Run {
    let dir = temp_dir(tag);
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let (mind_url, _) = spawn_mock_mind().await;
    let high_risk = matches!(llm_mode, LlmMode::SuccessHighRisk);
    let (tool, data) = if high_risk { ("rm", r#"{"removed":true}"#) } else { ("numbers", r#"{"series":[7,7]}"#) };
    let tentacle_mock = MockTentacle::new().with_tool(tool, data);
    let (tentacle_url, captured_traces, shutdown_tx, handle) = spawn_mock_tentacle(tentacle_mock).await;
    common::keep_mock_alive(shutdown_tx);
    std::mem::forget(handle);
    let llm_state = LlmState { mode: Arc::new(Mutex::new(llm_mode)), aba_index: Arc::new(Mutex::new(0)) };
    let (llm_url, _) = spawn_http(llm_handler(llm_state)).await;
    let gate_state = GateState { mode: Arc::new(Mutex::new(gate_mode)) };
    let (tuck_url, gate_requests) = spawn_http(tuck_handler(gate_state)).await;
    let mut cfg = AnaphaseConfig::default();
    cfg.reasoning_endpoint = Some(llm_url);
    cfg.reasoning_model = Some("mock-model".into());
    let mind = GrpcMindAdapter::new(&mind_url, Default::default()).await.unwrap();
    let reason = HttpReasoningAdapter::new(&cfg, None);
    let tentacle = GrpcTentacleAdapter::new(&tentacle_url, common::tentacle_credential()).await.unwrap();
    let gate: Option<Arc<dyn anaphase::security::SecurityGate>> = if include_gate {
        Some(Arc::new(HttpSecurityGate::new(&format!("{tuck_url}/v1/security/gate"), Duration::from_millis(800))))
    } else {
        None
    };
    let control = ControlChain { route: None, hitl, gate, scope: "anaphase".into(), max_rounds: 3 };
    let runtime = FoundationRuntime::new(
        Arc::new(mind),
        Arc::new(reason),
        Arc::new(TentacleAction::new(tentacle)),
        events_dir,
        Redaction::new(vec![]),
        Arc::new(FixedClock(1_800_000_100)),
        BTreeMap::from([("identity".to_string(), "synthetic-caller".to_string())]),
    )
    .with_control(control);
    let gate_before = gate_decision_count(&gate_requests);
    let tentacle_before = captured_traces.all().len();
    let input = if high_risk { "please remove things" } else { "What is 7 + 7?" };
    let report = runtime.run_task(TaskRequest { input: input.to_string() }).await.unwrap();
    let rows = read_journal_rows(&report.journal_path);
    let gate_after = gate_decision_count(&gate_requests);
    let tentacle_after = captured_traces.all().len();
    println!(
        "C2[{tag}] gate_calls={gate_before}->{gate_after} tentacle_calls={tentacle_before}->{tentacle_after} status={:?} reason={:?}",
        report.status, report.failure_reason
    );
    C2Run {
        report,
        rows,
        gate_before,
        gate_after,
        tentacle_before,
        tentacle_after,
    }
}

fn event<'a>(rows: &'a [Value], kind: &str) -> &'a Value {
    rows.iter()
        .find(|r| r.pointer("/data/kernel/event/kind") == Some(&json!(kind)))
        .unwrap_or_else(|| panic!("missing kernel event {kind}"))
}

fn assert_blocked_before_tentacle(run: &C2Run, prefix: &str) {
    assert_eq!(run.report.status, JobStatus::Failed, "report={:?}", run.report);
    let reason = run.report.failure_reason.as_deref().unwrap_or("");
    assert!(reason.starts_with(prefix), "expected {prefix:?}, got {reason:?}");
    assert_eq!(run.tentacle_after, run.tentacle_before, "blocked call must not execute Tentacle");
    assert!(
        run.rows.iter().any(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("step_blocked"))),
        "blocked call must journal step_blocked"
    );
    for kind in ["step_started", "step_finished"] {
        assert!(
            !run.rows.iter().any(|r| r.pointer("/data/kernel/event/kind") == Some(&json!(kind))),
            "blocked call must not emit {kind}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hitl_rejected_blocks_before_tuck_gate() {
    let hitl = HITLApprover::new(Arc::new(|_cmd: &str, _args: &[String]| ApprovalOutcome::Rejected));
    let run = run_c2_runtime("c2-hitl-rejected", GateMode::Pass, true, hitl, LlmMode::SuccessHighRisk).await;
    assert_blocked_before_tentacle(&run, "blocked: hitl_rejected:");
    assert_eq!(run.gate_after, run.gate_before, "HITL rejection must stop before Tuck gate");
    let safety = event(&run.rows, "safety_checked");
    assert_eq!(safety["data"]["kernel"]["event"]["hitl_outcome"], "rejected");
    assert_eq!(safety["data"]["kernel"]["event"]["cleared"], false);
    assert_eq!(safety["data"]["kernel"]["event"]["audit_outcome"], "moved_to_tuck_gate");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hitl_unavailable_blocks_before_tuck_gate() {
    let run = run_c2_runtime("c2-hitl-unavailable", GateMode::Pass, true, HITLApprover::default(), LlmMode::SuccessHighRisk).await;
    assert_blocked_before_tentacle(&run, "blocked: hitl_unavailable:");
    assert_eq!(run.gate_after, run.gate_before, "unavailable HITL must stop before Tuck gate");
    let safety = event(&run.rows, "safety_checked");
    assert_eq!(safety["data"]["kernel"]["event"]["hitl_outcome"], "unavailable");
    assert_eq!(safety["data"]["kernel"]["event"]["audit_outcome"], "moved_to_tuck_gate");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tuck_reject_reason_preserves_rule_id() {
    let run = run_c2_runtime("c2-reject-rule", GateMode::RejectRule, true, HITLApprover::default(), LlmMode::SuccessNumbers).await;
    assert_blocked_before_tentacle(&run, "blocked: gate_reject:");
    let reason = run.report.failure_reason.as_deref().unwrap_or("");
    assert!(reason.contains("rule=deny-numbers"), "Tuck rule id must survive: {reason:?}");
    assert_eq!(run.gate_after, run.gate_before + 1);
    let gate = event(&run.rows, "security_gate_checked");
    assert_eq!(gate["data"]["kernel"]["event"]["verdict"], "reject");
    assert_eq!(gate["data"]["kernel"]["event"]["permits"], false);
    assert!(gate["data"]["kernel"]["event"]["reason"].as_str().unwrap_or("").contains("rule=deny-numbers"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tuck_gate_hitl_required_blocks() {
    let run = run_c2_runtime("c2-gate-hitl-required", GateMode::HitlRequired, true, HITLApprover::default(), LlmMode::SuccessNumbers).await;
    assert_blocked_before_tentacle(&run, "blocked: gate_hitl_required:");
    assert_eq!(run.gate_after, run.gate_before + 1);
    let gate = event(&run.rows, "security_gate_checked");
    assert_eq!(gate["data"]["kernel"]["event"]["verdict"], "hitl_required");
    assert_eq!(gate["data"]["kernel"]["event"]["permits"], false);
}

#[test]
fn gate_observed_not_permission_blocks() {
    let observed = GateVerdict::Observed("observe-only pass".into());
    assert!(!observed.permits_as_sole_gate(), "Observed must not permit under C2");
    assert_eq!(observed.permits(), true, "legacy permits() is unchanged");
    assert!(observed
        .blocked_reason_as_sole_gate()
        .unwrap()
        .starts_with("gate_observed_not_enforcement"));
    assert!(GateVerdict::HardOverride.blocked_reason_as_sole_gate().is_some());
    assert!(!GateVerdict::HardOverride.permits_as_sole_gate());
    assert!(GateVerdict::Pass.permits_as_sole_gate());
    assert!(GateVerdict::Pass.blocked_reason_as_sole_gate().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_observe_only_true_blocks() {
    let run = run_c2_runtime("c2-observed", GateMode::Observed, true, HITLApprover::default(), LlmMode::SuccessNumbers).await;
    assert_blocked_before_tentacle(&run, "blocked: gate_observed_not_enforcement");
    assert_eq!(run.gate_after, run.gate_before + 1);
    let gate = event(&run.rows, "security_gate_checked");
    assert_eq!(gate["data"]["kernel"]["event"]["verdict"], "observed");
    assert_eq!(gate["data"]["kernel"]["event"]["permits"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hard_override_not_accepted_in_c2() {
    let run = run_c2_runtime("c2-hard-override", GateMode::HardOverride, true, HITLApprover::default(), LlmMode::SuccessNumbers).await;
    assert_blocked_before_tentacle(&run, "blocked: gate_hard_override_not_permitted");
    assert_eq!(run.gate_after, run.gate_before + 1);
    let gate = event(&run.rows, "security_gate_checked");
    assert_eq!(gate["data"]["kernel"]["event"]["verdict"], "hard_override");
    assert_eq!(gate["data"]["kernel"]["event"]["permits"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_gate_blocks_even_low_risk() {
    let run = run_c2_runtime("c2-no-gate", GateMode::Pass, false, HITLApprover::default(), LlmMode::SuccessNumbers).await;
    assert_blocked_before_tentacle(&run, "blocked: no_security_gate");
    assert_eq!(run.gate_after, run.gate_before, "no gate configured means no gate call");
    let gate = event(&run.rows, "security_gate_checked");
    assert_eq!(gate["data"]["kernel"]["event"]["presence"], "gate=none");
    assert_eq!(gate["data"]["kernel"]["event"]["verdict"], "gate_none");
    assert_eq!(gate["data"]["kernel"]["event"]["permits"], false);
    let safety = event(&run.rows, "safety_checked");
    assert_eq!(safety["data"]["kernel"]["event"]["audit_outcome"], "moved_to_tuck_gate");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tuck_gate_401_403_blocks() {
    for (mode, prefix, label) in [
        (GateMode::Status(401), "blocked: gate_auth_failed:", "auth_failed:unauthenticated"),
        (GateMode::Status(403), "blocked: gate_insufficient_scope:", "auth_failed:insufficient_scope"),
    ] {
        let run = run_c2_runtime("c2-auth", mode, true, HITLApprover::default(), LlmMode::SuccessNumbers).await;
        assert_blocked_before_tentacle(&run, prefix);
        assert_eq!(run.gate_after, run.gate_before + 1);
        let gate = event(&run.rows, "security_gate_checked");
        assert_eq!(gate["data"]["kernel"]["event"]["verdict"], label);
        assert_eq!(gate["data"]["kernel"]["event"]["permits"], false);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tuck_gate_unavailable_blocks() {
    let run = run_c2_runtime("c2-gate-503", GateMode::Status(503), true, HITLApprover::default(), LlmMode::SuccessNumbers).await;
    assert_blocked_before_tentacle(&run, "blocked: gate_unavailable");
    assert_eq!(run.gate_after, run.gate_before + 1);
    let gate = event(&run.rows, "security_gate_checked");
    assert_eq!(gate["data"]["kernel"]["event"]["verdict"], "gate_unavailable");
    assert_eq!(gate["data"]["kernel"]["event"]["permits"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tuck_gate_malformed_response_blocks() {
    let run = run_c2_runtime("c2-gate-malformed", GateMode::Malformed, true, HITLApprover::default(), LlmMode::SuccessNumbers).await;
    assert_blocked_before_tentacle(&run, "blocked: gate_unavailable");
    assert_eq!(run.gate_after, run.gate_before + 1);
    let gate = event(&run.rows, "security_gate_checked");
    assert_eq!(gate["data"]["kernel"]["event"]["verdict"], "gate_unavailable");
    assert_eq!(gate["data"]["kernel"]["event"]["permits"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn safety_audit_url_unset_or_set_cannot_permit_foundation_tool() {
    struct EnvGuard;
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            std::env::remove_var("ANAPHASE_SAFETY_AUDIT_URL");
        }
    }
    let _guard = EnvGuard;
    let dir = temp_dir("c2-safety-env");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let (mind_url, _) = spawn_mock_mind().await;
    let tentacle_mock = MockTentacle::new().with_tool("numbers", r#"{"series":[7,7]}"#);
    let (tentacle_url, captured_traces, shutdown_tx, handle) = spawn_mock_tentacle(tentacle_mock).await;
    common::keep_mock_alive(shutdown_tx);
    std::mem::forget(handle);
    let llm_state = LlmState { mode: Arc::new(Mutex::new(LlmMode::SuccessNumbers)), aba_index: Arc::new(Mutex::new(0)) };
    let (llm_url, _) = spawn_http(llm_handler(llm_state)).await;
    let gate_state = GateState { mode: Arc::new(Mutex::new(GateMode::RejectRule)) };
    let (tuck_url, _) = spawn_http(tuck_handler(gate_state.clone())).await;
    let audit_state = AuditState { mode: Arc::new(Mutex::new(AuditMode::Allow)) };
    let (audit_url, audit_requests) = spawn_http(audit_handler(audit_state)).await;
    std::env::set_var("ANAPHASE_SAFETY_AUDIT_URL", format!("{audit_url}/audit"));

    let make_runtime = |tag: &str| {
        let events = events_dir.join(tag);
        std::fs::create_dir_all(&events).unwrap();
        let cfg = {
            let mut cfg = AnaphaseConfig::default();
            cfg.reasoning_endpoint = Some(llm_url.clone());
            cfg.reasoning_model = Some("mock-model".into());
            cfg
        };
        let reason = HttpReasoningAdapter::new(&cfg, None);
        let control = ControlChain {
            route: None,
            hitl: HITLApprover::default(),
            gate: Some(Arc::new(HttpSecurityGate::new(&format!("{tuck_url}/v1/security/gate"), Duration::from_millis(800)))),
            scope: "anaphase".into(),
            max_rounds: 3,
        };
        (events, cfg, reason, control)
    };

    // Set to an allow-returning local audit endpoint: a Tuck reject must block.
    let (events, cfg, reason, control) = make_runtime("set-reject");
    let mind = GrpcMindAdapter::new(&mind_url, Default::default()).await.unwrap();
    let tentacle = GrpcTentacleAdapter::new(&tentacle_url, common::tentacle_credential()).await.unwrap();
    let runtime = FoundationRuntime::new(
        Arc::new(mind),
        Arc::new(reason),
        Arc::new(TentacleAction::new(tentacle)),
        events,
        Redaction::new(vec![]),
        Arc::new(FixedClock(1_800_000_200)),
        BTreeMap::new(),
    )
    .with_control(control);
    let before = captured_traces.all().len();
    let report = runtime.run_task(TaskRequest { input: "What is 7 + 7?".into() }).await.unwrap();
    assert_eq!(report.status, JobStatus::Failed);
    assert!(report.failure_reason.as_deref().unwrap_or("").starts_with("blocked: gate_reject:"));
    assert_eq!(captured_traces.all().len(), before);
    assert_eq!(audit_requests.lock().unwrap().len(), 0, "env target must not be called");
    let _ = cfg;

    // Tuck pass with the same env still executes (the permit comes from Tuck).
    *gate_state.mode.lock().unwrap() = GateMode::Pass;
    let (events, cfg, reason, control) = make_runtime("set-pass");
    let mind = GrpcMindAdapter::new(&mind_url, Default::default()).await.unwrap();
    let tentacle = GrpcTentacleAdapter::new(&tentacle_url, common::tentacle_credential()).await.unwrap();
    let runtime = FoundationRuntime::new(
        Arc::new(mind),
        Arc::new(reason),
        Arc::new(TentacleAction::new(tentacle)),
        events,
        Redaction::new(vec![]),
        Arc::new(FixedClock(1_800_000_201)),
        BTreeMap::new(),
    )
    .with_control(control);
    let report = runtime.run_task(TaskRequest { input: "What is 7 + 7?".into() }).await.unwrap();
    assert_eq!(report.status, JobStatus::Completed, "report={report:?}");
    assert_eq!(captured_traces.all().len(), before + 1);
    assert_eq!(audit_requests.lock().unwrap().len(), 0);
    let _ = cfg;

    // Unset + Tuck reject still blocks.
    std::env::remove_var("ANAPHASE_SAFETY_AUDIT_URL");
    *gate_state.mode.lock().unwrap() = GateMode::RejectRule;
    let (events, cfg, reason, control) = make_runtime("unset-reject");
    let mind = GrpcMindAdapter::new(&mind_url, Default::default()).await.unwrap();
    let tentacle = GrpcTentacleAdapter::new(&tentacle_url, common::tentacle_credential()).await.unwrap();
    let runtime = FoundationRuntime::new(
        Arc::new(mind),
        Arc::new(reason),
        Arc::new(TentacleAction::new(tentacle)),
        events,
        Redaction::new(vec![]),
        Arc::new(FixedClock(1_800_000_202)),
        BTreeMap::new(),
    )
    .with_control(control);
    let report = runtime.run_task(TaskRequest { input: "What is 7 + 7?".into() }).await.unwrap();
    assert_eq!(report.status, JobStatus::Failed);
    assert!(report.failure_reason.as_deref().unwrap_or("").starts_with("blocked: gate_reject:"));
    assert_eq!(captured_traces.all().len(), before + 1);
    let _ = cfg;
}

// ---------- Real binaries E2E: real Anaphase + real Tentacle + real Tuck gate ----------

fn real_binary(env_name: &str, relative: &str) -> String {
    std::env::var(env_name).unwrap_or_else(|_| {
        format!("{}/{}", env!("CARGO_MANIFEST_DIR"), relative)
    })
}

fn spawn_logged(
    bin: &str,
    args: &[String],
    log_dir: &Path,
    name: &str,
) -> (std::process::Child, PathBuf, PathBuf) {
    let out_path = log_dir.join(format!("{name}.stdout.log"));
    let err_path = log_dir.join(format!("{name}.stderr.log"));
    let out = std::fs::File::create(&out_path).unwrap();
    let err = std::fs::File::create(&err_path).unwrap();
    let child = std::process::Command::new(bin)
        .args(args)
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err))
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {bin}: {e}"));
    (child, out_path, err_path)
}

async fn wait_tcp_port(port: u16, what: &str) {
    for _ in 0..100 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what} did not listen on 127.0.0.1:{port}");
}

fn write_real_tuck_config(dir: &Path, port: u16, gate_secret: &str) -> PathBuf {
    write_real_tuck_config_with_anchor(dir, port, gate_secret, None)
}

fn write_real_tuck_config_with_anchor(dir: &Path, port: u16, gate_secret: &str, anchor_key: Option<&Path>) -> PathBuf {
    use sha2::{Digest, Sha256};
    let hash: String = Sha256::digest(gate_secret.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let rules = dir.join("tuck-access-rules.json");
    std::fs::write(
        &rules,
        r#"[{"id":"allow-numbers-anaphase","scope":"anaphase","capability":"numbers","effect":"allow"}]"#,
    )
    .unwrap();
    let anchor = match anchor_key {
        Some(key) => format!("audit_anchor_every = 1\naudit_anchor_key = \"{}\"\n", key.display()),
        None => String::new(),
    };
    let config = format!(
        r#"[server]
host = "127.0.0.1"
port = {port}

[log]
level = "info"
format = "text"

[audit]
enabled = false
log_path = "{}"

[gateway]
enabled = true
upstream = "http://127.0.0.1:9/v1"
api_key = "{}"
audit_path = "{}"
access_rules_path = "{}"
access_observe_only = false
{anchor}

[[gateway.gate_auth_keys]]
key_id = "anaphase-e2e"
principal = "anaphase"
key_sha256 = "{hash}"
allowed_scopes = ["anaphase"]
not_after = "2035-01-01T00:00:00Z"
revoked = false
"#,
        dir.join("tuck-core-audit.log").display(),
        format!("synthetic-api-{}", uuid::Uuid::new_v4()),
        dir.join("tuck-gateway-audit.chain").display(),
        rules.display(),
    );
    let path = dir.join("real-tuck.toml");
    std::fs::write(&path, config).unwrap();
    path
}

fn read_log_pair(out: &Path, err: &Path) -> String {
    format!(
        "{}\n{}",
        std::fs::read_to_string(out).unwrap_or_default(),
        std::fs::read_to_string(err).unwrap_or_default()
    )
}

async fn wait_ready_or_panic(
    client: &reqwest::Client,
    base: &str,
    mut child: tokio::process::Child,
) -> tokio::process::Child {
    if wait_http_ready(client, base).await {
        return child;
    }
    let _ = child.kill().await;
    let out = child.wait_with_output().await.unwrap();
    panic!(
        "anaphase not ready at {base}; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires built helix-tentacle and Tuck binaries"]
async fn foundation_http_chat_real_tentacle_caller_key_and_real_tuck_gate() {
    let dir = temp_dir("real-e2e");
    let caller_key = common::tentacle_caller_key_value().to_string();
    let caller_secret = caller_key.split_once('.').unwrap().1.to_string();
    let gate_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let gate_token = format!("anaphase-e2e.{gate_secret}");

    let keys_path = common::write_test_caller_keys_file();
    let tentacle_port = free_port();
    let tentacle_args = vec![
        "--transport".to_string(),
        "grpc".to_string(),
        "--plugins-dir".to_string(),
        format!("{}/../helix-tentacle/fixtures", env!("CARGO_MANIFEST_DIR")),
        "--grpc-port".to_string(),
        tentacle_port.to_string(),
        "--caller-keys".to_string(),
        keys_path.display().to_string(),
    ];
    let (mut tentacle_child, tentacle_out, tentacle_err) = spawn_logged(
        &real_binary("TENTACLE_BIN", "../helix-tentacle/target/debug/tentacle"),
        &tentacle_args,
        &dir,
        "tentacle",
    );
    wait_tcp_port(tentacle_port, "real tentacle").await;
    let tentacle_url = format!("http://127.0.0.1:{tentacle_port}");

    let tuck_port = free_port();
    let tuck_config = write_real_tuck_config(&dir, tuck_port, &gate_secret);
    let tuck_args = vec!["-c".to_string(), tuck_config.display().to_string()];
    let (mut tuck_child, tuck_out, tuck_err) = spawn_logged(
        &real_binary("TUCK_BIN", "../Tuck/target/debug/tuck"),
        &tuck_args,
        &dir,
        "tuck",
    );
    wait_tcp_port(tuck_port, "real tuck").await;
    let tuck_url = format!("http://127.0.0.1:{tuck_port}");

    let (mind_url, _mind_queries) = spawn_mock_mind().await;
    let llm_state = LlmState {
        mode: Arc::new(Mutex::new(LlmMode::SuccessNumbers)),
        aba_index: Arc::new(Mutex::new(0)),
    };
    let (llm_url, llm_requests) = spawn_http(llm_handler(llm_state)).await;
    let (flowmodus_url, _flowmodus_requests) =
        spawn_http(flowmodus_handler(llm_url.clone())).await;
    let audit_state = AuditState { mode: Arc::new(Mutex::new(AuditMode::Allow)) };
    let (audit_url, audit_requests) = spawn_http(audit_handler(audit_state)).await;

    let spawn_anaphase = |name: &str, key_env: Option<&str>| {
        let sub = dir.join(name);
        std::fs::create_dir_all(&sub).unwrap();
        let events_dir = sub.join("events");
        std::fs::create_dir_all(&events_dir).unwrap();
        let port = free_port();
        let config_path = write_config(
            &sub,
            port,
            &events_dir,
            &mind_url,
            &tentacle_url,
            &llm_url,
            &flowmodus_url,
            &tuck_url,
        );
        let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_anaphase"));
        cmd.arg("--config").arg(&config_path)
            .arg("--runtime").arg("foundation")
            .env_remove("ANAPHASE_RUNTIME")
            .env_remove("ANAPHASE_SECURITY_GATE_URL")
        .env(anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED, "1")
            .env_remove("ANAPHASE_TENTACLE_CALLER_KEY_FILE")
            .env("ANAPHASE_SAFETY_AUDIT_URL", &audit_url)
            .env("ANAPHASE_SECURITY_GATE_TOKEN", &gate_token)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match key_env {
            Some(v) => { cmd.env("ANAPHASE_TENTACLE_CALLER_KEY", v); }
            None => { cmd.env_remove("ANAPHASE_TENTACLE_CALLER_KEY"); }
        }
        (cmd.spawn().unwrap(), format!("http://127.0.0.1:{port}"), events_dir, port)
    };
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // Success: real Tuck gate + real Tentacle execute via production /v1/chat.
    let (child, base, _events_dir, _port) = spawn_anaphase("success", Some(&caller_key));
    let mut child = wait_ready_or_panic(&client, &base, child).await;
    let (status, body) = post_chat(&client, &base, json!({"message": "What is 7 + 7?"})).await;
    assert_eq!(status, 200, "body={body}");
    assert_eq!(body["success"], true, "body={body}");
    assert_eq!(body["reply"], "The answer is 14.");
    let period_id = body["period_id"].as_str().unwrap().to_string();
    let journal = read_journal_rows(body["journal_path"].as_str().unwrap());
    let gate_row = journal
        .iter()
        .find(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("security_gate_checked")))
        .expect("security_gate_checked row");
    assert_eq!(gate_row["data"]["kernel"]["event"]["verdict"], "pass");
    assert_eq!(gate_row["data"]["kernel"]["event"]["permits"], true);
    let _ = child.kill().await;
    let success_out = child.wait_with_output().await.unwrap();

    let tentacle_log_after_success = read_log_pair(&tentacle_out, &tentacle_err);
    assert!(tentacle_log_after_success.contains("execute tool=numbers"),
        "real Tentacle did not execute numbers: {tentacle_log_after_success}");
    let audit_path = dir.join("tuck-gateway-audit.chain");
    let audit_after_success = std::fs::read_to_string(&audit_path).unwrap_or_default();
    assert!(audit_after_success.contains(&format!(r#""job_id":"{period_id}""#)),
        "real Tuck audit missing job {period_id}: {audit_after_success}");
    assert!(audit_after_success.contains(r#""decision":"pass""#));

    // Missing and empty key: fail-closed before Tentacle/Tuck/LLM side effects.
    let llm_before = llm_requests.lock().unwrap().len();
    let audit_before = audit_requests.lock().unwrap().len();
    let audit_rows_before = audit_after_success.lines().count();
    let mut missing_logs = String::new();
    for (name, key_env) in [("missing", None), ("empty", Some(""))] {
        let (child, base, events_dir, _port) = spawn_anaphase(name, key_env);
        let mut child = wait_ready_or_panic(&client, &base, child).await;
        let (status, body) = post_chat(&client, &base, json!({"message": "What is 7 + 7?"})).await;
        assert_eq!(status, 503, "{name} body={body}");
        assert_eq!(body["success"], false, "{name} body={body}");
        assert_eq!(body["error"], "foundation_unavailable", "{name} body={body}");
        let detail = body["detail"].as_str().unwrap_or("");
        assert!(detail.contains("tentacle_unavailable"), "{name} detail={detail}");
        assert!(detail.contains("tentacle_caller_key_missing"), "{name} detail={detail}");
        assert_eq!(event_file_count(&events_dir), 0, "{name} must not create a period");
        let _ = child.kill().await;
        let out = child.wait_with_output().await.unwrap();
        missing_logs.push_str(&format!(
            "--- anaphase {name} stdout/stderr ---\n{}\n{}\n",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        ));
    }
    assert_eq!(llm_requests.lock().unwrap().len(), llm_before, "missing/empty key must not call LLM");
    assert_eq!(audit_requests.lock().unwrap().len(), audit_before, "missing/empty key must not call safety audit");
    let audit_after = std::fs::read_to_string(&audit_path).unwrap_or_default();
    assert_eq!(audit_after.lines().count(), audit_rows_before, "missing/empty key must not add Tuck gate rows");
    assert!(!audit_after.contains("missing-key-job"));

    let _ = tentacle_child.kill();
    let _ = tentacle_child.wait();
    let _ = tuck_child.kill();
    let _ = tuck_child.wait();
    let tentacle_logs = read_log_pair(&tentacle_out, &tentacle_err);
    let tuck_logs = read_log_pair(&tuck_out, &tuck_err);
    let key_file = std::fs::read_to_string(&keys_path).unwrap_or_default();
    let all_logs = format!(
        "{tentacle_logs}\n{tuck_logs}\n{key_file}\n{audit_after}\n{}\n{}\n{}",
        String::from_utf8_lossy(&success_out.stdout),
        String::from_utf8_lossy(&success_out.stderr),
        missing_logs,
    );
    for secret in [caller_secret.as_str(), gate_secret.as_str()] {
        assert!(!all_logs.contains(secret), "secret leaked into real E2E logs");
    }
    assert!(!all_logs.contains("Bearer "), "Authorization header leaked into real E2E logs");
    println!("--- REAL ANAPHASE + TENTACLE + TUCK E2E LOGS (secret-scan clean) ---");
    println!("{all_logs}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires built helix-tentacle and Tuck binaries; local loopback only"]
async fn foundation_local_tuck_tentacle_toolchain_requires_hitl_and_gate_pass() {
    let dir = temp_dir("c2-real-toolchain");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let caller_key = common::tentacle_caller_key_value().to_string();
    let caller_secret = caller_key.split_once('.').unwrap().1.to_string();
    let keys_path = common::write_test_caller_keys_file();

    let tentacle_port = free_port();
    let (mut tentacle_child, tentacle_out, tentacle_err) = spawn_logged(
        &real_binary("TENTACLE_BIN", "../helix-tentacle/target/debug/tentacle"),
        &[
            "--transport".into(),
            "grpc".into(),
            "--plugins-dir".into(),
            format!("{}/../helix-tentacle/fixtures", env!("CARGO_MANIFEST_DIR")),
            "--grpc-port".into(),
            tentacle_port.to_string(),
            "--caller-keys".into(),
            keys_path.display().to_string(),
        ],
        &dir,
        "tentacle",
    );
    wait_tcp_port(tentacle_port, "real tentacle").await;
    let tentacle_url = format!("http://127.0.0.1:{tentacle_port}");

    let tuck_port = free_port();
    let gate_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let gate_token = format!("anaphase-e2e.{gate_secret}");
    let tuck_config = write_real_tuck_config(&dir, tuck_port, &gate_secret);
    let tuck_bin = real_binary("TUCK_BIN", "../Tuck/target/debug/tuck");
    let (mut tuck_child, tuck_out, tuck_err) = spawn_logged(
        &tuck_bin,
        &["-c".into(), tuck_config.display().to_string()],
        &dir,
        "tuck",
    );
    wait_tcp_port(tuck_port, "real tuck").await;
    let tuck_url = format!("http://127.0.0.1:{tuck_port}");

    let (mind_url, _) = spawn_mock_mind().await;
    let llm_state = LlmState { mode: Arc::new(Mutex::new(LlmMode::SuccessNumbers)), aba_index: Arc::new(Mutex::new(0)) };
    let (llm_url, _) = spawn_http(llm_handler(llm_state)).await;
    let (flowmodus_url, _) = spawn_http(flowmodus_handler(llm_url.clone())).await;
    // A local allow-returning safety-audit fixture is deliberately configured:
    // Foundation C2 must not call it and it must not gate the tool.
    let audit_state = AuditState { mode: Arc::new(Mutex::new(AuditMode::Allow)) };
    let (audit_url, audit_requests) = spawn_http(audit_handler(audit_state)).await;

    let port = free_port();
    let config_path = write_config(&dir, port, &events_dir, &mind_url, &tentacle_url, &llm_url, &flowmodus_url, &tuck_url);
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_anaphase"))
        .arg("--config").arg(&config_path)
        .arg("--runtime").arg("foundation")
        .env_remove("ANAPHASE_RUNTIME")
        .env_remove("ANAPHASE_SECURITY_GATE_URL")
        .env_remove("ANAPHASE_TUCK_CONFIG")
        .env_remove("ANAPHASE_TENTACLE_CALLER_KEY_FILE")
        .env(anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED, "1")
        .env("ANAPHASE_SAFETY_AUDIT_URL", &audit_url)
        .env("ANAPHASE_SECURITY_GATE_TOKEN", &gate_token)
        .env("ANAPHASE_TENTACLE_CALLER_KEY", &caller_key)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut child = wait_ready_or_panic(&client, &base, child).await;

    // Side-effect readings BEFORE the governed tool call: no local audit
    // request, no Tentacle execution, and the Tuck chain row count is the
    // baseline for the post-call delta.
    let audit_before = audit_requests.lock().unwrap().len();
    let tentacle_execs_before = read_log_pair(&tentacle_out, &tentacle_err).matches("execute tool=numbers").count();
    assert_eq!(audit_before, 0, "no local safety-audit request before the turn");
    assert_eq!(tentacle_execs_before, 0, "no Tentacle execution before the turn");
    let chain = dir.join("tuck-gateway-audit.chain");
    let chain_rows_before = std::fs::read_to_string(&chain).unwrap_or_default().lines().filter(|l| !l.trim().is_empty()).count();

    let (status, body) = post_chat(&client, &base, json!({"message": "What is 7 + 7?"})).await;
    assert_eq!(status, 200, "body={body}");
    assert_eq!(body["success"], true, "body={body}");
    assert_eq!(body["reply"], "The answer is 14.");
    let period_id = body["period_id"].as_str().unwrap().to_string();
    let rows = read_journal_rows(body["journal_path"].as_str().unwrap());
    let safety = event(&rows, "safety_checked");
    assert_eq!(safety["data"]["kernel"]["event"]["high_risk"], false);
    assert_eq!(safety["data"]["kernel"]["event"]["hitl_outcome"], "allowed_once");
    assert_eq!(safety["data"]["kernel"]["event"]["cleared"], true);
    assert_eq!(safety["data"]["kernel"]["event"]["audit_outcome"], "moved_to_tuck_gate");
    let gate = event(&rows, "security_gate_checked");
    assert_eq!(gate["data"]["kernel"]["event"]["verdict"], "pass");
    assert_eq!(gate["data"]["kernel"]["event"]["permits"], true);
    assert!(rows.iter().any(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("step_finished"))));
    assert!(rows.iter().any(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("job_completed"))));
    let audit_after = audit_requests.lock().unwrap().len();
    assert_eq!(audit_after, 0, "Foundation C2 must not call local safety audit");

    let chain_rows_after = std::fs::read_to_string(&chain).unwrap_or_default().lines().filter(|l| !l.trim().is_empty()).count();
    assert_eq!(chain_rows_after, chain_rows_before + 1, "exactly one new Tuck chain row for the governed call");
    let chain_rows: Vec<Value> = std::fs::read_to_string(&chain)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect();
    let gate_rows: Vec<&Value> = chain_rows
        .iter()
        .filter(|r| r["payload"]["source"] == "security_gate")
        .collect();
    let for_period: Vec<&&Value> = gate_rows
        .iter()
        .filter(|r| r["payload"]["job_id"] == period_id.as_str())
        .collect();
    assert_eq!(for_period.len(), 1, "exactly one Tuck gate audit row for the period: {gate_rows:?}");
    assert_eq!(for_period[0]["payload"]["decision"], "pass");
    assert_eq!(for_period[0]["payload"]["tool"], "numbers");
    let verify = std::process::Command::new(&tuck_bin)
        .args(["--verify-chain", chain.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        verify.status.success(),
        "Tuck chain verify failed: {} {}",
        String::from_utf8_lossy(&verify.stdout),
        String::from_utf8_lossy(&verify.stderr)
    );

    let tentacle_logs = read_log_pair(&tentacle_out, &tentacle_err);
    let tentacle_execs_after = tentacle_logs.matches("execute tool=numbers").count();
    assert_eq!(tentacle_execs_after, tentacle_execs_before + 1, "real Tentacle must execute numbers exactly once");
    println!(
        "REAL C2 toolchain: local_audit_requests={audit_before}->{audit_after} tentacle_execs={tentacle_execs_before}->{tentacle_execs_after} tuck_chain_rows={chain_rows_before}->{chain_rows_after} gate_rows_for_period={} verify_ok=true",
        for_period.len()
    );
    let _ = child.kill().await;
    let out = child.wait_with_output().await.unwrap();
    let _ = tentacle_child.kill();
    let _ = tentacle_child.wait();
    let _ = tuck_child.kill();
    let _ = tuck_child.wait();
    let tuck_logs = read_log_pair(&tuck_out, &tuck_err);
    let all_logs = format!(
        "{tentacle_logs}\n{tuck_logs}\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    for secret in [caller_secret.as_str(), gate_secret.as_str()] {
        assert!(!all_logs.contains(secret), "secret leaked in C2 real toolchain logs");
    }
    assert!(!all_logs.contains("Bearer "), "Authorization header leaked in C2 real toolchain logs");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires built Tuck binary with anchor; local loopback only"]
async fn b17_probe_remains_governed_with_shared_chain() {
    let dir = temp_dir("c2-b17-shared");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let tuck_bin = real_binary("TUCK_BIN", "../Tuck/target/debug/tuck");

    let anchor_home = dir.join("anchor-home");
    std::fs::create_dir_all(&anchor_home).unwrap();
    let init = std::process::Command::new(&tuck_bin)
        .arg("--init")
        .env("TUCK_HOME", &anchor_home)
        .output()
        .expect("tuck --init");
    assert!(init.status.success(), "tuck --init failed: {}", String::from_utf8_lossy(&init.stderr));
    let anchor_key = anchor_home.join("keys").join("private_key.hex");
    let anchor_pub = anchor_home.join("keys").join("public_key.hex");
    assert!(anchor_key.exists() && anchor_pub.exists(), "anchor key files missing");

    let tuck_port = free_port();
    let gate_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let gate_token = format!("anaphase-e2e.{gate_secret}");
    let tuck_config = write_real_tuck_config_with_anchor(&dir, tuck_port, &gate_secret, Some(&anchor_key));
    let (mut tuck_child, tuck_out, tuck_err) = spawn_logged(
        &tuck_bin,
        &["-c".into(), tuck_config.display().to_string()],
        &dir,
        "tuck",
    );
    wait_tcp_port(tuck_port, "real tuck with anchor").await;
    let tuck_url = format!("http://127.0.0.1:{tuck_port}");

    let services = spawn_services(MockTentacle::new()).await;
    let port = free_port();
    let config_path = write_config(
        &dir, port, &events_dir, &services.mind_url, &services.tentacle_url,
        &services.llm_url, &services.flowmodus_url, &tuck_url,
    );
    let mut cfg_text = std::fs::read_to_string(&config_path).unwrap();
    cfg_text.push_str(&format!("tuck_config_path = \"{}\"\n", tuck_config.display()));
    std::fs::write(&config_path, cfg_text).unwrap();

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_anaphase"))
        .arg("--config").arg(&config_path)
        .arg("--runtime").arg("foundation")
        .env_remove("ANAPHASE_RUNTIME")
        .env_remove("ANAPHASE_SECURITY_GATE_URL")
        .env_remove("ANAPHASE_TUCK_CONFIG")
        .env_remove("ANAPHASE_SAFETY_AUDIT_URL")
        .env_remove("ANAPHASE_TENTACLE_CALLER_KEY_FILE")
        .env(anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED, "1")
        .env("ANAPHASE_SECURITY_GATE_TOKEN", &gate_token)
        .env("ANAPHASE_TENTACLE_CALLER_KEY", common::tentacle_caller_key_value())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut child = wait_ready_or_panic(&client, &base, child).await;
    let health: Value = client.get(format!("{base}/v1/health")).send().await.unwrap().json().await.unwrap();
    assert_eq!(health["governance"]["state"], "governed", "health={health}");

    let chain = dir.join("tuck-gateway-audit.chain");
    let chain_rows: Vec<Value> = std::fs::read_to_string(&chain)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect();
    assert!(
        chain_rows.iter().any(|r| r["payload"]["job_id"] == "b17-governance-capability-probe"
            && r["payload"]["source"] == "security_gate"),
        "B17 probe must append a gate row to the shared chain"
    );
    let verify = std::process::Command::new(&tuck_bin)
        .args(["--verify-chain", chain.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(verify.status.success(), "verify-chain failed: {}", String::from_utf8_lossy(&verify.stdout));
    let verify_anchors = std::process::Command::new(&tuck_bin)
        .args([
            "--verify-anchors",
            chain.to_str().unwrap(),
            "--anchor-pubkey",
            anchor_pub.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        verify_anchors.status.success(),
        "verify-anchors failed: {} {}",
        String::from_utf8_lossy(&verify_anchors.stdout),
        String::from_utf8_lossy(&verify_anchors.stderr)
    );
    let anchor_report: Value = serde_json::from_slice(&verify_anchors.stdout).unwrap();
    assert_eq!(anchor_report["ok"], true);
    assert!(anchor_report["anchors"].as_u64().unwrap() > 0, "anchor report={anchor_report}");
    println!(
        "B17 shared-chain anchor: governance_state={} chain_rows={} anchors_verified={} verify_ok=true",
        health["governance"]["state"], chain_rows.len(), anchor_report["anchors"]
    );

    let _ = child.kill().await;
    let out = child.wait_with_output().await.unwrap();
    let _ = tuck_child.kill();
    let _ = tuck_child.wait();
    let tuck_logs = read_log_pair(&tuck_out, &tuck_err);
    let all_logs = format!("{tuck_logs}\n{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(!all_logs.contains(&gate_secret), "gate secret leaked in B17 test logs");
    let _ = std::fs::remove_dir_all(&dir);
}
