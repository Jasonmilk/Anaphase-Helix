//! R3 local real-process E2E: real `Tuck` (strict route-tier binding + shared
//! audit chain) in front of two local OpenAI-compatible upstream doubles, real
//! `anaphase --runtime foundation`, local FlowModus mock, mock gRPC Mind and
//! mock gRPC Tentacle. Only loopback and synthetic credentials; no external
//! network or real keys.
//!
//! Evidence is written under `$R3_EVIDENCE_DIR/<case>/` (redacted configs,
//! responses, audit chain, verify-chain output). Raw Tuck configs live in a
//! temp work dir and are deleted at the end.

mod common;
mod r3_support;

use anaphase::helix_mind_api::helix_mind_server::{HelixMind, HelixMindServer};
use anaphase::helix_mind_api::{
    AdvancedQueryRequest, CognitiveMode, ForgetRequest, ForgetResponse, HelixConsolidateRequest,
    HelixConsolidateResult, HelixCraftRequest, HelixCraftResult, HelixQueryRequest,
    HelixQueryResult, Node, QueryKeywordsRequest, QueryKeywordsResponse, QueryRequest,
    QueryResponse, RememberRequest, RememberResponse,
};
use common::{spawn_mock_tentacle, MockTentacle};
use r3_support::{free_loopback_port, temp_dir, temp_dir_guard, FlowMock, ModelSpec, RouteReply, UpstreamMock};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status};

const CALLER_KEY: &str = "synthetic-r3-e2e-tuck-caller-key";
const KEY_A: &str = "synthetic-r3-e2e-upstream-key-a";
const KEY_B: &str = "synthetic-r3-e2e-upstream-key-b";
const GATE_KEY_ID: &str = "anaphase-r3-e2e";
const GATE_SECRET: &str = "synthetic-r3-e2e-gate-secret-123456";
const REGISTRY_DIGEST: &str = "sha256:r3-e2e-registry";
const ALLOWLIST_VERSION_SRC: &str = r#"["supplier-a","supplier-b"]"#;

fn sha256_hex(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    format!("{:x}", h.finalize())
}

fn allowlist_version() -> String {
    format!("sha256:{}", sha256_hex(ALLOWLIST_VERSION_SRC))
}

fn gate_token() -> String {
    format!("{GATE_KEY_ID}.{GATE_SECRET}")
}

fn tuck_bin() -> PathBuf {
    if let Ok(p) = std::env::var("R3_TUCK_BIN") {
        return PathBuf::from(p);
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../Tuck/target/debug/tuck")
}

fn evidence_root() -> PathBuf {
    std::env::var("R3_EVIDENCE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| temp_dir("r3-e2e-evidence"))
}

fn sanitize_text(text: &str) -> String {
    text.replace(KEY_A, "<redacted-upstream-key-a>")
        .replace(KEY_B, "<redacted-upstream-key-b>")
        .replace(CALLER_KEY, "<redacted-tuck-caller-key>")
        .replace(GATE_SECRET, "<redacted-gate-secret>")
        .replace(&sha256_hex(GATE_SECRET), "<redacted-gate-key-sha256>")
        .replace(&gate_token(), "<redacted-gate-token>")
}

fn assert_no_secrets_in_dir(dir: &Path) {
    let secrets = [KEY_A, KEY_B, CALLER_KEY, GATE_SECRET, &gate_token()];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(p) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&p) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            for s in secrets {
                assert!(
                    !text.contains(s),
                    "synthetic secret leaked into evidence file {}",
                    path.display()
                );
            }
        }
    }
}

fn write_tuck_config(
    path: &Path,
    evidence_path: &Path,
    port: u16,
    audit_path: &Path,
    strict: bool,
    upstreams: &[(&str, &str, &str)],
) {
    let access_path = path.with_file_name("tuck-access-rules.json");
    std::fs::write(
        &access_path,
        r#"[{"id":"allow-numbers-anaphase","scope":"anaphase","capability":"numbers","effect":"allow"}]"#,
    )
    .unwrap();
    let mut cfg = format!(
        "[server]\nhost = \"127.0.0.1\"\nport = {port}\n\n[gateway]\nenabled = true\napi_key = \"{CALLER_KEY}\"\naudit_path = \"{}\"\nroute_tier_strict = {strict}\nupstream = \"http://127.0.0.1:9/v1\"\naccess_rules_path = \"{}\"\naccess_observe_only = false\n\n",
        audit_path.display(),
        access_path.display()
    );
    for (tier, base_url, key) in upstreams {
        cfg.push_str(&format!(
            "[[gateway.upstreams]]\ntier = \"{tier}\"\nbase_url = \"{base_url}\"\nupstream_key = \"{key}\"\n\n"
        ));
    }
    cfg.push_str(&format!(
        "[[gateway.gate_auth_keys]]\nkey_id = \"{GATE_KEY_ID}\"\nprincipal = \"anaphase\"\nkey_sha256 = \"{}\"\nallowed_scopes = [\"anaphase\"]\nnot_after = \"2030-01-01T00:00:00Z\"\n",
        sha256_hex(GATE_SECRET)
    ));
    std::fs::write(path, &cfg).unwrap();
    std::fs::write(evidence_path, sanitize_text(&cfg)).unwrap();
}

#[allow(clippy::too_many_arguments)]
fn write_anaphase_config(
    path: &Path,
    evidence_path: &Path,
    port: u16,
    work: &Path,
    mind_url: &str,
    tentacle_url: &str,
    tuck_url: &str,
    flowmodus_url: &str,
    tuck_cfg_path: &Path,
    model: &str,
    default_tier: &str,
    allowlist: &[&str],
) {
    let events_dir = work.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let allow = allowlist
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let cfg = format!(
        r#"[anaphase]
cap_http_enabled = true
cap_http_port = {port}
mind_endpoint = "{mind_url}"
tentacle_endpoint = "{tentacle_url}"
tuck_endpoint = "{tuck_url}"
reasoning_endpoint = "{tuck_url}/v1"
reasoning_model = "{model}"
reasoning_max_tokens = 64
reasoning_route_binding = "tuck"
reasoning_route_tier = "{default_tier}"
reasoning_allowed_supplier_ids = [{allow}]
flowmodus_contract_endpoint = "{flowmodus_url}"
tuck_config_path = "{}"
session_events_path = "{}"
bind_state_path = "{}"
"#,
        tuck_cfg_path.display(),
        events_dir.display(),
        work.join("bind-state.json").display(),
    );
    std::fs::write(path, &cfg).unwrap();
    std::fs::write(evidence_path, &cfg).unwrap();
}

struct Proc {
    name: String,
    child: Child,
}

impl Proc {
    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
    async fn wait_exit(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let start = std::time::Instant::now();
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) => {
                    if start.elapsed() >= timeout {
                        return None;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(e) => panic!("wait {}: {e}", self.name),
            }
        }
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_logged(
    label: &str,
    bin: &Path,
    args: &[String],
    cwd: &Path,
    log_dir: &Path,
    envs: &[(&str, &str)],
) -> Proc {
    let out = File::create(log_dir.join(format!("{label}.stdout.log"))).unwrap();
    let err = File::create(log_dir.join(format!("{label}.stderr.log"))).unwrap();
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let child = cmd
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {label} ({}): {e}", bin.display()));
    Proc {
        name: label.to_string(),
        child,
    }
}

fn read_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

async fn wait_http(
    client: &reqwest::Client,
    url: &str,
    ok: impl Fn(u16) -> bool,
    timeout: Duration,
) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if let Ok(r) = client.get(url).send().await {
            if ok(r.status().as_u16()) {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    false
}

fn rows(path: &Path) -> Vec<Value> {
    read_text(path)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("audit row JSON"))
        .collect()
}

fn write_json(path: &Path, value: &Value) {
    std::fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    let Ok(rd) = std::fs::read_dir(src) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let out = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &out);
        } else if path.is_file() {
            std::fs::copy(&path, &out).unwrap();
        }
    }
}

fn collect_model_routed_rows(dir: &Path) -> Vec<Value> {
    let mut stack = vec![dir.to_path_buf()];
    let mut rows = Vec::new();
    while let Some(p) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&p) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if !path.is_file() {
                continue;
            }
            for line in read_text(&path).lines() {
                if line.trim().is_empty() {
                    continue;
                }
                if let Ok(v) = serde_json::from_str::<Value>(line) {
                    if v.pointer("/data/kernel/event/kind") == Some(&json!("model_routed")) {
                        rows.push(v["data"]["kernel"]["event"]["observation"].clone());
                    }
                }
            }
        }
    }
    rows
}

// ---------- Mock Mind (gRPC) ----------

fn node() -> Node {
    Node {
        id: "n1".into(),
        node_type: "L3".into(),
        content_json: "context: r3 deterministic test node".into(),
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
    Err(Status::unimplemented("not used by r3 e2e"))
}

#[tonic::async_trait]
impl HelixMind for MockMind {
    async fn helix_query(
        &self,
        request: Request<HelixQueryRequest>,
    ) -> Result<Response<HelixQueryResult>, Status> {
        let req = request.into_inner();
        self.queries.lock().unwrap().push(req.query.clone());
        Ok(Response::new(HelixQueryResult {
            effective_mode: CognitiveMode::Skilled as i32,
            mode_negotiation: "mock: deterministic r3 e2e double".into(),
            nodes: vec![node()],
            edges: vec![],
            trace_id: "mock-mind-r3".into(),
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
    async fn query_keywords(
        &self,
        _: Request<QueryKeywordsRequest>,
    ) -> Result<Response<QueryKeywordsResponse>, Status> {
        Ok(Response::new(QueryKeywordsResponse {
            keywords: vec!["r3".into()],
        }))
    }
    async fn remember(
        &self,
        _: Request<RememberRequest>,
    ) -> Result<Response<RememberResponse>, Status> {
        unused()
    }
    async fn query(&self, _: Request<QueryRequest>) -> Result<Response<QueryResponse>, Status> {
        unused()
    }
    async fn advanced_query(
        &self,
        _: Request<AdvancedQueryRequest>,
    ) -> Result<Response<QueryResponse>, Status> {
        unused()
    }
    async fn forget(&self, _: Request<ForgetRequest>) -> Result<Response<ForgetResponse>, Status> {
        unused()
    }
    async fn helix_consolidate(
        &self,
        _: Request<HelixConsolidateRequest>,
    ) -> Result<Response<HelixConsolidateResult>, Status> {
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
    async fn helix_craft(
        &self,
        _: Request<HelixCraftRequest>,
    ) -> Result<Response<HelixCraftResult>, Status> {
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

async fn spawn_mock_mind() -> (String, tokio::sync::oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let queries = Arc::new(Mutex::new(Vec::new()));
    let svc = HelixMindServer::new(MockMind { queries });
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = tonic::transport::Server::builder()
            .add_service(svc)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = rx.await;
            })
            .await;
    });
    (format!("http://{addr}"), tx)
}

// ---------- Green E2E: Turn1 auto A -> Turn2 manual B -> Turn3 default, then Tuck rejections ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_real_tuck_anaphase_per_turn_binding_green() {
    let tuck_bin = tuck_bin();
    assert!(
        tuck_bin.exists(),
        "missing real Tuck binary at {}; build with `cargo build -p tuck --features gateway,access,audit_chain`",
        tuck_bin.display()
    );
    let ev = evidence_root().join("green");
    std::fs::create_dir_all(&ev).unwrap();
    let work = temp_dir_guard("r3-e2e-green");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(60))
        .build()
        .unwrap();

    let up_a = UpstreamMock::start("a").await;
    let up_b = UpstreamMock::start("b").await;
    let flow = FlowMock::start(
        vec![
            ModelSpec::new("supplier-a", "model-a", &up_a.base),
            ModelSpec::new("supplier-b", "model-b", &up_b.base),
        ],
        REGISTRY_DIGEST,
    )
    .await;
    let (tentacle_url, _captured, tentacle_shutdown, tentacle_handle) =
        spawn_mock_tentacle(MockTentacle::new()).await;
    let (mind_url, mind_shutdown) = spawn_mock_mind().await;

    let tuck_port = free_loopback_port();
    let tuck_url = format!("http://127.0.0.1:{tuck_port}");
    let audit_path = ev.join("tuck-audit.jsonl");
    let _ = std::fs::remove_file(&audit_path);
    let tuck_cfg_raw = work.join("tuck-config.toml");
    write_tuck_config(
        &tuck_cfg_raw,
        &ev.join("tuck-config.redacted.toml"),
        tuck_port,
        &audit_path,
        true,
        &[
            ("supplier-a", up_a.base.as_str(), KEY_A),
            ("supplier-b", up_b.base.as_str(), KEY_B),
        ],
    );
    let mut tuck = spawn_logged(
        "tuck",
        &tuck_bin,
        &["--config".into(), tuck_cfg_raw.display().to_string()],
        &work,
        &ev,
        &[],
    );
    assert!(
        wait_http(
            &client,
            &format!("{tuck_url}/v1/security/gate"),
            |s| s == 405 || s == 200,
            Duration::from_secs(10)
        )
        .await,
        "real Tuck did not become ready; stderr:\n{}",
        read_text(&ev.join("tuck.stderr.log"))
    );
    assert_eq!(
        rows(&audit_path).len(),
        0,
        "Tuck startup must not append audit rows"
    );

    let ana_port = free_loopback_port();
    let ana_base = format!("http://127.0.0.1:{ana_port}");
    let ana_cfg = work.join("anaphase-config.toml");
    write_anaphase_config(
        &ana_cfg,
        &ev.join("anaphase-config.toml"),
        ana_port,
        &work,
        &mind_url,
        &tentacle_url,
        &tuck_url,
        &flow.base,
        &tuck_cfg_raw,
        "model-a",
        "supplier-a",
        &["supplier-b", "supplier-a", "supplier-b"],
    );
    let gate_token = gate_token();
    let tentacle_key = common::tentacle_caller_key_value().to_string();
    let mut anaphase = spawn_logged(
        "anaphase",
        &PathBuf::from(env!("CARGO_BIN_EXE_anaphase")),
        &[
            "--config".into(),
            ana_cfg.display().to_string(),
            "--runtime".into(),
            "foundation".into(),
        ],
        &work,
        &ev,
        &[
            ("ANAPHASE_REASONING_API_KEY", CALLER_KEY),
            ("ANAPHASE_SECURITY_GATE_TOKEN", gate_token.as_str()),
            ("ANAPHASE_TENTACLE_CALLER_KEY", tentacle_key.as_str()),
            (anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED, "1"),
        ],
    );
    assert!(
        wait_http(
            &client,
            &format!("{ana_base}/v1/runtime/info"),
            |s| s == 200,
            Duration::from_secs(20)
        )
        .await,
        "real Anaphase did not become ready; stderr:\n{}",
        read_text(&ev.join("anaphase.stderr.log"))
    );
    let info: Value = client
        .get(format!("{ana_base}/v1/runtime/info"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["runtime"], "foundation");
    write_json(&ev.join("anaphase-runtime-info.json"), &info);
    assert_eq!(
        flow.route_calls(),
        0,
        "startup preflight must not call /api/route"
    );
    assert!(
        flow.contract_calls() >= 1,
        "startup preflight must GET /api/contract"
    );
    assert_eq!(flow.route_calls(), 0);
    assert_eq!(up_a.hit_count(), 0);
    assert_eq!(up_b.hit_count(), 0);
    // Foundation startup runs the authenticated governance capability probe,
    // which proves audit persistence by writing exactly one security_gate row.
    let startup_rows = rows(&audit_path);
    assert_eq!(
        startup_rows.len(),
        1,
        "startup must leave exactly the gate capability probe row"
    );
    assert_eq!(startup_rows[0]["payload"]["source"], "security_gate");
    assert_eq!(
        startup_rows[0]["payload"]["job_id"],
        "b17-governance-capability-probe"
    );
    assert_eq!(
        startup_rows[0]["payload"]["tool"],
        "governance-capability-probe"
    );

    let lv = allowlist_version();
    let tuck_reasoning_ep = format!("{tuck_url}/v1");

    // ---------- Turn 1: Auto -> supplier-a / model-a ----------
    let pref1 = client
        .post(format!("{ana_base}/v1/model-preference"))
        .json(&json!({"mode": "auto"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        pref1.status().as_u16(),
        200,
        "set auto preference: {}",
        pref1.text().await.unwrap()
    );
    flow.push_route(RouteReply::new("supplier-a", "model-a", &up_a.base));
    let chat1 = client
        .post(format!("{ana_base}/v1/chat"))
        .json(&json!({"message": "r3 turn one"}))
        .send()
        .await
        .unwrap();
    let status1 = chat1.status().as_u16();
    let text1 = chat1.text().await.unwrap();
    std::fs::write(ev.join("turn1-auto-a.json"), &text1).unwrap();
    assert_eq!(
        status1,
        200,
        "turn1 body={text1}\nstderr:\n{}",
        read_text(&ev.join("anaphase.stderr.log"))
    );
    let body1: Value = serde_json::from_str(&text1).unwrap();
    assert_eq!(body1["success"], true, "turn1={body1}");
    assert_eq!(body1["done"], true, "turn1={body1}");
    assert_eq!(body1["runtime"], "foundation");
    assert!(
        body1["reply"]
            .as_str()
            .unwrap_or("")
            .contains("R3-FAKE-REPLY-a"),
        "turn1 reply={body1}"
    );
    assert_eq!(body1["model"], "model-a");
    let r1 = &body1["route"];
    assert_eq!(r1["mode"], "auto");
    assert_eq!(r1["policy"], "auto_text_pipeline");
    assert_eq!(r1["supplier_id"], "supplier-a");
    assert_eq!(r1["model_id"], "model-a");
    assert_eq!(r1["endpoint"], tuck_reasoning_ep);
    assert_eq!(r1["upstream_endpoint_url"], up_a.base);
    assert_eq!(r1["route_binding"], "tuck");
    assert_eq!(r1["allowlist_version"], lv);
    assert_eq!(r1["route_call"], true);
    assert_eq!(
        flow.route_calls(),
        1,
        "auto turn must call /api/route exactly once"
    );
    let reqs = flow.route_requests();
    assert_eq!(reqs[0]["mode"], "auto");
    assert_eq!(
        reqs[0]["requirements"]["allowed_supplier_ids"],
        json!(["supplier-a", "supplier-b"])
    );
    assert_eq!(reqs[0]["query"], "r3 turn one");
    assert_eq!(up_a.hit_count(), 1, "Turn1 must hit only supplier-a");
    assert_eq!(up_b.hit_count(), 0, "Turn1 must not touch supplier-b");
    let a_hits = up_a.hits();
    assert_eq!(a_hits[0].path, "/v1/chat/completions");
    assert_eq!(
        a_hits[0].authorization.as_deref(),
        Some(format!("Bearer {KEY_A}").as_str())
    );
    assert_eq!(a_hits[0].body["model"], "model-a");
    assert_eq!(
        rows(&audit_path)[1]["payload"]["data"]["route_tier"],
        "supplier-a"
    );
    assert_eq!(
        rows(&audit_path).len(),
        3,
        "startup probe + Turn1 success (request + response)"
    );

    // ---------- Turn 2: Manual -> supplier-b / model-b ----------
    let pref2 = client
        .post(format!("{ana_base}/v1/model-preference"))
        .json(&json!({"mode": "manual", "supplier_id": "supplier-b", "model_id": "model-b"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        pref2.status().as_u16(),
        200,
        "set manual preference: {}",
        pref2.text().await.unwrap()
    );
    flow.push_route(RouteReply::new("supplier-b", "model-b", &up_b.base).policy("manual_exact"));
    let chat2 = client
        .post(format!("{ana_base}/v1/chat"))
        .json(&json!({"message": "r3 turn two"}))
        .send()
        .await
        .unwrap();
    let status2 = chat2.status().as_u16();
    let text2 = chat2.text().await.unwrap();
    std::fs::write(ev.join("turn2-manual-b.json"), &text2).unwrap();
    assert_eq!(
        status2,
        200,
        "turn2 body={text2}\nstderr:\n{}",
        read_text(&ev.join("anaphase.stderr.log"))
    );
    let body2: Value = serde_json::from_str(&text2).unwrap();
    assert_eq!(body2["success"], true, "turn2={body2}");
    assert_eq!(body2["runtime"], "foundation");
    assert!(
        body2["reply"]
            .as_str()
            .unwrap_or("")
            .contains("R3-FAKE-REPLY-b"),
        "turn2 reply={body2}"
    );
    assert_eq!(body2["model"], "model-b");
    let r2 = &body2["route"];
    assert_eq!(r2["mode"], "manual");
    assert_eq!(r2["policy"], "manual_exact");
    assert_eq!(r2["supplier_id"], "supplier-b");
    assert_eq!(r2["model_id"], "model-b");
    assert_eq!(r2["endpoint"], tuck_reasoning_ep);
    assert_eq!(r2["upstream_endpoint_url"], up_b.base);
    assert_eq!(r2["route_binding"], "tuck");
    assert_eq!(r2["allowlist_version"], lv);
    assert_eq!(r2["route_call"], true);
    assert_eq!(
        flow.route_calls(),
        2,
        "manual turn must call /api/route exactly once"
    );
    let reqs = flow.route_requests();
    assert_eq!(reqs[1]["mode"], "manual");
    assert_eq!(
        reqs[1]["manual"],
        json!({"supplier_id": "supplier-b", "model_id": "model-b"})
    );
    assert_eq!(
        reqs[1]["requirements"]["allowed_supplier_ids"],
        json!(["supplier-a", "supplier-b"])
    );
    assert_eq!(up_a.hit_count(), 1, "Turn2 must not touch supplier-a");
    assert_eq!(up_b.hit_count(), 1, "Turn2 must hit only supplier-b");
    let b_hits = up_b.hits();
    assert_eq!(b_hits[0].path, "/v1/chat/completions");
    assert_eq!(
        b_hits[0].authorization.as_deref(),
        Some(format!("Bearer {KEY_B}").as_str())
    );
    assert_eq!(b_hits[0].body["model"], "model-b");
    assert_eq!(
        rows(&audit_path)[3]["payload"]["data"]["route_tier"],
        "supplier-b"
    );
    assert_eq!(
        rows(&audit_path).len(),
        5,
        "Turn2 success adds request + response"
    );

    // ---------- Turn 3: no preference -> config default, no /api/route ----------
    let pref3 = client
        .post(format!("{ana_base}/v1/model-preference"))
        .json(&json!({"mode": "default"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        pref3.status().as_u16(),
        200,
        "clear preference: {}",
        pref3.text().await.unwrap()
    );
    let route_calls_before_default = flow.route_calls();
    let chat3 = client
        .post(format!("{ana_base}/v1/chat"))
        .json(&json!({"message": "r3 turn three default"}))
        .send()
        .await
        .unwrap();
    let status3 = chat3.status().as_u16();
    let text3 = chat3.text().await.unwrap();
    std::fs::write(ev.join("turn3-default.json"), &text3).unwrap();
    assert_eq!(
        status3,
        200,
        "turn3 body={text3}\nstderr:\n{}",
        read_text(&ev.join("anaphase.stderr.log"))
    );
    let body3: Value = serde_json::from_str(&text3).unwrap();
    assert_eq!(body3["success"], true, "turn3={body3}");
    assert!(
        body3["reply"]
            .as_str()
            .unwrap_or("")
            .contains("R3-FAKE-REPLY-a"),
        "turn3 reply={body3}"
    );
    assert_eq!(body3["model"], "model-a");
    let r3 = &body3["route"];
    assert_eq!(r3["mode"], "default");
    assert_eq!(r3["policy"], "config_default");
    assert_eq!(r3["supplier_id"], "supplier-a");
    assert_eq!(r3["model_id"], "model-a");
    assert_eq!(r3["endpoint"], tuck_reasoning_ep);
    assert_eq!(r3["upstream_endpoint_url"], up_a.base);
    assert_eq!(r3["route_binding"], "tuck");
    assert_eq!(r3["allowlist_version"], lv);
    assert_eq!(
        r3["route_call"], false,
        "criterion 3: no preference => route_call == false"
    );
    assert_eq!(
        flow.route_calls(),
        route_calls_before_default,
        "no-preference turn must not call /api/route"
    );
    assert_eq!(up_a.hit_count(), 2, "Turn3 default tier hits supplier-a");
    assert_eq!(up_b.hit_count(), 1);
    let a_hits = up_a.hits();
    assert_eq!(
        a_hits[1].authorization.as_deref(),
        Some(format!("Bearer {KEY_A}").as_str())
    );
    assert_eq!(a_hits[1].body["model"], "model-a");
    assert_eq!(
        rows(&audit_path)[5]["payload"]["data"]["route_tier"],
        "supplier-a"
    );
    assert_eq!(
        rows(&audit_path).len(),
        7,
        "Turn3 success adds request + response"
    );

    // ---------- Anaphase journal model_routed evidence ----------
    let events_copy = ev.join("anaphase-events");
    // Re-runs against a persistent R3_EVIDENCE_DIR must not merge prior rows.
    let _ = std::fs::remove_dir_all(&events_copy);
    copy_dir_recursive(&work.join("events"), &events_copy);
    let routed = collect_model_routed_rows(&events_copy);
    assert_eq!(
        routed.len(),
        3,
        "three turns => three model_routed observations: {routed:?}"
    );
    let r_auto = routed
        .iter()
        .find(|r| r["route_call"] == true && r["mode"] == "auto")
        .expect("auto model_routed observation");
    assert_eq!(r_auto["supplier_id"], "supplier-a");
    assert_eq!(r_auto["model_id"], "model-a");
    assert_eq!(r_auto["endpoint"], tuck_reasoning_ep);
    assert_eq!(r_auto["upstream_endpoint_url"], up_a.base);
    assert_eq!(r_auto["route_binding"], "tuck");
    assert_eq!(r_auto["allowlist_version"], lv);
    let r_manual = routed
        .iter()
        .find(|r| r["route_call"] == true && r["mode"] == "manual")
        .expect("manual model_routed observation");
    assert_eq!(r_manual["supplier_id"], "supplier-b");
    assert_eq!(r_manual["model_id"], "model-b");
    assert_eq!(r_manual["endpoint"], tuck_reasoning_ep);
    assert_eq!(r_manual["upstream_endpoint_url"], up_b.base);
    assert_eq!(r_manual["route_binding"], "tuck");
    assert_eq!(r_manual["allowlist_version"], lv);
    let r_default = routed
        .iter()
        .find(|r| r["route_call"] == false)
        .expect("config-default model_routed observation");
    assert_eq!(r_default["policy"], "config_default");
    assert_eq!(r_default["supplier_id"], "supplier-a");
    assert_eq!(r_default["model_id"], "model-a");
    assert_eq!(r_default["endpoint"], tuck_reasoning_ep);
    assert_eq!(r_default["upstream_endpoint_url"], up_a.base);
    assert_eq!(r_default["route_binding"], "tuck");
    assert_eq!(r_default["allowlist_version"], lv);
    write_json(
        &ev.join("journal-model-routed-proof.json"),
        &Value::Array(routed),
    );

    // ---------- Tuck strict rejects: missing / unknown tier ----------
    let reject_missing = client
        .post(format!("{tuck_url}/v1/chat/completions"))
        .header("authorization", format!("Bearer {CALLER_KEY}"))
        .header("x-tuck-trace", "r3-e2e-missing-tier")
        .json(&json!({"model": "model-a", "messages": [{"role": "user", "content": "no tier"}], "stream": false}))
        .send()
        .await
        .unwrap();
    let rm_status = reject_missing.status().as_u16();
    let rm_text = reject_missing.text().await.unwrap();
    std::fs::write(ev.join("tuck-reject-missing-tier.json"), &rm_text).unwrap();
    assert_eq!(rm_status, 400, "missing tier body={rm_text}");
    let rm_body: Value = serde_json::from_str(&rm_text).unwrap();
    assert_eq!(rm_body["error"]["type"], "route_tier_missing");

    let reject_unknown = client
        .post(format!("{tuck_url}/v1/chat/completions"))
        .header("authorization", format!("Bearer {CALLER_KEY}"))
        .header("x-tuck-trace", "r3-e2e-unknown-tier")
        .header("X-Route-Tier", "unknown-tier")
        .json(&json!({"model": "model-a", "messages": [{"role": "user", "content": "bad tier"}], "stream": false}))
        .send()
        .await
        .unwrap();
    let ru_status = reject_unknown.status().as_u16();
    let ru_text = reject_unknown.text().await.unwrap();
    std::fs::write(ev.join("tuck-reject-unknown-tier.json"), &ru_text).unwrap();
    assert_eq!(ru_status, 400, "unknown tier body={ru_text}");
    let ru_body: Value = serde_json::from_str(&ru_text).unwrap();
    assert_eq!(ru_body["error"]["type"], "route_tier_unknown");

    assert_eq!(
        up_a.hit_count(),
        2,
        "strict rejections must not reach upstream-a"
    );
    assert_eq!(
        up_b.hit_count(),
        1,
        "strict rejections must not reach upstream-b"
    );
    let audit_rows = rows(&audit_path);
    assert_eq!(
        audit_rows.len(),
        9,
        "startup probe + 3 successes (6 rows) + 2 rejections (1 terminal row each)"
    );
    assert_eq!(audit_rows[0]["payload"]["source"], "security_gate");
    let kinds: Vec<&str> = audit_rows[1..]
        .iter()
        .map(|r| r["payload"]["kind"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        kinds,
        vec![
            "request", "response", "request", "response", "request", "response", "response",
            "response"
        ]
    );
    let request_tiers: Vec<&str> = audit_rows
        .iter()
        .filter(|r| r["payload"]["kind"] == "request")
        .map(|r| r["payload"]["data"]["route_tier"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        request_tiers,
        vec!["supplier-a", "supplier-b", "supplier-a"]
    );
    let d_missing = &audit_rows[7]["payload"]["data"];
    assert_eq!(audit_rows[7]["payload"]["kind"], "response");
    assert_eq!(d_missing["status"], 400);
    assert_eq!(d_missing["error_class"], "route_tier_missing");
    assert_eq!(d_missing["error_reason"], "x_route_tier_header_required");
    assert!(d_missing["route_tier"].is_null());
    let d_unknown = &audit_rows[8]["payload"]["data"];
    assert_eq!(audit_rows[8]["payload"]["kind"], "response");
    assert_eq!(d_unknown["status"], 400);
    assert_eq!(d_unknown["error_class"], "route_tier_unknown");
    assert_eq!(d_unknown["error_reason"], "tier_not_in_strict_upstreams");
    assert_eq!(d_unknown["route_tier"], "unknown-tier");

    // ---------- Real Tuck --verify-chain ----------
    let verify = Command::new(&tuck_bin)
        .args(["--verify-chain", audit_path.to_str().unwrap()])
        .output()
        .expect("run tuck --verify-chain");
    let verify_stdout = String::from_utf8_lossy(&verify.stdout).to_string();
    let verify_stderr = String::from_utf8_lossy(&verify.stderr).to_string();
    write_json(
        &ev.join("tuck-verify-chain.json"),
        &json!({
            "command": format!("{} --verify-chain {}", tuck_bin.display(), audit_path.display()),
            "exit_code": verify.status.code(),
            "stdout": serde_json::from_str::<Value>(&verify_stdout).unwrap_or(Value::String(verify_stdout.clone())),
            "stderr": verify_stderr,
        }),
    );
    assert!(
        verify.status.success(),
        "tuck --verify-chain must pass; stdout={verify_stdout} stderr={verify_stderr}"
    );
    let verify_json: Value = serde_json::from_str(&verify_stdout).expect("verify-chain JSON");
    assert_eq!(verify_json["ok"], true, "verify={verify_json}");
    assert_eq!(verify_json["records"], 9, "verify={verify_json}");

    // ---------- Sanitized evidence summaries ----------
    write_json(
        &ev.join("flowmodus-route-requests.json"),
        &Value::Array(flow.route_requests()),
    );
    write_json(
        &ev.join("upstream-proof.json"),
        &json!({
            "supplier_a_hits": up_a.hit_count(),
            "supplier_b_hits": up_b.hit_count(),
            "supplier_a": a_hits.iter().map(|h| json!({
                "path": h.path, "route_tier": h.route_tier, "model": h.body["model"],
                "authorization_is_supplier_a_key": h.authorization.as_deref() == Some(format!("Bearer {KEY_A}").as_str()),
            })).collect::<Vec<_>>(),
            "supplier_b": b_hits.iter().map(|h| json!({
                "path": h.path, "route_tier": h.route_tier, "model": h.body["model"],
                "authorization_is_supplier_b_key": h.authorization.as_deref() == Some(format!("Bearer {KEY_B}").as_str()),
            })).collect::<Vec<_>>(),
        }),
    );
    write_json(
        &ev.join("summary.json"),
        &json!({
            "turn1": {"mode": "auto", "supplier_id": "supplier-a", "model_id": "model-a", "route_call": true, "upstream": "supplier-a"},
            "turn2": {"mode": "manual", "supplier_id": "supplier-b", "model_id": "model-b", "route_call": true, "upstream": "supplier-b"},
            "turn3": {"mode": "default", "policy": "config_default", "supplier_id": "supplier-a", "model_id": "model-a", "route_call": false, "upstream": "supplier-a"},
            "allowlist_version": lv,
            "tuck_audit_rows": 9,
            "startup_gate_probe_rows": 1,
            "tuck_verify_chain_exit": verify.status.code(),
            "tuck_verify_chain_ok": verify_json["ok"],
            "real_flowmodus_called": false,
            "external_network_used": false,
        }),
    );

    anaphase.kill();
    tuck.kill();
    let _ = tentacle_shutdown.send(());
    tentacle_handle.abort();
    let _ = mind_shutdown.send(());
    assert_no_secrets_in_dir(&ev);
    let _ = std::fs::remove_dir_all(&work);
}

// ---------- Red E2E: real Tuck + real Anaphase preflight failures ----------

async fn assert_preflight_exit2(
    client: &reqwest::Client,
    ev: &Path,
    work: &Path,
    tuck_cfg_raw: &Path,
    tuck_url: &str,
    flow_url: &str,
    expected_error: &str,
) -> String {
    let ana_port = free_loopback_port();
    let ana_cfg = work.join("anaphase-config.toml");
    write_anaphase_config(
        &ana_cfg,
        &ev.join("anaphase-config.toml"),
        ana_port,
        work,
        "http://127.0.0.1:9",
        "http://127.0.0.1:9",
        tuck_url,
        flow_url,
        tuck_cfg_raw,
        "model-a",
        "supplier-a",
        &["supplier-a", "supplier-b"],
    );
    let gate_token = gate_token();
    let tentacle_key = common::tentacle_caller_key_value().to_string();
    let mut ana = spawn_logged(
        "anaphase",
        &PathBuf::from(env!("CARGO_BIN_EXE_anaphase")),
        &[
            "--config".into(),
            ana_cfg.display().to_string(),
            "--runtime".into(),
            "foundation".into(),
        ],
        work,
        ev,
        &[
            ("ANAPHASE_REASONING_API_KEY", CALLER_KEY),
            ("ANAPHASE_SECURITY_GATE_TOKEN", gate_token.as_str()),
            ("ANAPHASE_TENTACLE_CALLER_KEY", tentacle_key.as_str()),
            (anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED, "1"),
        ],
    );
    let status = ana
        .wait_exit(Duration::from_secs(15))
        .await
        .expect("Anaphase preflight failure must exit promptly");
    let stderr = read_text(&ev.join("anaphase.stderr.log"));
    assert_eq!(
        status.code(),
        Some(2),
        "preflight failure must exit 2; stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("tuck_binding_preflight_failed") && stderr.contains(expected_error),
        "expected `tuck_binding_preflight_failed: ...{expected_error}...`; stderr:\n{stderr}"
    );
    let port_open = std::net::TcpStream::connect_timeout(
        &format!("127.0.0.1:{ana_port}").parse().unwrap(),
        Duration::from_millis(200),
    )
    .is_ok();
    assert!(
        !port_open,
        "preflight failure must not bind the Anaphase HTTP port"
    );
    let _ = client;
    stderr
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_real_dual_process_preflight_red_cases() {
    let tuck_bin = tuck_bin();
    assert!(
        tuck_bin.exists(),
        "missing real Tuck binary at {}",
        tuck_bin.display()
    );
    let ev_root = evidence_root().join("red");
    std::fs::create_dir_all(&ev_root).unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();

    let up_a = UpstreamMock::start("red-a").await;
    let up_b = UpstreamMock::start("red-b").await;
    let flow = FlowMock::start(
        vec![
            ModelSpec::new("supplier-a", "model-a", &up_a.base),
            ModelSpec::new("supplier-b", "model-b", &up_b.base),
        ],
        REGISTRY_DIGEST,
    )
    .await;

    // --- Case 1: Tuck strict=false, running real Tuck; Anaphase refuses before contract/route ---
    {
        let ev = ev_root.join("strict-false");
        std::fs::create_dir_all(&ev).unwrap();
        let work = temp_dir_guard("r3-red-strict-false");
        let port = free_loopback_port();
        let tuck_url = format!("http://127.0.0.1:{port}");
        let audit = ev.join("tuck-audit.jsonl");
        let _ = std::fs::remove_file(&audit);
        let cfg = work.join("tuck-config.toml");
        write_tuck_config(
            &cfg,
            &ev.join("tuck-config.redacted.toml"),
            port,
            &audit,
            false,
            &[
                ("supplier-a", up_a.base.as_str(), KEY_A),
                ("supplier-b", up_b.base.as_str(), KEY_B),
            ],
        );
        let mut tuck = spawn_logged(
            "tuck",
            &tuck_bin,
            &["--config".into(), cfg.display().to_string()],
            &work,
            &ev,
            &[],
        );
        assert!(
            wait_http(
                &client,
                &format!("{tuck_url}/v1/security/gate"),
                |s| s == 405 || s == 200,
                Duration::from_secs(10)
            )
            .await,
            "real Tuck strict=false did not start; stderr:\n{}",
            read_text(&ev.join("tuck.stderr.log"))
        );
        let contract_before = flow.contract_calls();
        let route_before = flow.route_calls();
        let stderr = assert_preflight_exit2(
            &client,
            &ev,
            &work,
            &cfg,
            &tuck_url,
            &flow.base,
            "route_tier_strict_required",
        )
        .await;
        assert_eq!(
            flow.contract_calls(),
            contract_before,
            "strict=false must fail before GET contract"
        );
        assert_eq!(flow.route_calls(), route_before);
        assert_eq!(up_a.hit_count(), 0);
        assert_eq!(up_b.hit_count(), 0);
        assert_eq!(
            rows(&audit).len(),
            0,
            "preflight failure writes no Tuck audit rows"
        );
        write_json(
            &ev.join("summary.json"),
            &json!({
                "case": "strict_false_real_tuck_running",
                "expected_error": "tuck_binding_preflight_failed: route_tier_strict_required",
                "exit_code": 2,
                "tuck_audit_rows": rows(&audit).len(),
                "upstream_hits": up_a.hit_count() + up_b.hit_count(),
                "flowmodus_route_calls": flow.route_calls(),
                "contract_calls_delta": flow.contract_calls() - contract_before,
                "tuck_process_was_ready": true,
            }),
        );
        tuck.kill();
        assert_no_secrets_in_dir(&ev);
        let _ = (stderr, std::fs::remove_dir_all(&work));
    }

    // --- Case 2: base_url contract/Tuck mismatch, real Tuck strict=true running ---
    {
        let ev = ev_root.join("base-url-mismatch");
        std::fs::create_dir_all(&ev).unwrap();
        let work = temp_dir_guard("r3-red-base-url");
        let port = free_loopback_port();
        let tuck_url = format!("http://127.0.0.1:{port}");
        let audit = ev.join("tuck-audit.jsonl");
        let _ = std::fs::remove_file(&audit);
        let cfg = work.join("tuck-config.toml");
        write_tuck_config(
            &cfg,
            &ev.join("tuck-config.redacted.toml"),
            port,
            &audit,
            true,
            &[
                ("supplier-a", "http://127.0.0.1:9/v1", KEY_A),
                ("supplier-b", up_b.base.as_str(), KEY_B),
            ],
        );
        let mut tuck = spawn_logged(
            "tuck",
            &tuck_bin,
            &["--config".into(), cfg.display().to_string()],
            &work,
            &ev,
            &[],
        );
        assert!(
            wait_http(
                &client,
                &format!("{tuck_url}/v1/security/gate"),
                |s| s == 405 || s == 200,
                Duration::from_secs(10)
            )
            .await,
            "real Tuck strict=true (mismatch config) did not start; stderr:\n{}",
            read_text(&ev.join("tuck.stderr.log"))
        );
        let contract_before = flow.contract_calls();
        let route_before = flow.route_calls();
        let _ = assert_preflight_exit2(
            &client,
            &ev,
            &work,
            &cfg,
            &tuck_url,
            &flow.base,
            "base_url_mismatch",
        )
        .await;
        assert!(
            flow.contract_calls() > contract_before,
            "mismatch check reads FlowModus contract"
        );
        assert_eq!(flow.route_calls(), route_before);
        assert_eq!(up_a.hit_count() + up_b.hit_count(), 0);
        assert_eq!(rows(&audit).len(), 0);
        write_json(
            &ev.join("summary.json"),
            &json!({
                "case": "base_url_mismatch_real_tuck_running",
                "expected_error": "tuck_binding_preflight_failed: ...base_url_mismatch...",
                "exit_code": 2,
                "tuck_audit_rows": rows(&audit).len(),
                "upstream_hits": up_a.hit_count() + up_b.hit_count(),
                "flowmodus_route_calls": flow.route_calls(),
                "contract_calls_delta": flow.contract_calls() - contract_before,
            }),
        );
        tuck.kill();
        assert_no_secrets_in_dir(&ev);
        let _ = std::fs::remove_dir_all(&work);
    }

    // --- Case 3: allowlist tier missing from Tuck upstreams, real Tuck strict=true running ---
    {
        let ev = ev_root.join("missing-tier");
        std::fs::create_dir_all(&ev).unwrap();
        let work = temp_dir_guard("r3-red-missing-tier");
        let port = free_loopback_port();
        let tuck_url = format!("http://127.0.0.1:{port}");
        let audit = ev.join("tuck-audit.jsonl");
        let _ = std::fs::remove_file(&audit);
        let cfg = work.join("tuck-config.toml");
        write_tuck_config(
            &cfg,
            &ev.join("tuck-config.redacted.toml"),
            port,
            &audit,
            true,
            &[("supplier-a", up_a.base.as_str(), KEY_A)],
        );
        let mut tuck = spawn_logged(
            "tuck",
            &tuck_bin,
            &["--config".into(), cfg.display().to_string()],
            &work,
            &ev,
            &[],
        );
        assert!(
            wait_http(
                &client,
                &format!("{tuck_url}/v1/security/gate"),
                |s| s == 405 || s == 200,
                Duration::from_secs(10)
            )
            .await,
            "real Tuck strict=true (one tier) did not start; stderr:\n{}",
            read_text(&ev.join("tuck.stderr.log"))
        );
        let contract_before = flow.contract_calls();
        let route_before = flow.route_calls();
        let _ = assert_preflight_exit2(
            &client,
            &ev,
            &work,
            &cfg,
            &tuck_url,
            &flow.base,
            "tuck_upstream_missing",
        )
        .await;
        assert!(flow.contract_calls() > contract_before);
        assert_eq!(flow.route_calls(), route_before);
        assert_eq!(up_a.hit_count() + up_b.hit_count(), 0);
        assert_eq!(rows(&audit).len(), 0);
        write_json(
            &ev.join("summary.json"),
            &json!({
                "case": "allowlist_tier_missing_from_tuck_real_tuck_running",
                "expected_error": "tuck_binding_preflight_failed: ...tuck_upstream_missing...",
                "exit_code": 2,
                "tuck_audit_rows": rows(&audit).len(),
                "upstream_hits": up_a.hit_count() + up_b.hit_count(),
                "flowmodus_route_calls": flow.route_calls(),
                "contract_calls_delta": flow.contract_calls() - contract_before,
            }),
        );
        tuck.kill();
        assert_no_secrets_in_dir(&ev);
        let _ = std::fs::remove_dir_all(&work);
    }

    // --- Case 4: FlowModus contract endpoint unreachable, real Tuck strict=true running ---
    {
        let ev = ev_root.join("flowmodus-unreachable");
        std::fs::create_dir_all(&ev).unwrap();
        let work = temp_dir_guard("r3-red-flowmodus");
        let port = free_loopback_port();
        let tuck_url = format!("http://127.0.0.1:{port}");
        let audit = ev.join("tuck-audit.jsonl");
        let _ = std::fs::remove_file(&audit);
        let cfg = work.join("tuck-config.toml");
        write_tuck_config(
            &cfg,
            &ev.join("tuck-config.redacted.toml"),
            port,
            &audit,
            true,
            &[
                ("supplier-a", up_a.base.as_str(), KEY_A),
                ("supplier-b", up_b.base.as_str(), KEY_B),
            ],
        );
        let mut tuck = spawn_logged(
            "tuck",
            &tuck_bin,
            &["--config".into(), cfg.display().to_string()],
            &work,
            &ev,
            &[],
        );
        assert!(
            wait_http(
                &client,
                &format!("{tuck_url}/v1/security/gate"),
                |s| s == 405 || s == 200,
                Duration::from_secs(10)
            )
            .await,
            "real Tuck strict=true (valid) did not start; stderr:\n{}",
            read_text(&ev.join("tuck.stderr.log"))
        );
        let dead_port = free_loopback_port();
        let dead_flow = format!("http://127.0.0.1:{dead_port}");
        let route_before = flow.route_calls();
        let _ = assert_preflight_exit2(
            &client,
            &ev,
            &work,
            &cfg,
            &tuck_url,
            &dead_flow,
            "flowmodus_unreachable",
        )
        .await;
        assert_eq!(flow.route_calls(), route_before);
        assert_eq!(up_a.hit_count() + up_b.hit_count(), 0);
        assert_eq!(rows(&audit).len(), 0);
        write_json(
            &ev.join("summary.json"),
            &json!({
                "case": "flowmodus_unreachable_real_tuck_running",
                "expected_error": "tuck_binding_preflight_failed: flowmodus_unreachable",
                "exit_code": 2,
                "tuck_audit_rows": rows(&audit).len(),
                "upstream_hits": up_a.hit_count() + up_b.hit_count(),
                "flowmodus_route_calls": flow.route_calls(),
            }),
        );
        tuck.kill();
        assert_no_secrets_in_dir(&ev);
        let _ = std::fs::remove_dir_all(&work);
    }
}

// ---------- Red E2E: real Tuck startup refuses invalid strict configs ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_real_tuck_startup_refuses_invalid_strict_configs() {
    let tuck_bin = tuck_bin();
    assert!(
        tuck_bin.exists(),
        "missing real Tuck binary at {}",
        tuck_bin.display()
    );
    let ev_root = evidence_root().join("red-tuck-startup");
    std::fs::create_dir_all(&ev_root).unwrap();
    let up_a = UpstreamMock::start("startup-a").await;
    let up_b = UpstreamMock::start("startup-b").await;
    let cases: Vec<(&str, bool, Vec<(&str, &str, &str)>, &str)> = vec![
        (
            "empty-upstreams",
            true,
            vec![],
            "gateway.route_tier_strict requires non-empty [[gateway.upstreams]]",
        ),
        (
            "duplicate-tier",
            true,
            vec![
                ("supplier-a", up_a.base.as_str(), KEY_A),
                ("supplier-a", up_b.base.as_str(), KEY_B),
            ],
            "duplicate tier",
        ),
        (
            "empty-tier",
            true,
            vec![("   ", up_a.base.as_str(), KEY_A)],
            "tier must not be empty",
        ),
        (
            "empty-base-url",
            true,
            vec![("supplier-a", "   ", KEY_A)],
            "base_url must not be empty",
        ),
        (
            "missing-upstream-key",
            true,
            vec![("supplier-a", up_a.base.as_str(), "   ")],
            "upstream_key must not be empty",
        ),
    ];
    for (name, strict, upstreams, expected) in cases {
        let ev = ev_root.join(name);
        std::fs::create_dir_all(&ev).unwrap();
        let work = temp_dir_guard(&format!("r3-red-startup-{name}"));
        let port = free_loopback_port();
        let audit = ev.join("tuck-audit.jsonl");
        let cfg = work.join("tuck-config.toml");
        write_tuck_config(
            &cfg,
            &ev.join("tuck-config.redacted.toml"),
            port,
            &audit,
            strict,
            &upstreams,
        );
        let mut tuck = spawn_logged(
            "tuck",
            &tuck_bin,
            &["--config".into(), cfg.display().to_string()],
            &work,
            &ev,
            &[],
        );
        let status = tuck
            .wait_exit(Duration::from_secs(10))
            .await
            .unwrap_or_else(|| panic!("Tuck `{name}` must refuse startup promptly"));
        let stderr = read_text(&ev.join("tuck.stderr.log"));
        assert!(
            !status.success(),
            "Tuck `{name}` must fail startup; stderr:\n{stderr}"
        );
        assert!(
            stderr.contains(expected),
            "Tuck `{name}` must name `{expected}`; stderr:\n{stderr}"
        );
        assert_eq!(
            rows(&audit).len(),
            0,
            "Tuck `{name}` must not start serving/auditing"
        );
        write_json(
            &ev.join("summary.json"),
            &json!({
                "case": name,
                "tuck_exit_code": status.code(),
                "expected_error": expected,
                "tuck_audit_rows": 0,
            }),
        );
        assert_no_secrets_in_dir(&ev);
        let _ = std::fs::remove_dir_all(&work);
    }
    assert_eq!(up_a.hit_count() + up_b.hit_count(), 0);
}
