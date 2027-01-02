//! Real default-switch-2/3a E2E: real `up` binary (non-interactive, clean
//! temp state dir) + real Tentacle + real Tuck gate + real Anaphase `/v1/chat`,
//! with only LLM/FlowModus/safety-audit contract doubles where the scenario
//! does not require the real service. Covers:
//! 1. success: real tool catalog enters model identity and `numbers` executes;
//! 2. generated/operator caller key: env isolation + protected credential file
//!    (0600 in 0700 state dir), no secret in logs/events/repo/command line;
//! 3. wrong caller key and empty Tentacle caller-key table: named 503 with zero
//!    LLM/audit/Tuck/tool side effects;
//! 4. Tuck gate auth failure: `up` fails closed, no stack-ready claim;
//! 5. real Helix-Mind non-empty memory through real Anaphase `/v1/chat`, plus
//!    child-env audit for Tuck/Mind/FlowModus/Cellrix and Cellrix WebUI
//!    Anaphase stdio launch.
//!
//! Run with: cargo test --test up_tool_catalog_e2e -- --ignored --nocapture

use anaphase::adapters::mind::GrpcMindAdapter;
use anaphase::adapters::MemoryAdapter;
use anaphase::config::MindConfig;
use anaphase::runtime::approval::operator_command;
use anaphase::helix_mind_api::helix_mind_server::{HelixMind, HelixMindServer};
use anaphase::helix_mind_api::{
    AdvancedQueryRequest, CognitiveMode, ForgetRequest, ForgetResponse, HelixConsolidateRequest, HelixConsolidateResult, HelixCraftRequest,
    HelixCraftResult, HelixQueryRequest, HelixQueryResult, Node, QueryKeywordsRequest, QueryKeywordsResponse, QueryRequest, QueryResponse,
    RememberRequest, RememberResponse,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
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
    // macOS Unix domain socket paths must stay under SUN_LEN (104 bytes);
    // Tentacle's operator socket lives under the up state dir.
    let tag: String = name.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
    let tag = if tag.is_empty() { "run".to_string() } else { tag };
    let id = uuid::Uuid::new_v4().simple().to_string();
    let base = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
    let dir = base.join(format!("au-{tag}-{}", &id[..10]));
    std::fs::create_dir_all(&dir).unwrap();
    TempDir(dir)
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn real_binary(env_name: &str, rel: &str) -> PathBuf {
    if let Ok(p) = std::env::var(env_name) {
        if !p.is_empty() && Path::new(&p).exists() {
            return PathBuf::from(p);
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    root.join(rel)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Execute the exact operator command printed by `up` inside a real PTY
/// (system `script`), waiting for the operator status, then sending `status`
/// and `quit` while keeping stdin open until the prompt is ready.
fn run_operator_command_in_pty(command: &str) -> String {
    let mut pty = RealOperatorPty::start(command);
    pty.wait_for("frozen=false", Duration::from_secs(8));
    let before = pty.output().len();
    pty.send("status");
    pty.wait_for_after(before, "pending=0", Duration::from_secs(8));
    let output = pty.output();
    pty.shutdown();
    output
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
    Err(Status::unimplemented("not used by up tool catalog E2E"))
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
    async fn remember(&self, _: Request<RememberRequest>) -> Result<Response<RememberResponse>, Status> {
        unused()
    }
    async fn query(&self, _: Request<QueryRequest>) -> Result<Response<QueryResponse>, Status> {
        unused()
    }
    async fn advanced_query(&self, _: Request<AdvancedQueryRequest>) -> Result<Response<QueryResponse>, Status> {
        unused()
    }
    async fn forget(&self, _: Request<ForgetRequest>) -> Result<Response<ForgetResponse>, Status> {
        unused()
    }
    async fn helix_consolidate(&self, _: Request<HelixConsolidateRequest>) -> Result<Response<HelixConsolidateResult>, Status> {
        unused()
    }
    async fn ana_wakeup(
        &self,
        _: Request<anaphase::helix_mind_api::AnaWakeupRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::AnaWakeupResult>, Status> {
        unused()
    }
    async fn ana_wakeup_ack(
        &self,
        _: Request<anaphase::helix_mind_api::AnaWakeupAckRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::AnaWakeupAckResult>, Status> {
        unused()
    }
    async fn federated_dag_share(
        &self,
        _: Request<anaphase::helix_mind_api::FederatedDagShareRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::FederatedDagShareResponse>, Status> {
        unused()
    }
    async fn trigger_reincarnation(
        &self,
        _: Request<anaphase::helix_mind_api::TriggerReincarnationRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::TriggerReincarnationResponse>, Status> {
        unused()
    }
    async fn reload_gene_lock(
        &self,
        _: Request<anaphase::helix_mind_api::ReloadGeneLockRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::ReloadGeneLockResponse>, Status> {
        unused()
    }
    async fn sync_human_view(
        &self,
        _: Request<anaphase::helix_mind_api::SyncHumanViewRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::SyncHumanViewResponse>, Status> {
        unused()
    }
    async fn helix_craft(&self, _: Request<HelixCraftRequest>) -> Result<Response<HelixCraftResult>, Status> {
        unused()
    }
    async fn assemble_context(
        &self,
        _: Request<anaphase::helix_mind_api::AssembleContextRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::AssembleContextResult>, Status> {
        unused()
    }
    async fn need_arbitration(
        &self,
        _: Request<anaphase::helix_mind_api::ArbitrationRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::ArbitrationResult>, Status> {
        unused()
    }
    async fn lodestone_list(
        &self,
        _: Request<anaphase::helix_mind_api::LodestoneListRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::LodestoneListResult>, Status> {
        unused()
    }
    async fn lodestone_read(
        &self,
        _: Request<anaphase::helix_mind_api::LodestoneReadRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::LodestoneReadResult>, Status> {
        unused()
    }
    async fn lodestone_apply(
        &self,
        _: Request<anaphase::helix_mind_api::LodestoneApplyRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::LodestoneApplyResult>, Status> {
        unused()
    }
    async fn conversation_append(
        &self,
        _: Request<anaphase::helix_mind_api::ConversationAppendRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::ConversationAppendResult>, Status> {
        unused()
    }
    async fn conversation_tail(
        &self,
        _: Request<anaphase::helix_mind_api::ConversationTailRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::ConversationTailResult>, Status> {
        unused()
    }
    async fn conversation_card(
        &self,
        _: Request<anaphase::helix_mind_api::ConversationCardRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::ConversationCardResult>, Status> {
        unused()
    }
    async fn l2_claim_list(
        &self,
        _: Request<anaphase::helix_mind_api::L2ClaimListRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::L2ClaimListResult>, Status> {
        unused()
    }
    async fn l2_claim_get(
        &self,
        _: Request<anaphase::helix_mind_api::L2ClaimGetRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::L2ClaimGetResult>, Status> {
        unused()
    }
    async fn l2_verify_derivation(
        &self,
        _: Request<anaphase::helix_mind_api::L2VerifyDerivationRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::L2VerifyDerivationResult>, Status> {
        unused()
    }
    async fn l2_admit_derivation(
        &self,
        _: Request<anaphase::helix_mind_api::L2AdmitDerivationRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::L2AdmitDerivationResult>, Status> {
        unused()
    }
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
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = rx.await;
            })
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
    body: String,
}

fn parse_http(buf: &[u8]) -> Option<HttpReq> {
    let text = std::str::from_utf8(buf).ok()?;
    let pos = text.find("\r\n\r\n")?;
    let head = &text[..pos];
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split_whitespace();
    let method = first.next()?.to_string();
    let path = first.next()?.to_string();
    let mut content_len = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let start = pos + 4;
    if buf.len() < start + content_len {
        return None;
    }
    let body = String::from_utf8_lossy(&buf[start..start + content_len]).to_string();
    Some(HttpReq { method, path, body })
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
                body.len(),
                body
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
                    tokio::spawn(async move {
                        serve_conn(stream, h, r).await;
                    });
                }
                Err(_) => break,
            }
        }
    });
    (format!("http://{addr}"), requests)
}

fn llm_handler() -> impl Fn(&HttpReq) -> (u16, String) + Send + Sync + 'static {
    |req| {
        // Foundation prompts carry "Tool evidence:"; legacy prompts carry the
        // executed tool results as "Tool results:" / "[tool results so far ...]".
        let has_tool_result = req.body.contains("Tool evidence:")
            || req.body.contains("Tool results:")
            || req.body.contains("tool results so far");
        let content = if has_tool_result {
            "The answer is 14.".to_string()
        } else {
            // Legacy criteria for Expect::Ok expects a flat {"ok":true,...}
            // envelope, while the real `numbers` tool returns {"series":[...]}.
            // Declare the tool's native `numbers` expectation so both the
            // default legacy and Foundation paths can reach a Met verdict.
            r#"{"calls":[{"tool":"numbers","args":{},"expect":"numbers"}]}"#.to_string()
        };
        (200, json!({ "choices": [{ "message": { "content": content } }] }).to_string())
    }
}

fn flowmodus_handler(llm_url: String) -> impl Fn(&HttpReq) -> (u16, String) + Send + Sync + 'static {
    move |req| {
        if req.method == "GET" && req.path == "/api/contract" {
            (
                200,
                json!({
                    "registry_digest": "sha256:test-contract",
                    "models": [{
                        "supplier_id": "local",
                        "model_id": "mock-model",
                        "supplier_base_url": llm_url,
                        "capabilities": { "context_window": 4096, "max_output_tokens": 512 }
                    }]
                })
                .to_string(),
            )
        } else if req.method == "POST" && req.path == "/api/route" {
            (
                200,
                json!({
                    "contract_digest": "sha256:test-contract",
                    "supplier_id": "local",
                    "model_id": "mock-model",
                    "endpoint_url": llm_url,
                    "policy": "manual_exact",
                    "reason": "mock FlowModus route accepted"
                })
                .to_string(),
            )
        } else {
            (404, json!({"error":"not found"}).to_string())
        }
    }
}

/// FlowModus double for the opt-in WebUI E2E: exposes a text model + group
/// and answers `/api/route` according to the requested preference mode, while
/// recording every route request so the test can prove real mode application.
/// LLM double for the real WebUI E2E: decides from the *current* last user
/// turn (not whole history, which contains earlier 7+7 prompts) so the
/// Critical turn on an existing conversation still routes to approval_probe.
fn routing_llm_handler() -> impl Fn(&HttpReq) -> (u16, String) + Send + Sync + 'static {
    |req| {
        let content = if req.body.contains("Tool evidence:") {
            "The answer is 14.".to_string()
        } else {
            let body: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
            let last_user = body
                .get("messages")
                .and_then(Value::as_array)
                .and_then(|arr| arr.iter().rev().find(|m| m.get("role").and_then(Value::as_str) == Some("user")))
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
                .unwrap_or("");
            // Prompts start with `Task:\n{current input}` followed by history; only the
            // current task section may decide the plan on an existing conversation.
            let task = last_user.strip_prefix("Task:\n").unwrap_or(last_user).split("\n\n").next().unwrap_or("");
            if task.contains("critical approval") {
                let markers = ["ALPHA", "BETA", "GAMMA", "DELTA", "EPSILON", "ZETA"];
                let note = markers.iter().find(|m| task.contains(**m)).map(|m| m.to_ascii_lowercase()).unwrap_or_else(|| "alpha".to_string());
                format!(r#"{{"calls":[{{"tool":"approval_probe","args":{{"note":"{note}"}},"expect":"ok"}}]}}"#)
            } else if task.contains("7 + 7") {
                r#"{"calls":[{"tool":"numbers","args":{},"expect":"ok"}]}"#.to_string()
            } else {
                "The answer is 14.".to_string()
            }
        };
        (200, json!({ "choices": [{ "message": { "content": content } }] }).to_string())
    }
}

fn routing_flowmodus_handler(
    llm_url: String,
    routes: Arc<Mutex<Vec<Value>>>,
) -> impl Fn(&HttpReq) -> (u16, String) + Send + Sync + 'static {
    move |req| {
        if req.method == "GET" && req.path == "/api/contract" {
            return (
                200,
                json!({
                    "contract_version": 1,
                    "registry_digest": "sha256:test-contract",
                    "routing_groups": [{
                        "id": "fast",
                        "display_name": "快速组",
                        "description": "mock routing group"
                    }],
                    "models": [{
                        "supplier_id": "local",
                        "model_id": "mock-model",
                        "display_name": "Mock One",
                        "supplier_base_url": llm_url,
                        "verified": true,
                        "tier": "fast",
                        "capability_tags": ["modality:text"],
                        "capabilities": {
                            "context_window": 4096,
                            "max_output_tokens": 512,
                            "modalities": ["text"]
                        }
                    }]
                })
                .to_string(),
            );
        }
        if req.method == "POST" && req.path == "/api/route" {
            let body: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
            routes.lock().unwrap().push(body.clone());
            let mode = body.get("mode").and_then(Value::as_str).unwrap_or("manual");
            let (policy, model_id, group) = match mode {
                "auto" => ("auto_text_pipeline", "mock-model".to_string(), Value::Null),
                "group" => (
                    "group_priority_weight",
                    "mock-model".to_string(),
                    json!({"id": body.get("group_id").and_then(Value::as_str).unwrap_or("fast"), "display_name": "快速组"}),
                ),
                _ => (
                    "manual_exact",
                    body.pointer("/manual/model_id").and_then(Value::as_str).unwrap_or("mock-model").to_string(),
                    Value::Null,
                ),
            };
            let mut out = json!({
                "contract_digest": "sha256:test-contract",
                "supplier_id": "local",
                "model_id": model_id,
                "endpoint_url": llm_url,
                "policy": policy,
                "reason": format!("mock FlowModus route mode={mode}")
            });
            if !group.is_null() {
                out["group"] = group;
            }
            return (200, out.to_string());
        }
        (404, json!({"error":"not found"}).to_string())
    }
}

fn audit_handler() -> impl Fn(&HttpReq) -> (u16, String) + Send + Sync + 'static {
    |_| (200, json!({"allow": true}).to_string())
}

// ---------- Config / Tuck fixture ----------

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

fn write_tuck_strict_config(
    dir: &Path,
    port: u16,
    gate_secret: &str,
    caller_key: &str,
    llm_url: &str,
) -> PathBuf {
    let rules = dir.join("tuck-access-rules.json");
    std::fs::write(
        &rules,
        r#"[{"id":"allow-numbers-anaphase","scope":"anaphase","capability":"numbers","effect":"allow"}]"#,
    )
    .unwrap();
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
upstream = ""
route_tier_strict = true
api_key = "{caller_key}"
audit_path = "{}"
access_rules_path = "{}"
access_observe_only = false

[[gateway.upstreams]]
tier = "local"
base_url = "{llm_url}"
upstream_key = "synthetic-up-e2e-upstream-key"

[[gateway.gate_auth_keys]]
key_id = "anaphase-e2e"
principal = "anaphase"
key_sha256 = "{}"
allowed_scopes = ["anaphase"]
not_after = "2035-01-01T00:00:00Z"
revoked = false
"#,
        dir.join("tuck-core-audit.log").display(),
        dir.join("tuck-gateway-audit.chain").display(),
        rules.display(),
        sha256_hex(gate_secret.as_bytes()),
    );
    let path = dir.join("tuck-strict.toml");
    std::fs::write(&path, config).unwrap();
    path
}

fn write_tuck_binding_config(
    dir: &Path,
    port: u16,
    events_dir: &Path,
    mind_url: &str,
    tentacle_url: &str,
    tuck_url: &str,
    flowmodus_url: &str,
    caller_key: &str,
    tuck_config: &Path,
) -> PathBuf {
    let cfg = format!(
        r#"[anaphase]
cap_http_enabled = true
cap_http_port = {port}
mind_endpoint = "{mind_url}"
tentacle_endpoint = "{tentacle_url}"
tuck_endpoint = "{tuck_url}"
reasoning_endpoint = "{tuck_url}/v1"
reasoning_model = "mock-model"
reasoning_supplier_id = "local"
reasoning_api_key = "{caller_key}"
reasoning_route_binding = "tuck"
reasoning_route_tier = "local"
reasoning_allowed_supplier_ids = ["local"]
flowmodus_contract_endpoint = "{flowmodus_url}"
tuck_config_path = "{}"
session_events_path = "{}"
bind_state_path = "{}"
"#,
        tuck_config.display(),
        events_dir.display(),
        dir.join("bind-state.json").display(),
    );
    let path = dir.join("config.toml");
    std::fs::write(&path, cfg).unwrap();
    path
}

fn write_tuck_config(dir: &Path, port: u16, gate_secret: &str) -> PathBuf {
    let rules = dir.join("tuck-access-rules.json");
    std::fs::write(&rules, r#"[{"id":"allow-numbers-anaphase","scope":"anaphase","capability":"numbers","effect":"allow"}]"#).unwrap();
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

[[gateway.gate_auth_keys]]
key_id = "anaphase-e2e"
principal = "anaphase"
key_sha256 = "{}"
allowed_scopes = ["anaphase"]
not_after = "2035-01-01T00:00:00Z"
revoked = false
"#,
        dir.join("tuck-core-audit.log").display(),
        format!("synthetic-api-{}", uuid::Uuid::new_v4()),
        dir.join("tuck-gateway-audit.chain").display(),
        rules.display(),
        sha256_hex(gate_secret.as_bytes()),
    );
    let path = dir.join("real-tuck.toml");
    std::fs::write(&path, config).unwrap();
    path
}

fn write_caller_keys_file(dir: &Path, key_id: &str, secret: &str) -> PathBuf {
    let path = dir.join("tentacle-caller-keys.json");
    let body = json!({
        "service": "tentacle",
        "keys": [{
            "key_id": key_id,
            "principal": "e2e",
            "key_sha256": sha256_hex(secret.as_bytes()),
            "allowed_scopes": ["manifest:read", "execute"]
        }]
    });
    std::fs::write(&path, serde_json::to_string_pretty(&body).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    path
}

// ---------- Process / file helpers ----------

struct UpRun {
    child: Child,
    out: PathBuf,
    err: PathBuf,
}

impl UpRun {
    fn logs(&self) -> String {
        format!("{}\n{}", std::fs::read_to_string(&self.out).unwrap_or_default(), std::fs::read_to_string(&self.err).unwrap_or_default(),)
    }

    fn wait_ready(&mut self, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            let logs = self.logs();
            if logs.contains("stack up") {
                return logs;
            }
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!("up exited before ready: {status:?}\n{logs}");
            }
            if Instant::now() >= deadline {
                kill_tree_and_group(self.child.id());
                let _ = self.child.wait();
                panic!("up did not become ready in {timeout:?}\n{}", self.logs());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn wait_exit(&mut self, timeout: Duration) -> (Option<i32>, String) {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return (status.code(), self.logs());
            }
            if Instant::now() >= deadline {
                kill_tree_and_group(self.child.id());
                let _ = self.child.wait();
                return (None, format!("{}\n--- TIMEOUT waiting for up exit ---", self.logs()));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn kill(&mut self) {
        kill_tree_and_group(self.child.id());
        let _ = self.child.wait();
    }
}

impl Drop for UpRun {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            kill_tree_and_group(self.child.id());
            let _ = self.child.wait();
        }
    }
}

fn kill_process_group(pid: u32) {
    let _ = Command::new("kill").args(["-KILL", "--", &format!("-{pid}")]).status();
}

/// Kill up's process group plus separately grouped WebUI descendants (known
/// from the process tree before up exits). Test clean-up only; never a success path.
fn kill_tree_and_group(pid: u32) {
    for child in descendants_of(pid) {
        let _ = Command::new("kill").args(["-KILL", &child.to_string()]).status();
    }
    kill_process_group(pid);
}

#[allow(clippy::too_many_arguments)]
fn apply_up_env(
    cmd: &mut Command,
    state_dir: &Path,
    config: &Path,
    tentacle_bin: &Path,
    fixtures_dir: &Path,
    tuck_bin: &Path,
    tuck_config: &Path,
    audit_url: &str,
    gate_token: &str,
    caller_key: Option<&str>,
    extra_envs: &[(&str, &str)],
) {
    cmd.current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("ANAPHASE_RUNTIME")
        .env_remove(anaphase::http_auth::ENV_CAP_HTTP_BIND)
        .env_remove(anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED)
        .env_remove("HELIX_LIVE_AGENT")
        .env_remove("ANAPHASE_TENTACLE_CALLER_KEY")
        .env_remove("ANAPHASE_TENTACLE_CALLER_KEY_FILE")
        .env_remove("ANAPHASE_SECURITY_GATE_URL")
        .env_remove("ANAPHASE_MIND_ENDPOINT")
        .env_remove("ANAPHASE_FLOWMODUS_CONTRACT_ENDPOINT")
        .env_remove("FLOWMODUS_CONTRACT_ENDPOINT")
        .env_remove("HELIX_MIND_CONFIG")
        .env_remove("ANAPHASE_TUCK_CONFIG")
        .env_remove("HELIX_CRITICAL_POLICY")
        .env_remove("HELIX_TENTACLE_OPERATOR")
        .env_remove("ANAPHASE_TENTACLE_OPERATOR_COMMAND")
        .env_remove("ANAPHASE_TENTACLE_SECURITY_STATE_DIR")
        .env("ANAPHASE_CONFIG", config)
        .env("ANAPHASE_SAFETY_AUDIT_URL", audit_url)
        .env("ANAPHASE_SECURITY_GATE_TOKEN", gate_token)
        .env("HELIX_UP_STATE_DIR", state_dir)
        .env("HELIX_TENTACLE", tentacle_bin)
        .env("HELIX_FIXTURES_DIR", fixtures_dir)
        .env("HELIX_TUCK", tuck_bin)
        .env("HELIX_TUCK_CONFIG", tuck_config)
        .env("HELIX_MIND_BIN", "/nonexistent/helix-mind-up-e2e")
        .env("HELIX_CHAIN_FILE", "/nonexistent/chain.json")
        .env("WEB_PORT", free_port().to_string());
    if let Some(key) = caller_key {
        cmd.env("ANAPHASE_TENTACLE_CALLER_KEY", key);
    }
    for (k, v) in extra_envs {
        cmd.env(k, v);
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_up(
    dir: &Path,
    state_dir: &Path,
    config: &Path,
    tentacle_bin: &Path,
    fixtures_dir: &Path,
    tuck_bin: &Path,
    tuck_config: &Path,
    audit_url: &str,
    gate_token: &str,
    caller_key: Option<&str>,
    extra_envs: &[(&str, &str)],
) -> UpRun {
    let out_path = dir.join("up.stdout");
    let err_path = dir.join("up.stderr");
    let out = std::fs::File::create(&out_path).unwrap();
    let err = std::fs::File::create(&err_path).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_up"));
    apply_up_env(
        &mut cmd,
        state_dir,
        config,
        tentacle_bin,
        fixtures_dir,
        tuck_bin,
        tuck_config,
        audit_url,
        gate_token,
        caller_key,
        extra_envs,
    );
    cmd.stdin(Stdio::null()).stdout(Stdio::from(out)).stderr(Stdio::from(err));
    cmd.process_group(0);
    let child = cmd.spawn().unwrap();
    UpRun { child, out: out_path, err: err_path }
}

fn spawn_logged(bin: &Path, args: &[String], dir: &Path, name: &str) -> (Child, PathBuf, PathBuf) {
    let out_path = dir.join(format!("{name}.stdout"));
    let err_path = dir.join(format!("{name}.stderr"));
    let out = std::fs::File::create(&out_path).unwrap();
    let err = std::fs::File::create(&err_path).unwrap();
    let child = Command::new(bin).args(args).stdin(Stdio::null()).stdout(Stdio::from(out)).stderr(Stdio::from(err)).spawn().unwrap();
    (child, out_path, err_path)
}

fn read_log_pair(out: &Path, err: &Path) -> String {
    format!("{}\n{}", std::fs::read_to_string(out).unwrap_or_default(), std::fs::read_to_string(err).unwrap_or_default(),)
}

async fn wait_tcp_port(port: u16, what: &str) {
    for _ in 0..400 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what} did not listen on 127.0.0.1:{port}");
}

fn port_open(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(&std::net::SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(150)).is_ok()
}

async fn wait_port_closed(port: u16, what: &str) {
    for _ in 0..100 {
        if !port_open(port) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{what} still listening on 127.0.0.1:{port}");
}

fn collect_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

fn assert_no_secret_in_tree(root: &Path, secrets: &[&str], pattern: Option<&str>, allowed_protected: &[&Path]) {
    let mut files = Vec::new();
    collect_files(root, &mut files);
    for path in files {
        if allowed_protected.iter().any(|p| *p == path.as_path()) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "credential file must be 0600");
                let parent = path.parent().unwrap();
                let pmode = std::fs::metadata(parent).unwrap().permissions().mode() & 0o777;
                assert_eq!(pmode, 0o700, "credential dir must be 0700");
            }
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if text.contains("Bearer ") {
            panic!("Bearer header leaked in {}", path.display());
        }
        for secret in secrets {
            if !secret.is_empty() && text.contains(secret) {
                panic!("secret leaked in {}", path.display());
            }
        }
        if let Some(p) = pattern {
            if text.contains(p) {
                panic!("credential-shaped plaintext {p:?} leaked in {}", path.display());
            }
        }
    }
}

fn event_file_count(events_dir: &Path) -> usize {
    let mut files = Vec::new();
    collect_files(events_dir, &mut files);
    files.into_iter().filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl")).count()
}

fn read_json_lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path).unwrap_or_default().lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).collect()
}

fn read_session_events(events_dir: &Path) -> Vec<Value> {
    let mut files = Vec::new();
    collect_files(events_dir, &mut files);
    files
        .into_iter()
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .flat_map(|p| read_json_lines(&p))
        .collect()
}

// ---------- Scenarios ----------

async fn run_up_success_scenario(name: &str, operator_key: Option<String>) {
    let dir = temp_dir(name);
    let state_dir = dir.join("state");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();

    let tentacle_bin = real_binary("TENTACLE_BIN", "helix-tentacle/target/debug/tentacle");
    let tuck_bin = real_binary("TUCK_BIN", "Tuck/target/debug/tuck");
    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("helix-tentacle/fixtures");
    let operator_bin = tentacle_bin.parent().unwrap().join("tentacle-operator");
    assert!(tentacle_bin.exists(), "missing real tentacle binary: {}", tentacle_bin.display());
    assert!(operator_bin.exists(), "missing real tentacle-operator binary: {}", operator_bin.display());
    assert!(tuck_bin.exists(), "missing real tuck binary: {}", tuck_bin.display());

    let gate_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let gate_token = format!("anaphase-e2e.{gate_secret}");
    let caller_secret = operator_key.as_ref().map(|k| k.split_once('.').unwrap().1.to_string());

    let tentacle_port = free_port();
    let tuck_port = free_port();
    let anaphase_port = free_port();
    let (mind_url, _queries) = spawn_mock_mind().await;
    let (llm_url, llm_requests) = spawn_http(llm_handler()).await;
    let (flowmodus_url, _fm_requests) = spawn_http(flowmodus_handler(llm_url.clone())).await;
    let (audit_url, audit_requests) = spawn_http(audit_handler()).await;

    let config = write_config(
        &dir,
        anaphase_port,
        &events_dir,
        &mind_url,
        &format!("http://127.0.0.1:{tentacle_port}"),
        &llm_url,
        &flowmodus_url,
        &format!("http://127.0.0.1:{tuck_port}"),
    );
    let tuck_config = write_tuck_config(&dir, tuck_port, &gate_secret);

    let mut up = spawn_up(
        &dir,
        &state_dir,
        &config,
        &tentacle_bin,
        &fixtures_dir,
        &tuck_bin,
        &tuck_config,
        &audit_url,
        &gate_token,
        operator_key.as_deref(),
        &[],
    );
    let logs = up.wait_ready(Duration::from_secs(90));

    assert!(logs.contains("Tentacle 就绪且调用方鉴权通过"), "logs:\n{logs}");
    assert!(logs.contains("真实工具目录"), "logs:\n{logs}");
    assert!(logs.contains("numbers"), "real tool catalog must name numbers; logs:\n{logs}");
    assert!(logs.contains("Tuck gate 就绪且认证通过"), "logs:\n{logs}");
    assert!(logs.contains("启动前检查通过"), "logs:\n{logs}");
    assert!(logs.contains("WebUI 传输（默认 Foundation）: live-agent "), "default up must use Foundation WebUI; logs:\n{logs}");
    assert!(logs.contains("development/compatibility only"), "explicit direct binding must warn; logs:\n{logs}");
    assert!(!logs.contains("WebUI 传输: 显式 legacy"), "default up must not select deprecated legacy; logs:\n{logs}");

    // Protected state dir + server-side hash table only.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&state_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "state dir must be 0700");
        let security_dir = state_dir.join("security-state");
        let sec_mode = std::fs::metadata(&security_dir)
            .unwrap_or_else(|e| panic!("missing security-state dir {}: {e}", security_dir.display()))
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(sec_mode, 0o700, "Tentacle security-state dir must be 0700");
        let socket = security_dir.join("operator.sock");
        let meta = std::fs::symlink_metadata(&socket).expect("operator.sock must exist");
        use std::os::unix::fs::FileTypeExt;
        assert!(meta.file_type().is_socket(), "operator.sock must be a Unix socket");
        std::os::unix::net::UnixStream::connect(&socket).expect("operator.sock must be connectable");
        let expected_cmd = operator_command(
            &operator_bin.to_string_lossy(),
            Some(&security_dir.to_string_lossy()),
        );
        let logs_now = up.logs();
        assert!(logs_now.contains(&expected_cmd), "up output must show copyable operator command {expected_cmd:?}; logs:\n{logs_now}");
        let pty_out = run_operator_command_in_pty(&expected_cmd);
        assert!(
            pty_out.contains("frozen=false") && pty_out.contains("pending=0"),
            "displayed operator command must work in a real PTY; output:\n{pty_out}"
        );
    }
    let table_path = state_dir.join("tentacle-caller-keys.json");
    let table_text = std::fs::read_to_string(&table_path).expect("caller keys table");
    let table: Value = serde_json::from_str(&table_text).unwrap();
    assert_eq!(table["service"], "tentacle");
    let keys = table["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&table_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "hash table must be 0600");
    }
    let credential_path = state_dir.join("anaphase-caller-credential");
    let credential_text = std::fs::read_to_string(&credential_path).expect("protected credential file");
    let launcher_path = state_dir.join("anaphase-launcher.sh");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&credential_path).unwrap().permissions().mode() & 0o777,
            0o600,
            "protected credential file must be 0600"
        );
        assert_eq!(std::fs::metadata(&launcher_path).unwrap().permissions().mode() & 0o777, 0o700, "Anaphase launcher must be 0700");
    }
    let launcher_text = std::fs::read_to_string(&launcher_path).expect("launcher script");
    assert!(launcher_text.contains("ANAPHASE_TENTACLE_CALLER_KEY"));
    if let Some(key) = operator_key.as_deref() {
        let (key_id, secret) = key.split_once('.').unwrap();
        assert_eq!(credential_text.trim_end_matches(['\r', '\n']), key);
        assert_eq!(keys[0]["key_id"], key_id);
        assert_eq!(keys[0]["key_sha256"], sha256_hex(secret.as_bytes()));
        assert!(!table_text.contains(secret), "hash table must not contain plaintext secret");
        assert!(!launcher_text.contains(secret), "launcher script must not contain secret");
    } else {
        let generated = credential_text.trim_end_matches(['\r', '\n']);
        let (key_id, secret) = generated.split_once('.').expect("generated key format");
        assert_eq!(key_id, "anaphase-up");
        assert_eq!(keys[0]["key_id"], "anaphase-up");
        assert_eq!(keys[0]["key_sha256"], sha256_hex(secret.as_bytes()));
        assert_eq!(keys[0]["key_sha256"].as_str().unwrap().len(), 64);
        assert!(!table_text.contains("anaphase-up."), "hash table must not contain plaintext credential");
        assert!(!launcher_text.contains("anaphase-up."), "launcher script must not contain plaintext credential");
    }

    // Real /v1/chat through real Anaphase + real Tentacle + real Tuck.
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://127.0.0.1:{anaphase_port}");
    let info: Value = client.get(format!("{base}/v1/runtime/info")).send().await.unwrap().json().await.unwrap();
    assert_eq!(info["runtime"], "foundation", "default up must run Foundation runtime: {info}");
    assert_eq!(info["default"], "foundation", "runtime info must declare Foundation default: {info}");
    let resp = client.post(format!("{base}/v1/chat")).json(&json!({"message": "What is 7 + 7?"})).send().await.unwrap();
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    assert_eq!(status, 200, "body={body}\nlogs:\n{}", up.logs());
    assert_eq!(body["success"], true, "body={body}");
    assert_eq!(body["reply"], "The answer is 14.", "body={body}");
    let degraded = body["identity_degraded"].as_array().cloned().unwrap_or_default();
    assert!(
        !degraded.iter().any(|v| v.as_str().unwrap_or("").contains("tentacle_tools_unavailable")),
        "real tool catalog must not degrade: {degraded:?}"
    );
    // Default up is Foundation: every response must carry the journal path,
    // and the governed numbers tool round must appear as a passing gate row.
    assert_eq!(body["runtime"], "foundation", "body={body}");
    let journal_path = body["journal_path"].as_str().expect("Foundation response must carry journal_path");
    let journal = read_json_lines(Path::new(journal_path));
    let gate_row = journal
        .iter()
        .find(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("security_gate_checked")))
        .expect("security_gate_checked journal row");
    assert_eq!(gate_row["data"]["kernel"]["event"]["verdict"], "pass", "gate row={gate_row}");
    assert_eq!(gate_row["data"]["kernel"]["event"]["permits"], true);

    // Real ListManifests catalog reached the model identity prompt.
    let llm_seen = llm_requests.lock().unwrap().clone();
    assert!(llm_seen.len() >= 2, "expected model call + tool-evidence follow-up, got {}", llm_seen.len());
    assert!(
        llm_seen.iter().any(|r| r.body.contains("tool numbers")),
        "model request did not include real tool numbers from ListManifests: {:?}",
        llm_seen.iter().map(|r| r.body.chars().take(400).collect::<String>()).collect::<Vec<_>>()
    );

    // Real Tuck audit includes an authenticated gate pass for the executed tool.
    // ADR-0060: Foundation uses Tuck as the single policy+audit gate and no
    // longer calls the legacy local HttpSafetyAudit endpoint.
    let audit_text = std::fs::read_to_string(dir.join("tuck-gateway-audit.chain")).unwrap_or_default();
    assert!(audit_text.contains(r#""decision":"pass""#), "Tuck audit missing pass: {audit_text}");
    assert!(
        audit_requests.lock().unwrap().is_empty(),
        "Foundation must not call the removed legacy local safety audit endpoint (ADR-0060)"
    );

    // No secret in logs/events/state/config/table/launcher; the only plaintext
    // copy is the designated 0600 protected credential file (asserted above).
    let mut secrets: Vec<&str> = vec![gate_secret.as_str()];
    if let Some(s) = caller_secret.as_deref() {
        secrets.push(s);
    }
    let pattern = if operator_key.is_none() { Some("anaphase-up.") } else { None };
    assert_no_secret_in_tree(&dir, &secrets, pattern, &[&credential_path]);
    let final_logs = up.logs();
    for s in &secrets {
        assert!(!final_logs.contains(s), "secret leaked in up output");
    }
    if let Some(p) = pattern {
        assert!(!final_logs.contains(p), "generated credential leaked in up output");
    }

    up.kill();
    wait_port_closed(anaphase_port, "anaphase snapshot").await;
    wait_port_closed(tentacle_port, "tentacle grpc").await;
    wait_port_closed(tuck_port, "tuck gate").await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: default up + explicit tuck strict binding with real Tuck/Tentacle + live-agent WebUI"]
async fn up_default_tuck_strict_production_real_stack_e2e() {
    let dir = temp_dir("up-default-tuck-strict");
    let state_dir = dir.join("state");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();

    let tentacle_bin = real_binary("TENTACLE_BIN", "helix-tentacle/target/debug/tentacle");
    let tuck_bin = real_binary("TUCK_BIN", "Tuck/target/debug/tuck");
    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("helix-tentacle/fixtures");
    let operator_bin = tentacle_bin.parent().unwrap().join("tentacle-operator");
    assert!(tentacle_bin.exists(), "missing real tentacle binary: {}", tentacle_bin.display());
    assert!(operator_bin.exists(), "missing real tentacle-operator binary: {}", operator_bin.display());
    assert!(tuck_bin.exists(), "missing real tuck binary: {}", tuck_bin.display());

    let gate_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let gate_token = format!("anaphase-e2e.{gate_secret}");
    let caller_key = "synthetic-up-e2e-tuck-caller";
    let tentacle_port = free_port();
    let tuck_port = free_port();
    let anaphase_port = free_port();
    let (mind_url, _queries) = spawn_mock_mind().await;
    let (llm_url, llm_requests) = spawn_http(llm_handler()).await;
    let routes = Arc::new(Mutex::new(Vec::<Value>::new()));
    let (flowmodus_url, _fm_requests) =
        spawn_http(routing_flowmodus_handler(llm_url.clone(), routes.clone())).await;
    let (audit_url, audit_requests) = spawn_http(audit_handler()).await;

    let tuck_url = format!("http://127.0.0.1:{tuck_port}");
    let tuck_config =
        write_tuck_strict_config(&dir, tuck_port, &gate_secret, caller_key, &llm_url);
    let config = write_tuck_binding_config(
        &dir,
        anaphase_port,
        &events_dir,
        &mind_url,
        &format!("http://127.0.0.1:{tentacle_port}"),
        &tuck_url,
        &flowmodus_url,
        caller_key,
        &tuck_config,
    );

    // No ANAPHASE_RUNTIME in extra envs: default up must run Foundation WebUI.
    let mut up = spawn_up(
        &dir,
        &state_dir,
        &config,
        &tentacle_bin,
        &fixtures_dir,
        &tuck_bin,
        &tuck_config,
        &audit_url,
        &gate_token,
        None,
        &[],
    );
    let logs = up.wait_ready(Duration::from_secs(120));
    assert!(
        logs.contains("Foundation 部署 preflight 通过（tuck 绑定）"),
        "up default tuck preflight must pass:\n{logs}"
    );
    assert!(!logs.contains("reasoning_route_binding=direct"), "tuck binding must not emit direct warning:\n{logs}");
    assert!(logs.contains("WebUI 传输（默认 Foundation）: live-agent "), "default up must use live-agent WebUI:\n{logs}");
    assert!(logs.contains("WebUI 就绪"), "WebUI not ready:\n{logs}");
    assert!(logs.contains("Tuck gate 就绪且认证通过"), "real Tuck gate must be ready:\n{logs}");

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://127.0.0.1:{anaphase_port}");
    let info: Value = client
        .get(format!("{base}/v1/runtime/info"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["runtime"], "foundation", "info={info}");
    assert_eq!(info["default"], "foundation", "info={info}");

    // Real per-turn routing: auto preference must call FlowModus /api/route and
    // bind the selected supplier to Tuck X-Route-Tier=local on the strict path.
    let pref = client
        .post(format!("{base}/v1/model-preference"))
        .json(&json!({"mode": "auto"}))
        .send()
        .await
        .unwrap();
    let pref_status = pref.status().as_u16();
    let pref_body: Value = pref.json().await.unwrap_or(Value::Null);
    assert_eq!(pref_status, 200, "set auto preference: {pref_body}\nlogs:\n{logs}");

    let resp = client
        .post(format!("{base}/v1/chat"))
        .json(&json!({"message": "What is 7 + 7?"}))
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    assert_eq!(status, 200, "body={body}\nlogs:\n{}", up.logs());
    assert_eq!(body["success"], true, "body={body}");
    assert_eq!(body["reply"], "The answer is 14.", "body={body}");
    assert_eq!(body["runtime"], "foundation", "body={body}");

    let route_calls = routes.lock().unwrap().clone();
    assert!(!route_calls.is_empty(), "per-turn auto routing must call FlowModus /api/route");
    assert!(
        route_calls.iter().any(|b| b.get("mode").and_then(Value::as_str) == Some("auto")),
        "auto route call missing: {route_calls:?}"
    );
    let llm_seen = llm_requests.lock().unwrap().clone();
    assert!(llm_seen.len() >= 2, "expected model call + tool-evidence follow-up, got {}", llm_seen.len());
    assert!(
        audit_requests.lock().unwrap().is_empty(),
        "Foundation must use Tuck as the single gate, not legacy local safety audit"
    );
    drop(llm_seen);

    // Anaphase journal: model_routed observation must record real tuck binding.
    let journal_path = body["journal_path"].as_str().expect("Foundation response must carry journal_path");
    let journal = read_json_lines(Path::new(journal_path));
    let routed = journal
        .iter()
        .find(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("model_routed")))
        .unwrap_or_else(|| panic!("model_routed journal row missing: {journal:?}"));
    assert_eq!(routed["data"]["kernel"]["event"]["observation"]["route_binding"], "tuck", "routed={routed}");
    assert_eq!(routed["data"]["kernel"]["event"]["observation"]["route_call"], true, "routed={routed}");
    assert_eq!(routed["data"]["kernel"]["event"]["observation"]["supplier_id"], "local", "routed={routed}");
    let gate_row = journal
        .iter()
        .find(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("security_gate_checked")))
        .unwrap_or_else(|| panic!("security_gate_checked journal row missing: {journal:?}"));
    assert_eq!(gate_row["data"]["kernel"]["event"]["verdict"], "pass", "gate={gate_row}");

    // Real Tuck audit chain must show the strict route_tier used and verify.
    let audit_path = dir.join("tuck-gateway-audit.chain");
    let audit_text = std::fs::read_to_string(&audit_path).expect("tuck audit chain");
    assert!(audit_text.contains(r#""route_tier":"local""#), "tuck audit missing route_tier local: {audit_text}");
    let verify = std::process::Command::new(&tuck_bin)
        .args(["--verify-chain", audit_path.to_str().unwrap()])
        .output()
        .expect("run tuck --verify-chain");
    assert!(
        verify.status.success(),
        "tuck --verify-chain failed: {}\n{}",
        String::from_utf8_lossy(&verify.stdout),
        String::from_utf8_lossy(&verify.stderr)
    );

    up.kill();
    wait_port_closed(anaphase_port, "anaphase tuck production").await;
    wait_port_closed(tentacle_port, "tentacle grpc").await;
    wait_port_closed(tuck_port, "tuck gate").await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires built helix-tentacle and Tuck binaries"]
async fn up_real_stack_operator_caller_key_tool_catalog_and_numbers_success() {
    let secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let operator_key = format!("operator-e2e.{secret}");
    run_up_success_scenario("operator-success", Some(operator_key)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires built helix-tentacle and Tuck binaries"]
async fn up_real_stack_generated_caller_key_success_only_protected_credential_on_disk() {
    run_up_success_scenario("generated-success", None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires built helix-tentacle and Tuck binaries"]
async fn up_real_wrong_caller_key_fails_closed_before_tuck_and_anaphase() {
    let dir = temp_dir("wrong-key-up");
    let state_dir = dir.join("state");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let tentacle_bin = real_binary("TENTACLE_BIN", "helix-tentacle/target/debug/tentacle");
    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("helix-tentacle/fixtures");

    let good_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let good_key_id = "tentacle-good";
    let keys_path = write_caller_keys_file(&dir, good_key_id, &good_secret);
    let tentacle_port = free_port();
    let args = vec![
        "--transport".into(),
        "grpc".into(),
        "--plugins-dir".into(),
        fixtures_dir.display().to_string(),
        "--grpc-port".into(),
        tentacle_port.to_string(),
        "--caller-keys".into(),
        keys_path.display().to_string(),
    ];
    let (mut tentacle, t_out, t_err) = spawn_logged(&tentacle_bin, &args, &dir, "tentacle");
    wait_tcp_port(tentacle_port, "real tentacle").await;

    let (mind_url, _q) = spawn_mock_mind().await;
    let (llm_url, llm_requests) = spawn_http(llm_handler()).await;
    let (flowmodus_url, _f) = spawn_http(flowmodus_handler(llm_url.clone())).await;
    let (audit_url, audit_requests) = spawn_http(audit_handler()).await;
    let tuck_port = free_port();
    let anaphase_port = free_port();
    let config = write_config(
        &dir,
        anaphase_port,
        &events_dir,
        &mind_url,
        &format!("http://127.0.0.1:{tentacle_port}"),
        &llm_url,
        &flowmodus_url,
        &format!("http://127.0.0.1:{tuck_port}"),
    );
    let gate_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let gate_token = format!("anaphase-e2e.{gate_secret}");
    let tuck_config = write_tuck_config(&dir, tuck_port, &gate_secret);

    let wrong_secret = format!("wrong-{}", uuid::Uuid::new_v4());
    let wrong_key = format!("operator-e2e.{wrong_secret}");
    let mut up = spawn_up(
        &dir,
        &state_dir,
        &config,
        &tentacle_bin,
        &fixtures_dir,
        &real_binary("TUCK_BIN", "Tuck/target/debug/tuck"),
        &tuck_config,
        &audit_url,
        &gate_token,
        Some(&wrong_key),
        &[],
    );
    let (code, logs) = up.wait_exit(Duration::from_secs(30));
    assert_eq!(code, Some(2), "wrong key must fail closed exit 2; logs:\n{logs}");
    assert!(logs.contains("tool_catalog_probe_failed"), "logs:\n{logs}");
    assert!(!state_dir.join("anaphase-caller-credential").exists(), "failed credential probe must leave no plaintext credential file");
    assert!(logs.contains("Unauthenticated"), "logs:\n{logs}");
    assert!(!logs.contains("stack up"), "logs:\n{logs}");
    assert!(!logs.contains("启动前检查通过"), "logs:\n{logs}");
    assert!(!logs.contains("Tuck gate 已认证"), "must fail before Tuck probe; logs:\n{logs}");
    assert!(!logs.contains(&wrong_secret), "logs:\n{logs}");
    assert!(!port_open(anaphase_port), "Anaphase must not start on wrong key");
    assert!(!port_open(tuck_port), "Tuck must not be spawned on wrong key failure");
    assert_eq!(llm_requests.lock().unwrap().len(), 0, "no LLM calls");
    assert_eq!(audit_requests.lock().unwrap().len(), 0, "no safety audit calls");
    assert!(!dir.join("tuck-gateway-audit.chain").exists(), "Tuck must not be touched");

    let _ = tentacle.kill();
    let _ = tentacle.wait();
    let tentacle_logs = read_log_pair(&t_out, &t_err);
    assert!(!tentacle_logs.contains(&good_secret), "tentacle log leaked key");
    assert!(!tentacle_logs.contains(&wrong_secret), "tentacle log leaked wrong key");
    assert!(!tentacle_logs.contains("Bearer "), "tentacle log leaked header");
    assert!(!tentacle_logs.contains("execute tool="), "wrong key must not execute tools");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires built helix-tentacle and Tuck binaries"]
async fn up_real_tuck_gate_auth_failure_fails_closed_without_stack_ready() {
    let dir = temp_dir("tuck-auth-fail");
    let state_dir = dir.join("state");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let tentacle_bin = real_binary("TENTACLE_BIN", "helix-tentacle/target/debug/tentacle");
    let tuck_bin = real_binary("TUCK_BIN", "Tuck/target/debug/tuck");
    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("helix-tentacle/fixtures");

    let gate_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let gate_token_ok = format!("anaphase-e2e.{gate_secret}");
    let wrong_secret = format!("wrong-{}", uuid::Uuid::new_v4());
    let gate_token_bad = format!("anaphase-e2e.{wrong_secret}");
    let caller_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let caller_key = format!("operator-e2e.{caller_secret}");

    let tentacle_port = free_port();
    let tuck_port = free_port();
    let anaphase_port = free_port();
    let (mind_url, _q) = spawn_mock_mind().await;
    let (llm_url, llm_requests) = spawn_http(llm_handler()).await;
    let (flowmodus_url, _f) = spawn_http(flowmodus_handler(llm_url.clone())).await;
    let (audit_url, audit_requests) = spawn_http(audit_handler()).await;
    let config = write_config(
        &dir,
        anaphase_port,
        &events_dir,
        &mind_url,
        &format!("http://127.0.0.1:{tentacle_port}"),
        &llm_url,
        &flowmodus_url,
        &format!("http://127.0.0.1:{tuck_port}"),
    );
    let tuck_config = write_tuck_config(&dir, tuck_port, &gate_secret);

    let mut up = spawn_up(
        &dir,
        &state_dir,
        &config,
        &tentacle_bin,
        &fixtures_dir,
        &tuck_bin,
        &tuck_config,
        &audit_url,
        &gate_token_bad,
        Some(&caller_key),
        &[],
    );
    let (code, logs) = up.wait_exit(Duration::from_secs(60));
    assert_eq!(code, Some(2), "Tuck auth failure must fail closed exit 2; logs:\n{logs}");
    assert!(logs.contains("tuck_gate_auth_failed"), "logs:\n{logs}");
    assert!(!state_dir.join("anaphase-caller-credential").exists(), "failed Tuck preflight must leave no plaintext credential file");
    assert!(!logs.contains("stack up"), "logs:\n{logs}");
    assert!(!logs.contains("启动前检查通过"), "logs:\n{logs}");
    assert!(!logs.contains("Anaphase 就绪"), "Anaphase must not start before Tuck auth clears; logs:\n{logs}");
    assert!(!logs.contains(&caller_secret), "logs:\n{logs}");
    assert!(!logs.contains(&gate_secret), "logs:\n{logs}");
    assert!(!logs.contains(&wrong_secret), "logs:\n{logs}");
    assert!(!port_open(anaphase_port), "Anaphase must not start");
    wait_port_closed(tentacle_port, "tentacle grpc").await;
    wait_port_closed(tuck_port, "tuck gate").await;
    assert_eq!(llm_requests.lock().unwrap().len(), 0, "no LLM calls");
    assert_eq!(audit_requests.lock().unwrap().len(), 0, "no safety audit calls");
    let _ = gate_token_ok;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires built helix-tentacle and Tuck binaries"]
async fn foundation_chat_wrong_caller_key_returns_503_without_side_effects() {
    let dir = temp_dir("wrong-key-chat");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let tentacle_bin = real_binary("TENTACLE_BIN", "helix-tentacle/target/debug/tentacle");
    let tuck_bin = real_binary("TUCK_BIN", "Tuck/target/debug/tuck");
    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("helix-tentacle/fixtures");

    let good_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let keys_path = write_caller_keys_file(&dir, "tentacle-good", &good_secret);
    let tentacle_port = free_port();
    let tentacle_args = vec![
        "--transport".into(),
        "grpc".into(),
        "--plugins-dir".into(),
        fixtures_dir.display().to_string(),
        "--grpc-port".into(),
        tentacle_port.to_string(),
        "--caller-keys".into(),
        keys_path.display().to_string(),
    ];
    let (mut tentacle, t_out, t_err) = spawn_logged(&tentacle_bin, &tentacle_args, &dir, "tentacle");
    wait_tcp_port(tentacle_port, "real tentacle").await;

    let gate_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let gate_token = format!("anaphase-e2e.{gate_secret}");
    let tuck_port = free_port();
    let tuck_config = write_tuck_config(&dir, tuck_port, &gate_secret);
    let tuck_args = vec!["-c".into(), tuck_config.display().to_string()];
    let (mut tuck, tuck_out, tuck_err) = spawn_logged(&tuck_bin, &tuck_args, &dir, "tuck");
    wait_tcp_port(tuck_port, "real tuck").await;

    let (mind_url, _q) = spawn_mock_mind().await;
    let (llm_url, llm_requests) = spawn_http(llm_handler()).await;
    let (flowmodus_url, _f) = spawn_http(flowmodus_handler(llm_url.clone())).await;
    let (audit_url, audit_requests) = spawn_http(audit_handler()).await;
    let port = free_port();
    let config = write_config(
        &dir,
        port,
        &events_dir,
        &mind_url,
        &format!("http://127.0.0.1:{tentacle_port}"),
        &llm_url,
        &flowmodus_url,
        &format!("http://127.0.0.1:{tuck_port}"),
    );

    let wrong_secret = format!("wrong-{}", uuid::Uuid::new_v4());
    let wrong_key = format!("operator-e2e.{wrong_secret}");
    let anaphase_out = dir.join("anaphase.stdout");
    let anaphase_err = dir.join("anaphase.stderr");
    let ao = std::fs::File::create(&anaphase_out).unwrap();
    let ae = std::fs::File::create(&anaphase_err).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_anaphase"))
        .arg("--config")
        .arg(&config)
        .arg("--runtime")
        .arg("foundation")
        .env_remove("ANAPHASE_RUNTIME")
        .env_remove("ANAPHASE_SECURITY_GATE_URL")
        .env_remove("ANAPHASE_TENTACLE_CALLER_KEY_FILE")
        .env(anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED, "1")
        .env("ANAPHASE_SAFETY_AUDIT_URL", &audit_url)
        .env("ANAPHASE_SECURITY_GATE_TOKEN", &gate_token)
        .env("ANAPHASE_TENTACLE_CALLER_KEY", &wrong_key)
        .stdin(Stdio::null())
        .stdout(Stdio::from(ao))
        .stderr(Stdio::from(ae))
        .spawn()
        .unwrap();

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let ready = {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if client.get(format!("{base}/v1/runtime/info")).send().await.map(|r| r.status().is_success()).unwrap_or(false) {
                break true;
            }
            if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                break false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    assert!(ready, "anaphase not ready; logs=\n{}", read_log_pair(&anaphase_out, &anaphase_err));

    let llm_before = llm_requests.lock().unwrap().len();
    let audit_before = audit_requests.lock().unwrap().len();
    let tuck_audit_path = dir.join("tuck-gateway-audit.chain");
    let tuck_audit_before = std::fs::read_to_string(&tuck_audit_path).unwrap_or_default().lines().count();

    let resp = client.post(format!("{base}/v1/chat")).json(&json!({"message": "What is 7 + 7?"})).send().await.unwrap();
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    assert_eq!(status, 503, "body={body}");
    assert_eq!(body["error"], "foundation_unavailable", "body={body}");
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(detail.contains("tentacle_caller_key_rejected"), "detail={detail}");
    assert!(detail.contains("Unauthenticated"), "detail={detail}");
    assert_eq!(event_file_count(&events_dir), 0, "wrong key must not create events");
    assert_eq!(llm_requests.lock().unwrap().len(), llm_before, "wrong key must not call LLM");
    assert_eq!(audit_requests.lock().unwrap().len(), audit_before, "wrong key must not call safety audit");
    let tuck_audit_after = std::fs::read_to_string(&tuck_audit_path).unwrap_or_default();
    assert_eq!(tuck_audit_after.lines().count(), tuck_audit_before, "wrong key must not add Tuck gate rows");

    let _ = child.kill();
    let _ = child.wait();
    let tentacle_logs = read_log_pair(&t_out, &t_err);
    assert!(!tentacle_logs.contains("execute tool="), "wrong key must not execute tools:\n{tentacle_logs}");
    let all = format!(
        "{tentacle_logs}\n{}\n{}\n{}",
        read_log_pair(&tuck_out, &tuck_err),
        read_log_pair(&anaphase_out, &anaphase_err),
        tuck_audit_after,
    );
    for secret in [good_secret.as_str(), gate_secret.as_str(), wrong_secret.as_str()] {
        assert!(!all.contains(secret), "secret leaked in wrong-key run");
    }
    assert!(!all.contains("Bearer "), "Bearer header leaked in wrong-key run");
    let _ = tentacle.kill();
    let _ = tentacle.wait();
    let _ = tuck.kill();
    let _ = tuck.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires built helix-tentacle and Tuck binaries"]
async fn foundation_chat_empty_tentacle_caller_table_returns_503_without_side_effects() {
    let dir = temp_dir("empty-table-chat");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let tentacle_bin = real_binary("TENTACLE_BIN", "helix-tentacle/target/debug/tentacle");
    let tuck_bin = real_binary("TUCK_BIN", "Tuck/target/debug/tuck");
    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("helix-tentacle/fixtures");

    let empty_keys = dir.join("empty-caller-keys.json");
    std::fs::write(&empty_keys, serde_json::to_string_pretty(&json!({"service": "tentacle", "keys": []})).unwrap()).unwrap();
    let tentacle_port = free_port();
    let tentacle_args = vec![
        "--transport".into(),
        "grpc".into(),
        "--plugins-dir".into(),
        fixtures_dir.display().to_string(),
        "--grpc-port".into(),
        tentacle_port.to_string(),
        "--caller-keys".into(),
        empty_keys.display().to_string(),
    ];
    let (mut tentacle, t_out, t_err) = spawn_logged(&tentacle_bin, &tentacle_args, &dir, "tentacle-empty");
    wait_tcp_port(tentacle_port, "real tentacle with empty key table").await;

    let gate_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let gate_token = format!("anaphase-e2e.{gate_secret}");
    let tuck_port = free_port();
    let tuck_config = write_tuck_config(&dir, tuck_port, &gate_secret);
    let tuck_args = vec!["-c".into(), tuck_config.display().to_string()];
    let (mut tuck, tuck_out, tuck_err) = spawn_logged(&tuck_bin, &tuck_args, &dir, "tuck-empty");
    wait_tcp_port(tuck_port, "real tuck for empty table").await;

    let (mind_url, _q) = spawn_mock_mind().await;
    let (llm_url, llm_requests) = spawn_http(llm_handler()).await;
    let (flowmodus_url, _f) = spawn_http(flowmodus_handler(llm_url.clone())).await;
    let (audit_url, audit_requests) = spawn_http(audit_handler()).await;
    let port = free_port();
    let config = write_config(
        &dir,
        port,
        &events_dir,
        &mind_url,
        &format!("http://127.0.0.1:{tentacle_port}"),
        &llm_url,
        &flowmodus_url,
        &format!("http://127.0.0.1:{tuck_port}"),
    );

    let empty_secret = format!("empty-table-{}", uuid::Uuid::new_v4());
    let empty_key = format!("empty-table.{empty_secret}");
    let anaphase_out = dir.join("anaphase.stdout");
    let anaphase_err = dir.join("anaphase.stderr");
    let ao = std::fs::File::create(&anaphase_out).unwrap();
    let ae = std::fs::File::create(&anaphase_err).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_anaphase"))
        .arg("--config")
        .arg(&config)
        .arg("--runtime")
        .arg("foundation")
        .env_remove("ANAPHASE_RUNTIME")
        .env_remove("ANAPHASE_SECURITY_GATE_URL")
        .env_remove("ANAPHASE_TENTACLE_CALLER_KEY_FILE")
        .env(anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED, "1")
        .env("ANAPHASE_SAFETY_AUDIT_URL", &audit_url)
        .env("ANAPHASE_SECURITY_GATE_TOKEN", &gate_token)
        .env("ANAPHASE_TENTACLE_CALLER_KEY", &empty_key)
        .stdin(Stdio::null())
        .stdout(Stdio::from(ao))
        .stderr(Stdio::from(ae))
        .spawn()
        .unwrap();

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let ready = {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if client.get(format!("{base}/v1/runtime/info")).send().await.map(|r| r.status().is_success()).unwrap_or(false) {
                break true;
            }
            if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                break false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    assert!(ready, "anaphase not ready; logs=\n{}", read_log_pair(&anaphase_out, &anaphase_err));

    let llm_before = llm_requests.lock().unwrap().len();
    let audit_before = audit_requests.lock().unwrap().len();
    let tuck_audit_path = dir.join("tuck-gateway-audit.chain");
    let tuck_audit_before = std::fs::read_to_string(&tuck_audit_path).unwrap_or_default().lines().count();

    let resp = client.post(format!("{base}/v1/chat")).json(&json!({"message": "What is 7 + 7?"})).send().await.unwrap();
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    assert_eq!(status, 503, "body={body}");
    assert_eq!(body["error"], "foundation_unavailable", "body={body}");
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(detail.contains("tentacle_caller_key_rejected"), "detail={detail}");
    assert!(detail.contains("GATE_AUTH_UNAVAILABLE"), "empty table must surface the named Tentacle auth guard: detail={detail}");
    assert_eq!(event_file_count(&events_dir), 0, "empty caller table must not create events");
    assert_eq!(llm_requests.lock().unwrap().len(), llm_before, "empty caller table must not call LLM");
    assert_eq!(audit_requests.lock().unwrap().len(), audit_before, "empty caller table must not call safety audit");
    let tuck_audit_after = std::fs::read_to_string(&tuck_audit_path).unwrap_or_default();
    assert_eq!(tuck_audit_after.lines().count(), tuck_audit_before, "empty caller table must not add Tuck gate rows");

    let _ = child.kill();
    let _ = child.wait();
    let tentacle_logs = read_log_pair(&t_out, &t_err);
    assert!(!tentacle_logs.contains("execute tool="), "empty caller table must not execute tools:\n{tentacle_logs}");
    let all = format!(
        "{tentacle_logs}\n{}\n{}\n{}",
        read_log_pair(&tuck_out, &tuck_err),
        read_log_pair(&anaphase_out, &anaphase_err),
        tuck_audit_after,
    );
    for secret in [gate_secret.as_str(), empty_secret.as_str()] {
        assert!(!all.contains(secret), "secret leaked in empty-table run");
    }
    assert!(!all.contains("Bearer "), "Bearer header leaked in empty-table run");
    let _ = tentacle.kill();
    let _ = tentacle.wait();
    let _ = tuck.kill();
    let _ = tuck.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn write_env_audit_wrapper(dir: &Path, name: &str, real_bin: &Path, capture: &Path) -> PathBuf {
    let path = dir.join(format!("{name}-env-wrapper.sh"));
    let script = format!(
        "#!/bin/sh\nset -eu\nif [ \"${{ANAPHASE_TENTACLE_CALLER_KEY+x}}\" = \"x\" ]; then printf 'key_set\\n' >> {}; else printf 'key_unset\\n' >> {}; fi\nif [ \"${{ANAPHASE_TENTACLE_CALLER_KEY_FILE+x}}\" = \"x\" ]; then printf 'file_set\\n' >> {}; else printf 'file_unset\\n' >> {}; fi\nexec {} \"$@\"\n",
        sh_quote(&capture.to_string_lossy()),
        sh_quote(&capture.to_string_lossy()),
        sh_quote(&capture.to_string_lossy()),
        sh_quote(&capture.to_string_lossy()),
        sh_quote(&real_bin.to_string_lossy()),
    );
    std::fs::write(&path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

fn write_real_mind_config(dir: &Path, port: u16) -> PathBuf {
    let base = dir.join("mind");
    for sub in ["parquet", "deep_cold", "human_views", "lodestone"] {
        std::fs::create_dir_all(base.join("data").join(sub)).unwrap();
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("helix-mind");
    std::fs::copy(repo.join("gene_lock.md.example"), base.join("gene_lock.md")).unwrap();
    let config = format!(
        r#"[storage]
sqlite_path = "{}"
parquet_dir = "{}"
deep_cold_dir = "{}"
human_view_dir = "{}"
lodestone_dir = "{}"

[gene_lock]
file_path = "{}"

[api]
listen_addr = "127.0.0.1:{port}"
layer1_enabled = true
layer2_enabled = true
"#,
        base.join("data/helix_mind.db").display(),
        base.join("data/parquet").display(),
        base.join("data/deep_cold").display(),
        base.join("data/human_views").display(),
        base.join("data/lodestone").display(),
        base.join("gene_lock.md").display(),
    );
    let path = base.join("config.toml");
    std::fs::write(&path, config).unwrap();
    path
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires real helix-tentacle, Tuck, helix-mind, FlowModus, Cellrix binaries"]
async fn up_real_stack_isolated_caller_key_env_and_real_mind_nonempty_memory() {
    run_real_mind_env_and_memory_scenario(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires real helix-tentacle, Tuck, helix-mind, FlowModus, Cellrix binaries"]
async fn up_real_stack_isolated_caller_key_file_env_and_real_mind_nonempty_memory() {
    run_real_mind_env_and_memory_scenario(true).await;
}

async fn run_real_mind_env_and_memory_scenario(key_via_file: bool) {
    let dir = temp_dir(if key_via_file { "real-mind-env-file" } else { "real-mind-env-direct" });
    let state_dir = dir.join("state");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let tentacle_bin = real_binary("TENTACLE_BIN", "helix-tentacle/target/debug/tentacle");
    let tuck_bin = real_binary("TUCK_BIN", "Tuck/target/debug/tuck");
    let mind_bin = real_binary("MIND_BIN", "helix-mind/target/debug/helix-mind-cli");
    let fm_dir = repo_root.join("FlowModus/flowmodus-rs");
    let fm_bin = std::env::var("FLOWMODUS_BIN")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| fm_dir.join("target/debug/flowmodus"));
    assert!(fm_bin.exists(), "FlowModus binary missing: {}", fm_bin.display());
    let cellrix_bin = std::env::var("CELLRIX_BIN")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root.join("Cellrix/target/debug/cellrix-cli"));
    assert!(cellrix_bin.exists(), "cellrix-cli missing: {}", cellrix_bin.display());
    let fixtures_dir = repo_root.join("helix-tentacle/fixtures");

    let tuck_capture = dir.join("tuck.env");
    let mind_capture = dir.join("mind.env");
    let fm_capture = dir.join("flowmodus.env");
    let cellrix_capture = dir.join("cellrix.env");
    let tuck_wrapper = write_env_audit_wrapper(&dir, "tuck", &tuck_bin, &tuck_capture);
    let mind_wrapper = write_env_audit_wrapper(&dir, "mind", &mind_bin, &mind_capture);
    let fm_wrapper = write_env_audit_wrapper(&dir, "flowmodus", &fm_bin, &fm_capture);
    let cellrix_wrapper = write_env_audit_wrapper(&dir, "cellrix", &cellrix_bin, &cellrix_capture);

    let mind_port = free_port();
    let mind_cfg = write_real_mind_config(&dir, mind_port);
    let mind_url = format!("http://127.0.0.1:{mind_port}");
    let fm_port = free_port();
    let chain_path = dir.join("chain.json");
    std::fs::write(
        &chain_path,
        serde_json::to_string_pretty(&json!({
            "version": 1,
            "components": [{
                "name": "flowmodus-serve",
                "port": fm_port,
                "health_path": "/api/status",
                "order": 4
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let gate_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let gate_token = format!("anaphase-e2e.{gate_secret}");
    let tuck_port = free_port();
    let tuck_config = write_tuck_config(&dir, tuck_port, &gate_secret);
    let (llm_url, llm_requests) = spawn_http(llm_handler()).await;
    let (flowmodus_url, _f) = spawn_http(flowmodus_handler(llm_url.clone())).await;
    let (audit_url, _a) = spawn_http(audit_handler()).await;
    let anaphase_port = free_port();
    let web_port = free_port();
    let tentacle_port = free_port();
    let config = write_config(
        &dir,
        anaphase_port,
        &events_dir,
        &mind_url,
        &format!("http://127.0.0.1:{tentacle_port}"),
        &llm_url,
        &flowmodus_url,
        &format!("http://127.0.0.1:{tuck_port}"),
    );

    let secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let operator_key = format!("operator-e2e.{secret}");
    let key_dir = dir.join("operator-key-dir");
    let key_file_path = key_dir.join("operator-key");
    let key_file_str = key_file_path.display().to_string();
    if key_via_file {
        std::fs::create_dir_all(&key_dir).unwrap();
        std::fs::write(&key_file_path, format!("{operator_key}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&key_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::set_permissions(&key_file_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
    let fm_dir_str = fm_dir.display().to_string();
    let mind_cfg_str = mind_cfg.display().to_string();
    let chain_str = chain_path.display().to_string();
    let mind_wrapper_str = mind_wrapper.display().to_string();
    let fm_wrapper_str = fm_wrapper.display().to_string();
    let cellrix_wrapper_str = cellrix_wrapper.display().to_string();
    let web_port_str = web_port.to_string();
    let mut extra_envs = vec![
        ("ANAPHASE_RUNTIME", "legacy"),
        ("HELIX_MIND_BIN", mind_wrapper_str.as_str()),
        ("HELIX_MIND_CONFIG", mind_cfg_str.as_str()),
        ("FLOWMODUS_BIN", fm_wrapper_str.as_str()),
        ("FLOWMODUS_DIR", fm_dir_str.as_str()),
        ("HELIX_CHAIN_FILE", chain_str.as_str()),
        ("HELIX_CELLRIX_CLI", cellrix_wrapper_str.as_str()),
        ("WEB_PORT", web_port_str.as_str()),
    ];
    if key_via_file {
        extra_envs.push(("ANAPHASE_TENTACLE_CALLER_KEY_FILE", key_file_str.as_str()));
    }
    let direct_key = if key_via_file { None } else { Some(operator_key.as_str()) };
    let mut up = spawn_up(
        &dir,
        &state_dir,
        &config,
        &tentacle_bin,
        &fixtures_dir,
        &tuck_wrapper,
        &tuck_config,
        &audit_url,
        &gate_token,
        direct_key,
        &extra_envs,
    );
    let logs = up.wait_ready(Duration::from_secs(60));
    assert!(logs.contains("[deprecated] ANAPHASE_RUNTIME=legacy"), "explicit legacy must print deprecation warning:\n{logs}");
    assert!(logs.contains("WebUI 传输: 显式 legacy"), "explicit legacy must keep legacy stdio WebUI transport:\n{logs}");
    assert!(logs.contains("Mind 就绪"), "real Mind not ready:\n{logs}");
    assert!(logs.contains("FlowModus 读面就绪"), "real FlowModus not ready:\n{logs}");

    // Child environment audit: Tuck/Mind/FlowModus/Cellrix must not inherit
    // either caller-key env var. Wrappers only record set/unset, never values.
    for (name, path) in [("tuck", &tuck_capture), ("mind", &mind_capture), ("flowmodus", &fm_capture), ("cellrix", &cellrix_capture)] {
        let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{name} env capture missing ({e}); logs:\n{logs}"));
        assert!(text.contains("key_unset") && text.contains("file_unset"), "{name} missing unset capture: {text}");
        assert!(!text.contains("key_set") && !text.contains("file_set"), "{name} inherited caller-key env: {text}");
    }

    // Protected credential/launcher checks.
    let credential_path = state_dir.join("anaphase-caller-credential");
    let launcher_path = state_dir.join("anaphase-launcher.sh");
    let credential_text = std::fs::read_to_string(&credential_path).unwrap();
    assert_eq!(credential_text.trim_end_matches(['\r', '\n']), operator_key);
    let launcher_text = std::fs::read_to_string(&launcher_path).unwrap();
    assert!(!launcher_text.contains(&secret), "launcher contains secret");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&state_dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(&credential_path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(&launcher_path).unwrap().permissions().mode() & 0o777, 0o700);
    }

    // Real Helix-Mind writes and retrieves a non-empty node via real gRPC.
    let mind = GrpcMindAdapter::new(&mind_url, MindConfig::default()).await.expect("connect real helix-mind");
    let marker = format!("switch3amemory{}", uuid::Uuid::new_v4().simple());
    let content = format!("{marker} real Helix-Mind non-empty memory marker for default-switch-3a");
    let node_id = mind.remember_node(&content, 2, &[]).await.expect("real Mind Remember RPC");
    assert!(!node_id.is_empty(), "real Mind returned empty node id");
    let seeded = mind.query(&marker, false).await.expect("real Mind Query RPC");
    assert!(
        seeded.nodes.iter().any(|n| n.id == node_id && n.content.contains(&marker)),
        "real Mind query must return non-empty seeded node {node_id}; got {:?}",
        seeded.nodes.iter().map(|n| (&n.id, &n.content)).collect::<Vec<_>>()
    );

    // Real Anaphase /v1/chat with real Mind + real Tentacle + real Tuck.
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://127.0.0.1:{anaphase_port}");
    let resp = client.post(format!("{base}/v1/chat")).json(&json!({"message": format!("{marker}: what is 7 + 7?")})).send().await.unwrap();
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    assert_eq!(status, 200, "body={body}\nlogs:\n{}", up.logs());
    assert_eq!(body["success"], true, "body={body}");
    assert_eq!(body["reply"], "The answer is 14.", "body={body}");
    // Explicit `ANAPHASE_RUNTIME=legacy` keeps legacy semantics: memory
    // injection is recorded in the session event stream (context/inject),
    // not the Foundation response/journal.
    let events = read_session_events(&events_dir);
    let inject = events.iter().find(|r| r["type"] == "context/inject").expect("context/inject session event");
    let injected_nodes = inject
        .pointer("/data/choice/memory_retrieval/nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let memory_ids: Vec<String> = injected_nodes
        .iter()
        .filter_map(|n| n.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();
    assert!(
        memory_ids.iter().any(|v| v == &node_id),
        "legacy context/inject must include real Mind node {node_id}: {memory_ids:?}"
    );
    assert!(
        inject.pointer("/data/choice/memory_retrieval/nodes_returned").and_then(Value::as_u64).unwrap_or(0) >= 1,
        "legacy context/inject must show non-empty nodes: {inject}"
    );
    let llm_seen = llm_requests.lock().unwrap().clone();
    assert!(
        llm_seen
            .iter()
            .any(|r| r.body.contains(&marker) && r.body.contains("real Helix-Mind non-empty memory marker for default-switch-3a")),
        "model prompt must contain real Mind memory content; requests={:?}",
        llm_seen.iter().map(|r| r.body.chars().take(500).collect::<String>()).collect::<Vec<_>>()
    );

    // Cellrix WebUI's --exec path must also launch Anaphase through the
    // launcher and stay alive (does not break cockpit/WebUI tool path).
    let web_client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(30)).build().unwrap();
    let web_resp = web_client.get(format!("http://127.0.0.1:{web_port}/state")).send().await.expect("Cellrix WebUI /state");
    assert_eq!(web_resp.status().as_u16(), 200);
    let web_body = web_resp.text().await.unwrap();
    assert!(!web_body.contains("UNREACHABLE"), "Cellrix WebUI live Anaphase unreachable: {web_body}");
    // Cellrix WebUI runs in its own process group so shutdown can stop it and
    // its stdio Anaphase child together; identify the live child by descent
    // from up rather than by inheriting up's process group.
    let live_descendants = descendants_of(up.child.id());
    let stdio_anaphase = parse_ppid_table()
        .into_iter()
        .any(|(pid, _, cmd)| live_descendants.contains(&pid) && cmd.contains("target/debug/anaphase") && cmd.contains("--mode stdio"));
    assert!(stdio_anaphase, "Cellrix WebUI did not leave an Anaphase --mode stdio child alive");
    println!(
        "real-mind-nonempty evidence: key_source={} node_id={} legacy_context_inject_node_ids={:?} child_env_captures=tuck,mind,flowmodus,cellrix:key_unset,file_unset cellrix_web_state=connected",
        if key_via_file { "file" } else { "direct" },
        node_id,
        memory_ids
    );

    let allowed_plaintext: Vec<&Path> =
        if key_via_file { vec![credential_path.as_path(), key_file_path.as_path()] } else { vec![credential_path.as_path()] };
    assert_no_secret_in_tree(&dir, &[secret.as_str(), gate_secret.as_str()], None, &allowed_plaintext);
    let all_logs = up.logs();
    assert!(!all_logs.contains(&secret), "caller key leaked in up output");
    assert!(!all_logs.contains(&gate_secret), "gate secret leaked in up output");
    for (name, path) in [
        ("tentacle", dir.join("tentacle.stdout")),
        ("mind", dir.join("mind.env")),
        ("tuck", dir.join("tuck.env")),
        ("flowmodus", dir.join("flowmodus.env")),
        ("cellrix", dir.join("cellrix.env")),
    ] {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(!text.contains(&secret), "{name} leaked caller key: {text}");
        assert!(!text.contains("Bearer "), "{name} leaked Bearer token: {text}");
    }

    up.kill();
    wait_port_closed(anaphase_port, "anaphase").await;
    wait_port_closed(mind_port, "real mind").await;
    wait_port_closed(tuck_port, "tuck").await;
    let _ = std::fs::remove_dir_all(&dir);
}

// ===========================================================================
// default-switch-3c: real-process SIGTERM/SIGINT graceful shutdown + B17
// governance reachable through `up`'s Tuck config source.
// ===========================================================================

struct RealUpFixture {
    dir: TempDir,
    state_dir: PathBuf,
    anaphase_port: u16,
    tentacle_port: u16,
    tuck_port: u16,
    web_port: u16,
    config: PathBuf,
    tuck_config: PathBuf,
    tentacle_bin: PathBuf,
    tuck_bin: PathBuf,
    fixtures_dir: PathBuf,
    gate_token: String,
    audit_url: String,
}

async fn prepare_real_up(name: &str, llm_url: &str) -> RealUpFixture {
    let dir = temp_dir(name);
    let state_dir = dir.join("state");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let tentacle_bin = real_binary("TENTACLE_BIN", "helix-tentacle/target/debug/tentacle");
    let tuck_bin = real_binary("TUCK_BIN", "Tuck/target/debug/tuck");
    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("helix-tentacle/fixtures");
    assert!(tentacle_bin.exists(), "missing real tentacle binary: {}", tentacle_bin.display());
    assert!(tuck_bin.exists(), "missing real tuck binary: {}", tuck_bin.display());
    let gate_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let gate_token = format!("anaphase-e2e.{gate_secret}");
    let tentacle_port = free_port();
    let tuck_port = free_port();
    let anaphase_port = free_port();
    let web_port = free_port();
    let (mind_url, _queries) = spawn_mock_mind().await;
    let (flowmodus_url, _fm) = spawn_http(flowmodus_handler(llm_url.to_string())).await;
    let (audit_url, _audit) = spawn_http(audit_handler()).await;
    let config = write_config(
        &dir,
        anaphase_port,
        &events_dir,
        &mind_url,
        &format!("http://127.0.0.1:{tentacle_port}"),
        llm_url,
        &flowmodus_url,
        &format!("http://127.0.0.1:{tuck_port}"),
    );
    let tuck_config = write_tuck_config(&dir, tuck_port, &gate_secret);
    RealUpFixture {
        dir,
        state_dir,
        anaphase_port,
        tentacle_port,
        tuck_port,
        web_port,
        config,
        tuck_config,
        tentacle_bin,
        tuck_bin,
        fixtures_dir,
        gate_token,
        audit_url,
    }
}

impl RealUpFixture {
    fn spawn(&self, extra: &[(&str, &str)]) -> UpRun {
        let web = self.web_port.to_string();
        let mut envs = vec![("WEB_PORT", web.as_str())];
        envs.extend_from_slice(extra);
        spawn_up(
            &self.dir,
            &self.state_dir,
            &self.config,
            &self.tentacle_bin,
            &self.fixtures_dir,
            &self.tuck_bin,
            &self.tuck_config,
            &self.audit_url,
            &self.gate_token,
            None,
            &envs,
        )
    }

    fn credential(&self) -> PathBuf {
        self.state_dir.join("anaphase-caller-credential")
    }
    fn launcher(&self) -> PathBuf {
        self.state_dir.join("anaphase-launcher.sh")
    }
    fn ports(&self) -> [u16; 4] {
        [self.anaphase_port, self.tentacle_port, self.tuck_port, self.web_port]
    }
}

fn parse_ppid_table() -> Vec<(u32, u32, String)> {
    let out = Command::new("ps").args(["-axo", "pid=,ppid=,command="]).output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            // ps pads columns with runs of spaces; split_whitespace (not splitn on
            // whitespace) is required or every ppid field parses as empty.
            let mut parts = line.split_whitespace();
            let pid = parts.next()?.parse().ok()?;
            let ppid = parts.next()?.parse().ok()?;
            let cmd = parts.collect::<Vec<_>>().join(" ");
            Some((pid, ppid, cmd))
        })
        .collect()
}

fn descendants_of(root: u32) -> Vec<u32> {
    let table = parse_ppid_table();
    let mut found = std::collections::BTreeSet::new();
    let mut frontier = vec![root];
    while let Some(parent) = frontier.pop() {
        for (pid, ppid, _) in &table {
            if *ppid == parent && found.insert(*pid) {
                frontier.push(*pid);
            }
        }
    }
    found.into_iter().collect()
}

fn pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn listening_pids(port: u16) -> Vec<u32> {
    let out = Command::new("lsof").args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-t"]).output().ok();
    let Some(out) = out else { return Vec::new() };
    String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.trim().parse().ok()).collect()
}

async fn wait_all_dead(pids: &[u32], what: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let alive: Vec<u32> = pids.iter().copied().filter(|p| pid_alive(*p)).collect();
        if alive.is_empty() {
            return;
        }
        if Instant::now() >= deadline {
            panic!("{what}: processes still alive after {timeout:?}: {alive:?}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn assert_no_cmdline_contains(needle: &str) {
    let survivors: Vec<(u32, String)> = parse_ppid_table()
        .into_iter()
        .filter(|(pid, _, cmd)| *pid != std::process::id() && cmd.contains(needle))
        .map(|(pid, _, cmd)| (pid, cmd))
        .collect();
    assert!(survivors.is_empty(), "leftover process(es) mentioning {needle}: {survivors:?}");
}

fn assert_log_order(logs: &str, needles: &[&str]) {
    let mut at = 0usize;
    for needle in needles {
        let Some(rel) = logs[at..].find(needle) else {
            panic!("missing or out-of-order log {needle:?}\n--- logs ---\n{logs}");
        };
        at += rel + needle.len();
    }
}

async fn assert_governed_health(port: u16) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let health: Value = client.get(format!("http://127.0.0.1:{port}/v1/health")).send().await.unwrap().json().await.unwrap();
    println!("3c health port={port} json={health}");
    let gov = &health["governance"];
    assert_eq!(gov["state"], "governed", "health={health}");
    assert_eq!(gov["preconditions_total"], 2, "health={health}");
    let readable: Vec<&str> = gov["preconditions_readable"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert_eq!(readable, vec!["tuck_endpoint", "tuck_audit_path"], "health={health}");
    assert!(health["ok"].as_bool().unwrap(), "configured checks should be healthy: {health}");
}

/// Slow async LLM: notifies `arrived` when a chat completion request reaches
/// the model, then blocks until `release.notify_waiters/one`. Unlike the sync
/// mock above it never stalls the current-thread runtime.
async fn spawn_slow_llm() -> (String, tokio::sync::mpsc::UnboundedReceiver<()>, Arc<tokio::sync::Notify>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let release = Arc::new(tokio::sync::Notify::new());
    let rel = release.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let tx = tx.clone();
            let rel = rel.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(req) = parse_http(&buf) {
                        let is_chat = req.method == "POST" && req.path.contains("chat/completions");
                        if is_chat {
                            let _ = tx.send(());
                            rel.notified().await;
                        }
                        let body = json!({
                            "choices": [{ "message": { "content": "slow answer completed" } }]
                        })
                        .to_string();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.shutdown().await;
                        return;
                    }
                    if buf.len() > 2_000_000 {
                        return;
                    }
                }
            });
        }
    });
    (format!("http://{addr}"), rx, release)
}

async fn send_signal(pid: u32, sig: &str) {
    let status = Command::new("kill").args([sig, &pid.to_string()]).status().unwrap();
    assert!(status.success(), "kill {sig} {pid} failed");
}

async fn cleanup_fixture(fix: &RealUpFixture) {
    for port in fix.ports() {
        wait_port_closed(port, "post-shutdown port").await;
    }
    assert!(!fix.credential().exists(), "credential file must be deleted after shutdown");
    assert!(!fix.launcher().exists(), "launcher script must be deleted after shutdown");
    assert!(fix.state_dir.exists(), "state dir itself is kept; only credential/launcher deleted");
    assert_no_cmdline_contains(&fix.dir.to_string_lossy());
    println!(
        "3c cleanup fixture={} ports_closed=true credential_absent=true launcher_absent=true state_dir_kept=true no_leftover_cmdline=true",
        fix.dir.display()
    );
    let _ = std::fs::remove_dir_all(&fix.dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires built helix-tentacle and Tuck binaries"]
async fn up_3c_sigterm_noninteractive_hold_governed_clean_shutdown() {
    let (llm_url, _llm_reqs) = spawn_http(llm_handler()).await;
    let fix = prepare_real_up("3c-hold", &llm_url).await;
    let mut up = fix.spawn(&[]);
    let logs = up.wait_ready(Duration::from_secs(90));
    assert!(logs.contains("Tuck gate 就绪且认证通过"), "logs:\n{logs}");
    assert!(logs.contains("Anaphase governance source (Tuck config)"), "logs:\n{logs}");
    assert_governed_health(fix.anaphase_port).await;

    let launcher = fix.launcher();
    let launcher_text = std::fs::read_to_string(&launcher).expect("launcher exists before shutdown");
    assert!(launcher_text.contains("ANAPHASE_TENTACLE_CALLER_KEY"));
    assert!(fix.credential().exists());
    let tracked = descendants_of(up.child.id());
    let mut listeners: Vec<u32> = fix.ports().iter().flat_map(|p| listening_pids(*p)).collect();
    listeners.sort_unstable();
    listeners.dedup();
    assert!(!tracked.is_empty(), "up should have live descendants before shutdown");

    send_signal(up.child.id(), "-TERM").await;
    let (code, logs) = up.wait_exit(Duration::from_secs(30));
    assert_eq!(code, Some(0), "SIGTERM graceful exit must be 0\nlogs:\n{logs}");
    assert_log_order(
        &logs,
        &[
            "[shutdown] begin signal=SIGTERM",
            "[shutdown] Anaphase stopped",
            "[shutdown] Cellrix stopped",
            "[shutdown] Tuck stopped",
            "[shutdown] Tentacle stopped",
            "[shutdown] cleared caller credential and launcher",
            "[shutdown] all descendants stopped",
            "== stack down ==",
        ],
    );
    for port in [fix.anaphase_port, fix.tentacle_port, fix.tuck_port] {
        wait_port_closed(port, "anaphase/tentacle/tuck port").await;
    }
    wait_all_dead(&tracked, "up descendants", Duration::from_secs(5)).await;
    wait_all_dead(&listeners, "port listeners", Duration::from_secs(5)).await;
    println!("3c hold up_exit={code:?} tracked={tracked:?} listeners={listeners:?}\n{logs}");
    cleanup_fixture(&fix).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires built helix-tentacle and Tuck binaries"]
async fn up_3c_sigterm_inflight_sse_drains_journal_and_cleans_after_drain() {
    let (llm_url, mut arrived, release) = spawn_slow_llm().await;
    let fix = prepare_real_up("3c-inflight", &llm_url).await;
    let mut up = fix.spawn(&[("ANAPHASE_RUNTIME", "foundation"), ("ANAPHASE_SHUTDOWN_GRACE_SECS", "10")]);
    let logs = up.wait_ready(Duration::from_secs(90));
    assert!(logs.contains("WebUI 就绪"), "real Cellrix WebUI should be up; logs:\n{logs}");
    assert_governed_health(fix.anaphase_port).await;

    let tracked = descendants_of(up.child.id());
    let mut listeners: Vec<u32> = fix.ports().iter().flat_map(|p| listening_pids(*p)).collect();
    listeners.sort_unstable();
    listeners.dedup();

    let url = format!("http://127.0.0.1:{}/v1/chat", fix.anaphase_port);
    let chat = tokio::spawn(async move {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(url)
            .header("Accept", "text/event-stream")
            .json(&json!({ "message": "in-flight SSE must drain completely" }))
            .send()
            .await
    });
    tokio::time::timeout(Duration::from_secs(20), arrived.recv())
        .await
        .expect("in-flight chat never reached LLM")
        .expect("slow LLM arrival channel closed");

    // The credential/launcher are still present while the request is in flight.
    assert!(fix.credential().exists());
    assert!(fix.launcher().exists());
    send_signal(up.child.id(), "-TERM").await;

    // Give up's shutdown path time to reach Anaphase; it must still be waiting
    // for the drain (not exited, credential/launcher not yet removed).
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(up.child.try_wait().unwrap().is_none(), "up exited before in-flight drain\n{}", up.logs());
    assert!(fix.credential().exists(), "credential removed while Anaphase still draining");
    assert!(fix.launcher().exists(), "launcher removed while Anaphase still draining");

    release.notify_waiters();
    let resp = tokio::time::timeout(Duration::from_secs(15), chat)
        .await
        .expect("in-flight chat did not complete after drain release")
        .unwrap()
        .expect("in-flight chat request failed");
    assert_eq!(resp.status().as_u16(), 200, "logs:\n{}", up.logs());
    let content_type = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    assert!(content_type.contains("text/event-stream"), "content-type={content_type}");
    let body = resp.text().await.unwrap();
    assert!(body.ends_with("\n\n"), "SSE body must end with a complete blank-line frame: {body:?}");
    let data_line = body.lines().find(|l| l.starts_with("data:")).expect("SSE data line");
    let payload: Value =
        serde_json::from_str(data_line.trim_start_matches("data:").trim()).unwrap_or_else(|e| panic!("SSE JSON parse failed: {e}: {body}"));
    assert_eq!(payload["runtime"], "foundation", "payload={payload}");
    assert_eq!(payload["done"], true, "payload={payload}");
    assert_eq!(payload["success"], true, "payload={payload}");
    assert_eq!(payload["reply"], "slow answer completed", "payload={payload}");
    assert!(payload["period_id"].as_str().map(|s| !s.is_empty()).unwrap_or(false), "payload={payload}");
    let jpath = PathBuf::from(payload["journal_path"].as_str().expect("journal_path"));
    let raw = std::fs::read_to_string(&jpath).unwrap_or_else(|e| panic!("read journal {}: {e}", jpath.display()));
    assert!(raw.ends_with('\n'), "journal must end with a complete line: {}", jpath.display());
    let mut kinds = Vec::new();
    for (i, line) in raw.lines().filter(|l| !l.trim().is_empty()).enumerate() {
        let row: Value =
            serde_json::from_str(line).unwrap_or_else(|e| panic!("journal line {} is not valid JSON (truncated?): {e}: {line}", i + 1));
        if let Some(kind) = row.pointer("/data/kernel/event/kind").and_then(|v| v.as_str()) {
            kinds.push(kind.to_string());
        }
    }
    assert_eq!(kinds.first().map(String::as_str), Some("job_started"), "journal kinds={kinds:?}");
    assert_eq!(kinds.last().map(String::as_str), Some("job_completed"), "journal kinds={kinds:?}");

    let (code, logs) = up.wait_exit(Duration::from_secs(30));
    assert_eq!(code, Some(0), "graceful drain must exit 0\nlogs:\n{logs}");
    assert_log_order(
        &logs,
        &[
            "[shutdown] begin signal=SIGTERM",
            "[shutdown] Anaphase stopped",
            "[shutdown] cleared caller credential and launcher",
            "[shutdown] all descendants stopped",
            "== stack down ==",
        ],
    );
    wait_all_dead(&tracked, "up descendants", Duration::from_secs(5)).await;
    wait_all_dead(&listeners, "port listeners", Duration::from_secs(5)).await;
    println!("3c inflight sse_status=200 content_type={content_type} sse_body={body:?} journal_path={} journal_kinds={kinds:?} journal_whole_lines_parsed=true up_exit={code:?}\n{logs}", jpath.display());
    cleanup_fixture(&fix).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires built helix-tentacle and Tuck binaries"]
async fn up_3c_sigterm_drain_timeout_is_named_exit_3_and_still_cleans_stack() {
    let (llm_url, mut arrived, release) = spawn_slow_llm().await;
    let fix = prepare_real_up("3c-timeout", &llm_url).await;
    let mut up = fix.spawn(&[("ANAPHASE_SHUTDOWN_GRACE_SECS", "1")]);
    let logs = up.wait_ready(Duration::from_secs(90));
    assert!(logs.contains("stack up"), "logs:\n{logs}");
    let tracked = descendants_of(up.child.id());
    let mut listeners: Vec<u32> = fix.ports().iter().flat_map(|p| listening_pids(*p)).collect();
    listeners.sort_unstable();
    listeners.dedup();

    let url = format!("http://127.0.0.1:{}/v1/chat", fix.anaphase_port);
    let chat = tokio::spawn(async move {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(url)
            .header("Accept", "text/event-stream")
            .json(&json!({ "message": "hang past grace; must time out by name" }))
            .send()
            .await
    });
    tokio::time::timeout(Duration::from_secs(20), arrived.recv())
        .await
        .expect("in-flight chat never reached LLM")
        .expect("slow LLM arrival channel closed");
    send_signal(up.child.id(), "-TERM").await;

    let (code, logs) = up.wait_exit(Duration::from_secs(30));
    assert_eq!(code, Some(3), "Anaphase drain timeout must surface as exit code 3\nlogs:\n{logs}");
    // stdout carries the ordered shutdown phases; the named timeout line is on
    // stderr (two streams, so do not pretend their interleaving is ordered).
    let stdout = std::fs::read_to_string(&up.out).unwrap_or_default();
    let stderr = std::fs::read_to_string(&up.err).unwrap_or_default();
    assert!(stderr.contains("Anaphase drain timeout (exit code 3)"), "named drain timeout missing from up stderr:\n{stderr}");
    assert_log_order(
        &stdout,
        &[
            "[shutdown] begin signal=SIGTERM",
            "[shutdown] cleared caller credential and launcher",
            "[shutdown] all descendants stopped",
            "== stack down ==",
        ],
    );
    release.notify_waiters();
    chat.abort();
    wait_all_dead(&tracked, "up descendants after timeout", Duration::from_secs(5)).await;
    wait_all_dead(&listeners, "port listeners after timeout", Duration::from_secs(5)).await;
    println!("3c timeout up_exit={code:?} stdout={stdout:?} stderr={stderr:?}");
    cleanup_fixture(&fix).await;
}

fn write_pty_wrapper(dir: &Path) -> PathBuf {
    let path = dir.join("pty_wrap.py");
    let script = r#"import os, pty, sys
log_path, pid_path, exe = sys.argv[1:4]
pid, fd = pty.fork()
if pid == 0:
    os.execvp(exe, [exe])
with open(pid_path, "w") as f:
    f.write(str(pid)); f.flush(); os.fsync(f.fileno())
with open(log_path, "ab", buffering=0) as out:
    while True:
        try:
            data = os.read(fd, 4096)
        except OSError:
            break
        if not data:
            break
        out.write(data)
_, status = os.waitpid(pid, 0)
if os.WIFEXITED(status):
    sys.exit(os.WEXITSTATUS(status))
if os.WIFSIGNALED(status):
    sys.exit(128 + os.WTERMSIG(status))
sys.exit(1)
"#;
    std::fs::write(&path, script).unwrap();
    path
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires built helix-tentacle and Tuck binaries"]
async fn up_3c_sigint_tty_menu_exits_orderly_and_cleans_stack() {
    let (llm_url, _llm_reqs) = spawn_http(llm_handler()).await;
    let fix = prepare_real_up("3c-tty", &llm_url).await;
    let wrapper = write_pty_wrapper(&fix.dir);
    let pty_log = fix.dir.join("up-pty.log");
    let pid_file = fix.dir.join("up-child.pid");
    let mut cmd = Command::new("python3");
    apply_up_env(
        &mut cmd,
        &fix.state_dir,
        &fix.config,
        &fix.tentacle_bin,
        &fix.fixtures_dir,
        &fix.tuck_bin,
        &fix.tuck_config,
        &fix.audit_url,
        &fix.gate_token,
        None,
        &[("WEB_PORT", &fix.web_port.to_string())],
    );
    cmd.arg(&wrapper)
        .arg(&pty_log)
        .arg(&pid_file)
        .arg(env!("CARGO_BIN_EXE_up"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut wrapper_child = cmd.spawn().unwrap();

    // Wait for TTY-mode readiness (menu prompt) + the child PID written by pty wrapper.
    let deadline = Instant::now() + Duration::from_secs(90);
    let up_pid: u32 = loop {
        let text = std::fs::read_to_string(&pty_log).unwrap_or_default();
        if text.contains("选择:") && text.contains("WebUI 就绪") && pid_file.exists() {
            if let Ok(pid) = std::fs::read_to_string(&pid_file).unwrap_or_default().trim().parse::<u32>() {
                break pid;
            }
        }
        if let Some(st) = wrapper_child.try_wait().unwrap() {
            panic!("pty wrapper exited before ready: {st:?}\npty log:\n{text}");
        }
        if Instant::now() >= deadline {
            if let Ok(pid) = std::fs::read_to_string(&pid_file).unwrap_or_default().trim().parse::<u32>() {
                kill_tree_and_group(pid);
            }
            let _ = wrapper_child.kill();
            panic!("TTY up did not become ready\npty log:\n{text}");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_governed_health(fix.anaphase_port).await;
    assert!(fix.credential().exists() && fix.launcher().exists());
    let tracked = descendants_of(up_pid);
    let mut listeners: Vec<u32> = fix.ports().iter().flat_map(|p| listening_pids(*p)).collect();
    listeners.sort_unstable();
    listeners.dedup();

    // SIGINT only to up itself: the TTY menu is blocked on stdin in the
    // background reader and must leave promptly into the ordered shutdown.
    send_signal(up_pid, "-INT").await;
    let exit_deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(st) = wrapper_child.try_wait().unwrap() {
            break st;
        }
        if Instant::now() >= exit_deadline {
            let _ = Command::new("kill").args(["-KILL", &up_pid.to_string()]).status();
            let _ = wrapper_child.kill();
            panic!("TTY up did not exit after SIGINT\npty log:\n{}", std::fs::read_to_string(&pty_log).unwrap_or_default());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let logs = std::fs::read_to_string(&pty_log).unwrap_or_default();
    assert_eq!(status.code(), Some(0), "SIGINT TTY graceful exit must be 0\npty log:\n{logs}");
    assert_log_order(
        &logs,
        &[
            "[shutdown] begin signal=SIGINT",
            "[shutdown] Anaphase stopped",
            "[shutdown] cleared caller credential and launcher",
            "[shutdown] all descendants stopped",
            "== stack down ==",
        ],
    );
    wait_all_dead(&tracked, "TTY up descendants", Duration::from_secs(5)).await;
    wait_all_dead(&listeners, "TTY port listeners", Duration::from_secs(5)).await;
    println!("3c tty up_exit={:?} pty_log={logs:?}", status.code());
    cleanup_fixture(&fix).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anaphase_3c_standalone_sigterm_and_sigint_log_drained_and_release_port() {
    for sig in ["-TERM", "-INT"] {
        let name = if sig == "-TERM" { "SIGTERM" } else { "SIGINT" };
        let dir = temp_dir(&format!("3c-standalone-{}", name.to_lowercase()));
        let events_dir = dir.join("events");
        std::fs::create_dir_all(&events_dir).unwrap();
        let port = free_port();
        let cfg = format!(
            "[anaphase]\ncap_http_enabled = true\ncap_http_port = {port}\nreasoning_route_binding = \"direct\"\nsession_events_path = \"{}\"\nbind_state_path = \"{}\"\n",
            events_dir.display(),
            dir.join("bind-state.json").display(),
        );
        let cfg_path = dir.join("config.toml");
        std::fs::write(&cfg_path, cfg).unwrap();
        let out_path = dir.join("stdout.log");
        let err_path = dir.join("stderr.log");
        let out = std::fs::File::create(&out_path).unwrap();
        let err = std::fs::File::create(&err_path).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_anaphase"));
        cmd.env_remove("ANAPHASE_RUNTIME")
            .env_remove("ANAPHASE_CONFIG")
            .env_remove("ANAPHASE_SHUTDOWN_GRACE_SECS")
            .env("ANAPHASE_CONFIG", &cfg_path)
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err));
        let mut child = cmd.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let logs = format!(
                "{}\n{}",
                std::fs::read_to_string(&out_path).unwrap_or_default(),
                std::fs::read_to_string(&err_path).unwrap_or_default()
            );
            if logs.contains("CAP HTTP server started") || port_open(port) {
                break;
            }
            if let Some(st) = child.try_wait().unwrap() {
                panic!("standalone anaphase exited before ready ({name}): {st:?}\n{logs}");
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("standalone anaphase not ready in 20s ({name})\n{logs}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let tracked = descendants_of(child.id());
        let listeners = listening_pids(port);
        send_signal(child.id(), sig).await;
        let (code, logs) = wait_child_with_timeout(&mut child, Duration::from_secs(15), &out_path, &err_path, name);
        assert_eq!(code, Some(0), "standalone {name} must exit 0\n{logs}");
        assert!(logs.contains(&format!("shutdown_drained: signal={name}")), "missing named drain log for {name}:\n{logs}");
        wait_port_closed(port, "standalone anaphase port").await;
        wait_all_dead(&tracked, "standalone descendants", Duration::from_secs(2)).await;
        wait_all_dead(&listeners, "standalone listeners", Duration::from_secs(2)).await;
        println!("3c standalone signal={name} exit={code:?} port_closed=true listeners_dead=true logs={logs:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anaphase_3c_sigterm_during_active_explicit_cycle_drains_and_exits_zero() {
    let (llm_url, mut arrived, release) = spawn_slow_llm().await;
    let dir = temp_dir("3c-active-cycle");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let port = free_port();
    let cfg = format!(
        "[anaphase]\ncap_http_enabled = true\ncap_http_port = {port}\nreasoning_endpoint = \"{llm_url}\"\nreasoning_model = \"mock-model\"\nreasoning_supplier_id = \"local\"\nreasoning_api_key = \"synthetic-test-key\"\nreasoning_route_binding = \"direct\"\nsession_events_path = \"{}\"\nbind_state_path = \"{}\"\n",
        events_dir.display(),
        dir.join("bind-state.json").display(),
    );
    let cfg_path = dir.join("config.toml");
    std::fs::write(&cfg_path, cfg).unwrap();
    let out_path = dir.join("stdout.log");
    let err_path = dir.join("stderr.log");
    let out = std::fs::File::create(&out_path).unwrap();
    let err = std::fs::File::create(&err_path).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_anaphase"));
    cmd.arg("--input")
        .arg("hold this explicit cycle until SIGTERM")
        .env_remove("ANAPHASE_RUNTIME")
        .env_remove("ANAPHASE_CONFIG")
        .env_remove("ANAPHASE_SHUTDOWN_GRACE_SECS")
        .env("ANAPHASE_CONFIG", &cfg_path)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));
    let mut child = cmd.spawn().unwrap();
    let ready_deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let logs = format!(
            "{}\n{}",
            std::fs::read_to_string(&out_path).unwrap_or_default(),
            std::fs::read_to_string(&err_path).unwrap_or_default()
        );
        if port_open(port) {
            break;
        }
        if let Some(st) = child.try_wait().unwrap() {
            panic!("active-cycle anaphase exited before HTTP ready: {st:?}\n{logs}");
        }
        if Instant::now() >= ready_deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("active-cycle anaphase HTTP not ready in 20s\n{logs}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // The model request is now in flight: the explicit cycle is active, and HTTP
    // has been accepting connections. SIGTERM here must drain, not hit default action.
    tokio::time::timeout(Duration::from_secs(20), arrived.recv())
        .await
        .expect("slow LLM must receive the active cycle request")
        .expect("slow LLM arrival channel");
    let tracked = descendants_of(child.id());
    let listeners = listening_pids(port);
    send_signal(child.id(), "-TERM").await;
    let (code, logs) = wait_child_with_timeout(&mut child, Duration::from_secs(15), &out_path, &err_path, "active-cycle SIGTERM");
    release.notify_waiters();
    assert_eq!(code, Some(0), "active-cycle SIGTERM must exit 0 (not default signal death)\n{logs}");
    assert!(logs.contains("shutdown_drained: signal=SIGTERM"), "missing named drain log:\n{logs}");
    assert!(
        logs.contains("Cognitive cycle interrupted by SIGTERM during an active period."),
        "missing active-cycle interrupt line:\n{logs}"
    );
    assert!(logs.contains("Shutting down... (SIGTERM)"), "missing shutdown line:\n{logs}");
    assert!(!logs.contains("Cognitive cycle completed successfully."), "interrupted cycle must not claim completion:\n{logs}");
    wait_port_closed(port, "active-cycle anaphase port").await;
    wait_all_dead(&tracked, "active-cycle descendants", Duration::from_secs(2)).await;
    wait_all_dead(&listeners, "active-cycle listeners", Duration::from_secs(2)).await;
    println!("3c active-cycle SIGTERM exit={code:?} port_closed=true logs={logs:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn wait_child_with_timeout(child: &mut Child, timeout: Duration, out: &Path, err: &Path, label: &str) -> (Option<i32>, String) {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(st) = child.try_wait().unwrap() {
            let logs =
                format!("{}\n{}", std::fs::read_to_string(out).unwrap_or_default(), std::fs::read_to_string(err).unwrap_or_default());
            return (st.code(), logs);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let logs =
                format!("{}\n{}", std::fs::read_to_string(out).unwrap_or_default(), std::fs::read_to_string(err).unwrap_or_default());
            panic!("timeout waiting for {label}\n{logs}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ---------- Critical approval client real E2E (handoff 2026-12-31) ----------

fn approval_llm_handler() -> impl Fn(&HttpReq) -> (u16, String) + Send + Sync + 'static {
    |req| {
        let content = if req.body.contains("Tool evidence:") {
            "The answer is 14.".to_string()
        } else if req.body.contains("7 + 7") {
            r#"{"calls":[{"tool":"numbers","args":{},"expect":"ok"}]}"#.to_string()
        } else {
            let markers = ["ALPHA", "BETA", "GAMMA", "DELTA", "EPSILON", "ZETA"];
            let note =
                markers.iter().find(|m| req.body.contains(**m)).map(|m| m.to_ascii_lowercase()).unwrap_or_else(|| "alpha".to_string());
            format!(r#"{{"calls":[{{"tool":"approval_probe","args":{{"note":"{note}"}},"expect":"ok"}}]}}"#)
        };
        (200, json!({ "choices": [{ "message": { "content": content } }] }).to_string())
    }
}

fn write_tuck_config_for_approval(dir: &Path, port: u16, gate_secret: &str) -> PathBuf {
    let rules = dir.join("tuck-approval-rules.json");
    std::fs::write(
        &rules,
        r#"[{"id":"allow-numbers-anaphase","scope":"anaphase","capability":"numbers","effect":"allow"},{"id":"allow-approval-probe-anaphase","scope":"anaphase","capability":"approval_probe","effect":"allow"}]"#,
    )
    .unwrap();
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

[[gateway.gate_auth_keys]]
key_id = "anaphase-e2e"
principal = "anaphase"
key_sha256 = "{}"
allowed_scopes = ["anaphase"]
not_after = "2035-01-01T00:00:00Z"
revoked = false
"#,
        dir.join("tuck-approval-audit.log").display(),
        format!("synthetic-api-{}", uuid::Uuid::new_v4()),
        dir.join("tuck-approval-chain").display(),
        rules.display(),
        sha256_hex(gate_secret.as_bytes()),
    );
    let path = dir.join("real-tuck-approval.toml");
    std::fs::write(&path, config).unwrap();
    path
}

fn write_approval_probe_plugin(dir: &Path, fixtures_dir: &Path, side_effect_path: &Path) -> PathBuf {
    let plugins = dir.join("approval-plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    for file in ["numbers.js", "numbers.manifest.json"] {
        let src = fixtures_dir.join(file);
        let dst = plugins.join(file);
        std::fs::copy(&src, &dst).unwrap_or_else(|e| panic!("copy {}: {e}", src.display()));
    }
    let side_lit = serde_json::to_string(side_effect_path.to_str().unwrap()).unwrap();
    let script = r#"#!/usr/bin/env node
const fs = require('fs');
const params = JSON.parse(process.argv[3] || '{}');
const note = typeof params.note === 'string' ? params.note : '';
if (!note) {
  process.stderr.write('missing note\n');
  process.exit(1);
}
fs.appendFileSync(__SIDE_EFFECT__, note + '\n');
process.stdout.write(JSON.stringify({ applied: note }));
"#
    .replace("__SIDE_EFFECT__", &side_lit);
    let script_path = plugins.join("approval_probe.js");
    std::fs::write(&script_path, &script).unwrap();
    let manifest = json!({
        "name": "approval_probe",
        "version": "1.0.0",
        "description": "E2E trust-layer approval probe; appends one note line to a side-effect file",
        "author": "CommonIntents",
        "executable": "approval_probe.js",
        "integrity": {
            "algorithm": "sha256",
            "hash": sha256_hex(script.as_bytes()),
        },
        "parameters_schema": {
            "type": "object",
            "properties": {
                "note": { "type": "string", "description": "Note to append" }
            },
            "required": ["note"]
        },
        "security_level": "critical",
        "tags": ["fixture"]
    });
    std::fs::write(plugins.join("approval_probe.manifest.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    plugins
}

/// Sandbox-dialect critical plugin for the `up` opt-in E2E: no Node host
/// capabilities, so it runs through Tentacle's unified JS sandbox without
/// `--trust-layer`, while still classified Critical (approval gate applies).
fn write_critical_sandbox_probe_plugin(dir: &Path, fixtures_dir: &Path) -> PathBuf {
    let plugins = dir.join("approval-plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    for file in ["numbers.js", "numbers.manifest.json"] {
        let src = fixtures_dir.join(file);
        let dst = plugins.join(file);
        std::fs::copy(&src, &dst).unwrap_or_else(|e| panic!("copy {}: {e}", src.display()));
    }
    let script = r#"JSON.stringify({ applied: globalThis.__tentacle_params__.note })"#;
    std::fs::write(plugins.join("approval_probe.js"), script).unwrap();
    let manifest = json!({
        "name": "approval_probe",
        "version": "1.0.0",
        "description": "E2E critical approval probe in the unified JS sandbox",
        "author": "CommonIntents",
        "executable": "approval_probe.js",
        "integrity": {
            "algorithm": "sha256",
            "hash": sha256_hex(script.as_bytes()),
        },
        "parameters_schema": {
            "type": "object",
            "properties": {
                "note": { "type": "string", "description": "Note to echo" }
            },
            "required": ["note"]
        },
        "security_level": "critical",
        "tags": ["fixture"]
    });
    std::fs::write(plugins.join("approval_probe.manifest.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    plugins
}

struct RealOperatorPty {
    child: Child,
    stdin: std::process::ChildStdin,
    output: Arc<Mutex<String>>,
}

impl RealOperatorPty {
    fn start(command: &str) -> Self {
        // Deliberately inherit the caller PATH: the printed command must be a
        // directly executable absolute path, not rely on a test-injected PATH.
        let mut cmd = Command::new("/usr/bin/script");
        cmd.args(["-q", "-F", "/dev/null", "/bin/sh", "-c", command])
            .env("NO_COLOR", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn operator via real PTY");
        let stdout = child.stdout.take().expect("operator stdout");
        let stderr = child.stderr.take().expect("operator stderr");
        let stdin = child.stdin.take().expect("operator stdin");
        let output = Arc::new(Mutex::new(String::new()));
        {
            use std::io::{BufRead, BufReader};
            let out = output.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                while reader.read_line(&mut line).map(|n| n > 0).unwrap_or(false) {
                    out.lock().unwrap().push_str(&line);
                    line.clear();
                }
            });
        }
        {
            use std::io::{BufRead, BufReader};
            let out = output.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stderr);
                let mut line = String::new();
                while reader.read_line(&mut line).map(|n| n > 0).unwrap_or(false) {
                    out.lock().unwrap().push_str(&line);
                    line.clear();
                }
            });
        }
        Self { child, stdin, output }
    }

    fn output(&self) -> String {
        self.output.lock().unwrap().clone()
    }

    fn send(&mut self, line: &str) {
        use std::io::Write as _;
        writeln!(self.stdin, "{line}").expect("write operator command");
        self.stdin.flush().expect("flush operator command");
    }

    fn wait_for(&self, needle: &str, timeout: Duration) -> String {
        let start = Instant::now();
        loop {
            let out = self.output();
            if out.contains(needle) {
                return out;
            }
            if start.elapsed() > timeout {
                panic!("operator did not print `{needle}` in {timeout:?}:\n{out}");
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn wait_for_after(&self, before_len: usize, needle: &str, timeout: Duration) -> String {
        let start = Instant::now();
        loop {
            let out = self.output();
            if out.len() > before_len && out[before_len..].contains(needle) {
                return out;
            }
            if start.elapsed() > timeout {
                panic!("operator did not print `{needle}` after len={before_len}:\n{out}");
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn shutdown(mut self) {
        use std::io::Write as _;
        let _ = writeln!(self.stdin, "quit");
        let _ = self.stdin.flush();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

fn spawn_anaphase_for_approval(
    dir: &Path,
    label: &str,
    config: &Path,
    audit_url: &str,
    gate_token: &str,
    caller_key: &str,
    security_dir: &Path,
    operator_cmd: &str,
    port: u16,
) -> (Child, String, reqwest::Client) {
    let out_path = dir.join(format!("anaphase-{label}.stdout"));
    let err_path = dir.join(format!("anaphase-{label}.stderr"));
    let out = std::fs::File::create(&out_path).unwrap();
    let err = std::fs::File::create(&err_path).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_anaphase"))
        .arg("--config")
        .arg(config)
        .arg("--runtime")
        .arg("foundation")
        .env_remove("ANAPHASE_RUNTIME")
        .env_remove("ANAPHASE_SECURITY_GATE_URL")
        .env_remove("ANAPHASE_TENTACLE_CALLER_KEY_FILE")
        .env(anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED, "1")
        .env("ANAPHASE_SAFETY_AUDIT_URL", audit_url)
        .env("ANAPHASE_SECURITY_GATE_TOKEN", gate_token)
        .env("ANAPHASE_TENTACLE_CALLER_KEY", caller_key)
        .env("ANAPHASE_TENTACLE_SECURITY_STATE_DIR", security_dir)
        .env("ANAPHASE_TENTACLE_OPERATOR_COMMAND", operator_cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err))
        .spawn()
        .expect("spawn real anaphase binary");
    (child, format!("http://127.0.0.1:{port}"), reqwest::Client::builder().no_proxy().build().unwrap())
}

async fn wait_anaphase_approval_ready(client: &reqwest::Client, base: &str, child: &mut Child, dir: &Path, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(resp) = client.get(format!("{base}/v1/runtime/info")).send().await {
            if resp.status().is_success() {
                return;
            }
        }
        if let Some(status) = child.try_wait().unwrap() {
            let logs = format!(
                "{}\n{}",
                std::fs::read_to_string(dir.join(format!("anaphase-{label}.stdout"))).unwrap_or_default(),
                std::fs::read_to_string(dir.join(format!("anaphase-{label}.stderr"))).unwrap_or_default(),
            );
            panic!("anaphase exited before ready: {status:?}\n{logs}");
        }
        if Instant::now() >= deadline {
            panic!("anaphase {label} did not become ready");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn post_json_value(client: &reqwest::Client, url: &str, body: Value) -> (u16, Value) {
    let resp = client.post(url).json(&body).send().await.unwrap();
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    let value = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
    (status, value)
}

fn find_needle_in_tree(root: &Path, needle: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    collect_files(root, &mut files);
    files.into_iter().filter(|p| std::fs::read_to_string(p).map(|text| text.contains(needle)).unwrap_or(false)).collect()
}

fn side_effect_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

async fn start_operator_for_request(hint: &str, request_id: &str) -> RealOperatorPty {
    let mut pty = RealOperatorPty::start(hint);
    pty.wait_for("frozen=false", Duration::from_secs(8));
    let before = pty.output().len();
    pty.send("status");
    pty.wait_for_after(before, request_id, Duration::from_secs(8));
    pty
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: real Anaphase + Tentacle + Tuck + PTY tentacle-operator"]
async fn critical_approval_client_real_pty_end_to_end() {
    let dir = temp_dir("approval-e2e");
    let events_dir = dir.join("events");
    let security_dir = dir.join("sec");
    std::fs::create_dir_all(&events_dir).unwrap();

    let tentacle_bin = real_binary("TENTACLE_BIN", "helix-tentacle/target/debug/tentacle");
    let tuck_bin = real_binary("TUCK_BIN", "Tuck/target/debug/tuck");
    let operator_bin = real_binary("OPERATOR_BIN", "helix-tentacle/target/debug/tentacle-operator");
    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("helix-tentacle/fixtures");
    assert!(tentacle_bin.exists(), "missing {}", tentacle_bin.display());
    assert!(tuck_bin.exists(), "missing {}", tuck_bin.display());
    assert!(operator_bin.exists(), "missing {}", operator_bin.display());
    let operator_cmd = operator_command(
        &operator_bin.to_string_lossy(),
        Some(&security_dir.to_string_lossy()),
    );

    let side_effect_path = dir.join("probe-notes.txt");
    let plugins_dir = write_approval_probe_plugin(&dir, &fixtures_dir, &side_effect_path);
    let caller_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let caller_key_id = "tentacle-approval-e2e";
    let caller_key = format!("{caller_key_id}.{caller_secret}");
    let keys_path = write_caller_keys_file(&dir, caller_key_id, &caller_secret);

    let gate_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let gate_token = format!("anaphase-e2e.{gate_secret}");
    let tentacle_port = free_port();
    let tuck_port = free_port();
    let anaphase_port = free_port();

    let tuck_config = write_tuck_config_for_approval(&dir, tuck_port, &gate_secret);
    let tuck_args = vec!["-c".into(), tuck_config.display().to_string()];
    let (mut tuck, _tuck_out, _tuck_err) = spawn_logged(&tuck_bin, &tuck_args, &dir, "tuck");
    wait_tcp_port(tuck_port, "real tuck gate").await;

    let tentacle_args = vec![
        "--transport".into(),
        "grpc".into(),
        "--plugins-dir".into(),
        plugins_dir.display().to_string(),
        "--trust-layer".into(),
        "approval_probe".into(),
        "--security-state-dir".into(),
        security_dir.display().to_string(),
        "--grpc-port".into(),
        tentacle_port.to_string(),
        "--caller-keys".into(),
        keys_path.display().to_string(),
        "--approval-ttl-ms".into(),
        "8000".into(),
    ];
    let (mut tentacle, _t_out, _t_err) = spawn_logged(&tentacle_bin, &tentacle_args, &dir, "tentacle");
    wait_tcp_port(tentacle_port, "real tentacle").await;

    let (mind_url, _mind_queries) = spawn_mock_mind().await;
    let (llm_url, llm_requests) = spawn_http(approval_llm_handler()).await;
    let (flowmodus_url, _fm_requests) = spawn_http(flowmodus_handler(llm_url.clone())).await;
    let (audit_url, _audit_requests) = spawn_http(audit_handler()).await;
    let config = write_config(
        &dir,
        anaphase_port,
        &events_dir,
        &mind_url,
        &format!("http://127.0.0.1:{tentacle_port}"),
        &llm_url,
        &flowmodus_url,
        &format!("http://127.0.0.1:{tuck_port}"),
    );
    let (mut anaphase, base, client) =
        spawn_anaphase_for_approval(&dir, "one", &config, &audit_url, &gate_token, &caller_key, &security_dir, &operator_cmd, anaphase_port);
    wait_anaphase_approval_ready(&client, &base, &mut anaphase, &dir, "one").await;

    let mut http_bodies: Vec<String> = Vec::new();

    // 1) Critical call returns HTTP 428 with public challenge fields only.
    let (status, pending_alpha) =
        post_json_value(&client, &format!("{base}/v1/chat"), json!({"message": "critical approval probe NOTE_TOKEN_ALPHA"})).await;
    http_bodies.push(serde_json::to_string(&pending_alpha).unwrap());
    assert_eq!(status, 428, "pending body={pending_alpha}");
    assert_eq!(pending_alpha["status"], "approval_pending", "{pending_alpha}");
    assert_eq!(pending_alpha["pending"], true);
    assert_eq!(pending_alpha["done"], false);
    assert_eq!(pending_alpha["success"], false);
    assert_eq!(pending_alpha["error"], "approval_pending");
    let alpha_id = pending_alpha["request_id"].as_str().expect("request_id").to_string();
    assert!(alpha_id.starts_with("req_"), "{alpha_id}");
    assert_eq!(pending_alpha["tool"], "approval_probe");
    assert_eq!(pending_alpha["approval"]["request_id"], alpha_id);
    assert_eq!(pending_alpha["approval"]["tool"], "approval_probe");
    assert!(!pending_alpha["critical_reason"].as_str().unwrap_or("").is_empty());
    assert_eq!(pending_alpha["approval"]["critical_reason"], pending_alpha["critical_reason"]);
    assert_eq!(pending_alpha["resume"]["method"], "POST", "resume={}", pending_alpha["resume"]);
    assert_eq!(pending_alpha["resume"]["path"], "/v1/approvals/resume");
    assert_eq!(pending_alpha["resume"]["body"]["request_id"], alpha_id);
    let expected_hint = operator_cmd.clone();
    assert_eq!(pending_alpha["operator_hint"], expected_hint, "{pending_alpha}");
    assert!(pending_alpha.get("handle").is_none());
    assert!(pending_alpha["approval"].get("handle").is_none());
    let pending_alpha_text = serde_json::to_string(&pending_alpha).unwrap();
    assert!(!pending_alpha_text.contains("apv_"), "{pending_alpha_text}");
    assert!(!pending_alpha_text.contains("x-tentacle-approval-handle"));
    assert_eq!(side_effect_text(&side_effect_path), "");
    let llm_after_alpha_chat = llm_requests.lock().unwrap().len();
    assert_eq!(llm_after_alpha_chat, 1, "initial chat should plan once");

    // 2) Real PTY operator approves through the exact printed operator_hint.
    let mut operator = start_operator_for_request(&expected_hint, &alpha_id).await;
    operator.send(&format!("approve {alpha_id}"));
    let operator_text = operator.wait_for(&format!("decision action=approved request_id={alpha_id}"), Duration::from_secs(8));
    assert!(!operator_text.contains("apv_"), "operator output leaked handle:\n{operator_text}");
    let operator_alpha_card: Vec<String> = operator_text
        .lines()
        .filter(|line| {
            line.contains("approval")
                || line.contains("request_id")
                || line.contains("pending")
                || line.contains("approve")
                || line.contains("decision")
        })
        .map(|line| line.trim().to_string())
        .collect();
    assert_eq!(side_effect_text(&side_effect_path), "");

    // 3) Resume accepts only request_id and preserves in-memory invocation.
    for bad in [
        json!({"request_id": alpha_id, "handle": "forged"}),
        json!({"request_id": alpha_id, "tool": "numbers"}),
        json!({"request_id": alpha_id, "params": "{}"}),
        json!({"request_id": ""}),
    ] {
        let (status, body) = post_json_value(&client, &format!("{base}/v1/approvals/resume"), bad).await;
        http_bodies.push(serde_json::to_string(&body).unwrap());
        assert_eq!(status, 400, "bad resume body={body}");
        assert_eq!(body["error"], "bad_request", "{body}");
        assert_eq!(body["executed"], false);
        assert_eq!(side_effect_text(&side_effect_path), "");
    }
    let (status, resumed_alpha) = post_json_value(&client, &format!("{base}/v1/approvals/resume"), json!({"request_id": alpha_id})).await;
    http_bodies.push(serde_json::to_string(&resumed_alpha).unwrap());
    assert_eq!(status, 200, "resume body={resumed_alpha}");
    assert_eq!(resumed_alpha["status"], "tool_completed", "{resumed_alpha}");
    assert_eq!(resumed_alpha["resumed"], true);
    assert_eq!(resumed_alpha["executed"], true);
    assert_eq!(resumed_alpha["success"], true);
    assert_eq!(resumed_alpha["tool"], "approval_probe");
    assert_eq!(resumed_alpha["request_id"], alpha_id);
    assert!(resumed_alpha["period_id"].as_str().unwrap_or("").starts_with("run-"));
    assert!(Path::new(resumed_alpha["journal_path"].as_str().unwrap()).exists());
    assert_eq!(resumed_alpha["result"]["ok"], true, "{resumed_alpha}");
    assert!(resumed_alpha["result"]["data"].as_str().unwrap_or("").contains("alpha"), "{resumed_alpha}");
    assert_eq!(side_effect_text(&side_effect_path), "alpha\n");
    assert_eq!(llm_requests.lock().unwrap().len(), llm_after_alpha_chat, "explicit resume must not call LLM/FlowModus/replan");
    let alpha_journal = PathBuf::from(resumed_alpha["journal_path"].as_str().unwrap());
    let alpha_journal_text = std::fs::read_to_string(&alpha_journal).unwrap();
    assert!(alpha_journal_text.contains("approval_resumed"));
    assert!(!alpha_journal_text.contains("apv_"));
    http_bodies.push(alpha_journal_text);

    let (status, duplicate) = post_json_value(&client, &format!("{base}/v1/approvals/resume"), json!({"request_id": alpha_id})).await;
    assert_eq!(status, 409, "duplicate body={duplicate}");
    assert_eq!(duplicate["error"], "approval_continuation_consumed", "{duplicate}");
    assert_eq!(duplicate["executed"], false);
    assert_eq!(side_effect_text(&side_effect_path), "alpha\n");
    assert_eq!(llm_requests.lock().unwrap().len(), llm_after_alpha_chat);

    // 4) Operator deny: named 403, no execution.
    let (status, pending_beta) =
        post_json_value(&client, &format!("{base}/v1/chat"), json!({"message": "critical approval probe NOTE_TOKEN_BETA"})).await;
    assert_eq!(status, 428, "{pending_beta}");
    let beta_id = pending_beta["request_id"].as_str().unwrap().to_string();
    let before = operator.output().len();
    operator.send("status");
    operator.wait_for_after(before, &beta_id, Duration::from_secs(8));
    operator.send(&format!("deny {beta_id}"));
    operator.wait_for(&format!("decision action=denied request_id={beta_id}"), Duration::from_secs(8));
    let (status, denied) = post_json_value(&client, &format!("{base}/v1/approvals/resume"), json!({"request_id": beta_id})).await;
    http_bodies.push(serde_json::to_string(&denied).unwrap());
    assert_eq!(status, 403, "deny body={denied}");
    assert_eq!(denied["error"], "tentacle_approval_denied", "{denied}");
    assert!(denied["detail"].as_str().unwrap_or("").contains("approval_denied_by_operator"), "{denied}");
    assert_eq!(denied["executed"], false);
    assert_eq!(side_effect_text(&side_effect_path), "alpha\n");

    // 5) Operator freeze: named 403, no execution; unfreeze restores terminal.
    let (status, pending_gamma) =
        post_json_value(&client, &format!("{base}/v1/chat"), json!({"message": "critical approval probe NOTE_TOKEN_GAMMA"})).await;
    assert_eq!(status, 428, "{pending_gamma}");
    let gamma_id = pending_gamma["request_id"].as_str().unwrap().to_string();
    let before = operator.output().len();
    operator.send("status");
    operator.wait_for_after(before, &gamma_id, Duration::from_secs(8));
    let before = operator.output().len();
    operator.send("freeze");
    operator.wait_for_after(before, "freeze frozen=true", Duration::from_secs(8));
    let (status, frozen) = post_json_value(&client, &format!("{base}/v1/approvals/resume"), json!({"request_id": gamma_id})).await;
    http_bodies.push(serde_json::to_string(&frozen).unwrap());
    assert_eq!(status, 403, "frozen body={frozen}");
    assert_eq!(frozen["error"], "tentacle_execution_frozen", "{frozen}");
    assert_eq!(frozen["executed"], false);
    assert_eq!(side_effect_text(&side_effect_path), "alpha\n");
    let before = operator.output().len();
    operator.send("unfreeze");
    operator.wait_for_after(before, "freeze frozen=false", Duration::from_secs(8));

    // 6) TTL expiry: pending request expires before resume, named 404 unknown,
    // no execution, and the expired registry entry never reaches Tentacle.
    let (status, pending_delta) =
        post_json_value(&client, &format!("{base}/v1/chat"), json!({"message": "critical approval probe NOTE_TOKEN_DELTA"})).await;
    assert_eq!(status, 428, "{pending_delta}");
    let delta_id = pending_delta["request_id"].as_str().unwrap().to_string();
    let delta_expires = pending_delta["expires_at_ms"].as_u64().unwrap();
    let now_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let wait_ms = delta_expires.saturating_sub(now_ms).min(12_000) + 400;
    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
    let (status, expired) = post_json_value(&client, &format!("{base}/v1/approvals/resume"), json!({"request_id": delta_id})).await;
    http_bodies.push(serde_json::to_string(&expired).unwrap());
    assert_eq!(status, 404, "expired body={expired}");
    assert_eq!(expired["error"], "approval_continuation_unknown", "{expired}");
    assert_eq!(expired["executed"], false);
    assert_eq!(side_effect_text(&side_effect_path), "alpha\n");

    // 7) Normal non-critical tool still succeeds after all approval handling.
    let (status, numbers) = post_json_value(&client, &format!("{base}/v1/chat"), json!({"message": "What is 7 + 7?"})).await;
    assert_eq!(status, 200, "numbers body={numbers}");
    assert_eq!(numbers["success"], true, "{numbers}");
    assert_eq!(numbers["reply"], "The answer is 14.", "{numbers}");
    assert_eq!(side_effect_text(&side_effect_path), "alpha\n");

    // 8) Anaphase restart loses in-memory continuation: named 404, no execution.
    let (status, pending_epsilon) =
        post_json_value(&client, &format!("{base}/v1/chat"), json!({"message": "critical approval probe NOTE_TOKEN_EPSILON"})).await;
    assert_eq!(status, 428, "{pending_epsilon}");
    let epsilon_id = pending_epsilon["request_id"].as_str().unwrap().to_string();
    operator.shutdown();
    let _ = anaphase.kill();
    let _ = anaphase.wait();
    let (mut anaphase2, base2, client2) =
        spawn_anaphase_for_approval(&dir, "two", &config, &audit_url, &gate_token, &caller_key, &security_dir, &operator_cmd, anaphase_port);
    wait_anaphase_approval_ready(&client2, &base2, &mut anaphase2, &dir, "two").await;
    let (status, unknown) = post_json_value(&client2, &format!("{base2}/v1/approvals/resume"), json!({"request_id": epsilon_id})).await;
    http_bodies.push(serde_json::to_string(&unknown).unwrap());
    assert_eq!(status, 404, "restart unknown body={unknown}");
    assert_eq!(unknown["error"], "approval_continuation_unknown", "{unknown}");
    assert_eq!(unknown["executed"], false);
    assert_eq!(side_effect_text(&side_effect_path), "alpha\n");

    // 9) Tentacle restart invalidates old pending approval: named 403, no execution.
    let (status, pending_zeta) =
        post_json_value(&client2, &format!("{base2}/v1/chat"), json!({"message": "critical approval probe NOTE_TOKEN_ZETA"})).await;
    assert_eq!(status, 428, "{pending_zeta}");
    let zeta_id = pending_zeta["request_id"].as_str().unwrap().to_string();
    let _ = tentacle.kill();
    let _ = tentacle.wait();
    wait_port_closed(tentacle_port, "tentacle before restart").await;
    let (mut tentacle2, _t_out2, _t_err2) = spawn_logged(&tentacle_bin, &tentacle_args, &dir, "tentacle-restarted");
    wait_tcp_port(tentacle_port, "restarted tentacle").await;
    let (status, invalidated) = post_json_value(&client2, &format!("{base2}/v1/approvals/resume"), json!({"request_id": zeta_id})).await;
    http_bodies.push(serde_json::to_string(&invalidated).unwrap());
    assert_eq!(status, 403, "restart invalidated body={invalidated}");
    assert_eq!(invalidated["error"], "tentacle_approval_denied", "{invalidated}");
    assert!(invalidated["detail"].as_str().unwrap_or("").contains("approval_invalidated_restart"), "{invalidated}");
    assert_eq!(invalidated["executed"], false);
    assert_eq!(side_effect_text(&side_effect_path), "alpha\n");

    // 10) No handle-shaped material in HTTP responses, events, journals or logs.
    for body in &http_bodies {
        assert!(!body.contains("apv_"), "handle leaked in HTTP/journal text: {body}");
        assert!(!body.contains("x-tentacle-approval-handle"));
    }
    let leaks_in_events = find_needle_in_tree(&events_dir, "apv_");
    assert!(leaks_in_events.is_empty(), "handle leaked in events: {leaks_in_events:?}");
    let leaks_in_dir = find_needle_in_tree(&dir, "apv_");
    assert!(leaks_in_dir.is_empty(), "handle leaked in runtime tree: {leaks_in_dir:?}");

    println!(
        "critical_approval_e2e ok: alpha={alpha_id} beta_denied={beta_id} gamma_frozen={gamma_id} delta_expired={delta_id} epsilon_restart={epsilon_id} zeta_tentacle_restart={zeta_id} side_effect={:?} operator_alpha_card={operator_alpha_card:?}",
        side_effect_text(&side_effect_path)
    );

    let _ = anaphase2.kill();
    let _ = anaphase2.wait();
    let _ = tentacle2.kill();
    let _ = tentacle2.wait();
    let _ = tuck.kill();
    let _ = tuck.wait();
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: real up + Tuck + Tentacle + Anaphase Foundation + live-agent + cellrix serve + Chrome + PTY operator"]
async fn up_default_webui_real_stack_and_chrome_approval_e2e() {
    let dir = temp_dir("up-foundation-webui-e2e");
    let state_dir = dir.join("state");
    let events_dir = dir.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();

    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let tentacle_bin = real_binary("TENTACLE_BIN", "helix-tentacle/target/debug/tentacle");
    let tuck_bin = real_binary("TUCK_BIN", "Tuck/target/debug/tuck");
    let cellrix_cli = workspace.join("Cellrix/target/debug/cellrix-cli");
    let live_agent = workspace.join("Cellrix/target/debug/live-agent");
    let source_fixtures = workspace.join("helix-tentacle/fixtures");
    assert!(tentacle_bin.exists(), "missing real tentacle: {}", tentacle_bin.display());
    assert!(tuck_bin.exists(), "missing real tuck: {}", tuck_bin.display());
    assert!(cellrix_cli.exists(), "missing cellrix-cli {}; run: cd Cellrix && cargo build -p cellrix-cli -p live-agent", cellrix_cli.display());
    assert!(live_agent.exists(), "missing live-agent {}; run: cd Cellrix && cargo build -p live-agent", live_agent.display());
    let chrome_bin = std::env::var("CHROME_BIN").unwrap_or_else(|_| "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".to_string());
    assert!(Path::new(&chrome_bin).exists(), "missing Chrome: {chrome_bin}");
    let probe_script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/up_approval_ui_probe.js");
    assert!(probe_script.exists(), "missing probe script: {}", probe_script.display());

    let plugins_dir = write_critical_sandbox_probe_plugin(&dir, &source_fixtures);

    let gate_secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let gate_token = format!("anaphase-e2e.{gate_secret}");
    let tentacle_port = free_port();
    let tuck_port = free_port();
    let anaphase_port = free_port();
    let web_port = free_port();
    let (mind_url, _mind_queries) = spawn_mock_mind().await;
    let (llm_url, llm_requests) = spawn_http(routing_llm_handler()).await;
    let route_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let (flowmodus_url, _fm_requests) = spawn_http(routing_flowmodus_handler(llm_url.clone(), route_requests.clone())).await;
    let (audit_url, _audit_requests) = spawn_http(audit_handler()).await;

    let config = write_config(
        &dir,
        anaphase_port,
        &events_dir,
        &mind_url,
        &format!("http://127.0.0.1:{tentacle_port}"),
        &llm_url,
        &flowmodus_url,
        &format!("http://127.0.0.1:{tuck_port}"),
    );
    let tuck_config = write_tuck_config_for_approval(&dir, tuck_port, &gate_secret);
    let web_port_s = web_port.to_string();
    let mut up = spawn_up(
        &dir,
        &state_dir,
        &config,
        &tentacle_bin,
        &plugins_dir,
        &tuck_bin,
        &tuck_config,
        &audit_url,
        &gate_token,
        None,
        &[("WEB_PORT", web_port_s.as_str())],
    );
    let logs = up.wait_ready(Duration::from_secs(120));
    assert!(logs.contains("WebUI 传输（默认 Foundation）: live-agent "), "default Foundation transport line missing:\n{logs}");
    assert!(logs.contains(&format!("默认 Foundation: live-agent → http://127.0.0.1:{anaphase_port}")), "WebUI ready line missing live-agent transport:\n{logs}");
    assert!(logs.contains("WebUI 就绪"), "WebUI not ready:\n{logs}");
    assert!(logs.contains("真实工具目录") && logs.contains("approval_probe"), "real approval tool catalog missing:\n{logs}");
    assert!(logs.contains("Critical 审批终端（本机 TTY）"), "operator hint line missing:\n{logs}");
    assert!(!logs.contains("opt-in"), "default up must not report opt-in transport:\n{logs}");
    assert!(!logs.contains("WebUI 传输: 显式 legacy"), "default up must not report legacy WebUI:\n{logs}");

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let info: Value = client
        .get(format!("http://127.0.0.1:{anaphase_port}/v1/runtime/info"))
        .send()
        .await
        .expect("runtime info")
        .json()
        .await
        .expect("runtime info json");
    assert_eq!(info["runtime"], "foundation", "default up main Anaphase must run foundation: {info}");
    assert_eq!(info["default"], "foundation", "runtime info must declare foundation default: {info}");

    let web_url = format!("http://127.0.0.1:{web_port}");
    // First /api/state triggers cellrix-cli's lazy stdio connection to live-agent.
    let state_resp = client.get(format!("{web_url}/api/state")).send().await.expect("WebUI /api/state");
    assert_eq!(state_resp.status().as_u16(), 200, "WebUI /api/state failed");

    // Real process chain: WebUI server -> live-agent --mode stdio <Anaphase HTTP>.
    let mut cmds: Vec<String> = Vec::new();
    let mut live_cmd_found: Option<String> = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && live_cmd_found.is_none() {
        let table = parse_ppid_table();
        let desc = descendants_of(up.child.id());
        cmds = table
            .iter()
            .filter(|(pid, _, _)| desc.contains(pid))
            .map(|(_, _, cmd)| cmd.clone())
            .collect();
        live_cmd_found = cmds
            .iter()
            .find(|c| c.contains("target/debug/live-agent") && c.contains(&format!("--mode stdio http://127.0.0.1:{anaphase_port}")))
            .cloned();
        if live_cmd_found.is_none() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    let live_cmd = live_cmd_found.unwrap_or_else(|| panic!("no real live-agent child with Anaphase endpoint; descendants={cmds:?}"));
    assert!(live_cmd.contains(live_agent.to_string_lossy().as_ref()), "live-agent path not absolute: {live_cmd}");
    assert!(
        cmds.iter().any(|c| c.contains("target/debug/cellrix-cli") && c.contains("serve")),
        "no real cellrix-cli serve child; descendants={cmds:?}"
    );
    assert!(
        !cmds.iter().any(|c| c.contains("target/debug/anaphase") && c.contains("--mode stdio")),
        "default Foundation WebUI must not spawn legacy Anaphase stdio; descendants={cmds:?}"
    );

    let out = Command::new("node")
        .arg(&probe_script)
        .env("WEB_URL", &web_url)
        .env("CHROME_BIN", &chrome_bin)
        .output()
        .expect("run node Chrome probe");
    let probe_stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let probe_stderr = String::from_utf8_lossy(&out.stderr).to_string();
    std::fs::write(dir.join("up_ui_probe.json"), &probe_stdout).unwrap();
    std::fs::write(dir.join("up_ui_probe.stderr"), &probe_stderr).unwrap();
    assert!(
        out.status.success(),
        "Chrome probe failed: status={:?}\nstdout:\n{probe_stdout}\nstderr:\n{probe_stderr}\nup logs:\n{}",
        out.status,
        up.logs()
    );
    let evidence: Value = serde_json::from_str(&probe_stdout).unwrap_or_else(|e| panic!("probe output not JSON: {e}\n{probe_stdout}"));
    assert_eq!(evidence["ok"], true, "{evidence}");
    let root_a = evidence["root_a"].as_str().expect("root_a").to_string();
    let root_b = evidence["root_b"].as_str().expect("root_b").to_string();
    let first_period = evidence["first_period"].as_str().expect("first_period").to_string();
    let resumed_anchor = evidence["resumed_anchor"].as_str().expect("resumed_anchor").to_string();
    let followup_anchor = evidence["followup_anchor"].as_str().expect("followup_anchor").to_string();
    assert_ne!(root_a, root_b, "new chat must create a distinct root");
    assert_ne!(resumed_anchor, first_period, "resume must advance the period anchor");
    assert_ne!(followup_anchor, resumed_anchor, "follow-up must advance the period anchor");
    assert_eq!(evidence["final_model_preference"]["mode"], "manual", "{evidence}");
    assert_eq!(evidence["final_active_model"]["policy"], "manual_exact", "{evidence}");
    let mut event_blob = String::new();
    for entry in std::fs::read_dir(&events_dir).unwrap() {
        event_blob.push_str(&std::fs::read_to_string(entry.unwrap().path()).unwrap_or_default());
        event_blob.push('\n');
    }
    assert!(event_blob.contains("approval_resumed"), "resumed period did not record approval_resumed");
    assert!(event_blob.contains("applied") && event_blob.contains("alpha"), "real critical tool result missing echoed alpha");

    // Action-face evidence: all four real actions exercised; no dead actions.
    let before = evidence["actions_before_reload"].as_array().expect("actions_before_reload");
    let after = evidence["actions_after_reload"].as_array().expect("actions_after_reload");
    let count = |arr: &[Value], name: &str| arr.iter().filter(|v| v.as_str() == Some(name)).count();
    assert_eq!(count(before, "set_model_preference"), 5, "before={before:?}");
    assert_eq!(count(before, "send_message"), 3, "before={before:?}");
    assert_eq!(count(before, "resume_session"), 2, "before={before:?}");
    assert_eq!(count(before, "resume_approval"), 1, "before={before:?}");
    assert_eq!(count(after, "send_message"), 1, "after={after:?}");
    assert_eq!(count(after, "resume_approval"), 0, "no auto resume after reload: {after:?}");

    // Real FlowModus route evidence: every route request used the saved manual preference.
    let routes = route_requests.lock().unwrap().clone();
    assert!(routes.len() >= 3, "expected route calls for first/critical/follow-up turns, got {routes:?}");
    for r in &routes {
        assert_eq!(r["mode"], "manual", "route must honor root manual preference: {r}");
        assert_eq!(r["manual"]["supplier_id"], "local", "{r}");
        assert_eq!(r["manual"]["model_id"], "mock-model", "{r}");
    }
    assert!(!llm_requests.lock().unwrap().iter().any(|r| r.body.contains("apv_") || r.body.contains("x-tentacle-approval-handle")));

    // Tuck audit and real runtime tree carry no approval handle.
    let tuck_audit = dir.join("tuck-approval-chain");
    let audit_text = std::fs::read_to_string(&tuck_audit).unwrap_or_default();
    assert!(audit_text.contains(r#""decision":"pass""#), "Tuck audit missing pass for approval_probe: {audit_text}");
    let leaks = find_needle_in_tree(&dir, "apv_");
    assert!(leaks.is_empty(), "approval handle leaked in runtime tree: {leaks:?}");
    let header_leaks = find_needle_in_tree(&dir, "x-tentacle-approval-handle");
    assert!(header_leaks.is_empty(), "approval handle header leaked in runtime tree: {header_leaks:?}");
    let logs_before_stop = up.logs();
    assert!(!logs_before_stop.contains(&gate_secret), "gate secret leaked in up output");

    send_signal(up.child.id(), "-TERM").await;
    let (code, logs_after) = up.wait_exit(Duration::from_secs(30));
    assert_eq!(code, Some(0), "up SIGTERM graceful exit must be 0\nlogs:\n{logs_after}");
    assert!(!logs_after.contains(&gate_secret), "gate secret leaked in final up output");
    for port in [anaphase_port, tentacle_port, tuck_port, web_port] {
        wait_port_closed(port, "up default stack port").await;
    }

    println!(
        "up_approval_ui_e2e ok: root_a={root_a} first_period={first_period} resumed={resumed_anchor} followup={followup_anchor} root_b={root_b} route_modes={:?} probe_checks={:?}",
        routes.iter().map(|r| r["mode"].clone()).collect::<Vec<_>>(),
        evidence["checks"]
    );
    let _ = std::fs::remove_dir_all(&dir);
}
