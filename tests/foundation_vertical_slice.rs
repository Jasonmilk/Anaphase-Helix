//! Vertical-slice proof for Kernel + Runtime. Everything is local and
//! controlled: real `GrpcMindAdapter` / `HttpReasoningAdapter` /
//! `GrpcTentacleAdapter` clients talk to local mock servers on 127.0.0.1
//! (NOT live Helix-Mind / Tentacle / LLM services).

mod common;

use anaphase::adapters::http_reasoning::HttpReasoningAdapter;
use anaphase::adapters::mind::GrpcMindAdapter;
use anaphase::adapters::tentacle::GrpcTentacleAdapter;
use anaphase::config::AnaphaseConfig;
use anaphase::helix_mind_api::helix_mind_server::{HelixMind, HelixMindServer};
use anaphase::helix_mind_api::{
    AdvancedQueryRequest, CognitiveMode, ForgetRequest, ForgetResponse, HelixConsolidateRequest,
    HelixConsolidateResult, HelixCraftRequest, HelixCraftResult, HelixQueryRequest,
    HelixQueryResult, Node, QueryKeywordsRequest, QueryKeywordsResponse, QueryRequest,
    QueryResponse, RememberRequest, RememberResponse,
};
use anaphase::kernel::{JobStatus, Kernel, SessionJournal, StepStatus};
use anaphase::ledger::{Clock, LedgerRecord, VerdictStatus};
use anaphase::runtime::{FoundationRuntime, TaskRequest, TentacleAction};
use anaphase::session_events::read_period;
use anaphase::trace::Redaction;
use common::{spawn_mock_tentacle, MockTentacle};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status};

struct FixedClock(u64);
impl Clock for FixedClock {
    fn now(&self) -> u64 { self.0 }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("anaphase-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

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
    Err(Status::unimplemented("not used by foundation vertical slice"))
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
    async fn query_keywords(
        &self,
        _request: Request<QueryKeywordsRequest>,
    ) -> Result<Response<QueryKeywordsResponse>, Status> {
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

async fn spawn_mock_mind() -> (
    String,
    Arc<Mutex<Vec<String>>>,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let queries = Arc::new(Mutex::new(Vec::new()));
    let svc = HelixMindServer::new(MockMind { queries: queries.clone() });
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        let _ = tonic::transport::Server::builder()
            .add_service(svc)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async { let _ = rx.await; })
            .await;
    });
    (format!("http://{addr}"), queries, tx, handle)
}

async fn spawn_mock_llm(responses: Vec<String>) -> (
    String,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        let mut served = 0usize;
        loop {
            tokio::select! {
                _ = &mut rx => break,
                accepted = listener.accept() => {
                    if let Ok((mut stream, _)) = accepted {
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf).await;
                        let content = responses[served.min(responses.len() - 1)].clone();
                        let body = format!(
                            r#"{{"choices":[{{"message":{{"content":{}}}}}]}}"#,
                            serde_json::to_string(&content).unwrap()
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                            body.len(), body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        served += 1;
                    }
                }
            }
        }
    });
    (format!("http://{addr}"), tx, handle)
}

async fn build_runtime(
    mind_endpoint: &str,
    tentacle_endpoint: &str,
    llm_endpoint: &str,
    dir: PathBuf,
) -> FoundationRuntime {
    let cfg = AnaphaseConfig {
        reasoning_endpoint: Some(llm_endpoint.to_string()),
        reasoning_model: Some("mock".into()),
        reasoning_max_tokens: Some(64),
        ..AnaphaseConfig::default()
    };
    let mind = GrpcMindAdapter::new(mind_endpoint, Default::default()).await.unwrap();
    let tentacle = GrpcTentacleAdapter::new(tentacle_endpoint, common::tentacle_credential()).await.unwrap();
    let reason = HttpReasoningAdapter::new(&cfg, None);
    FoundationRuntime::new(
        Arc::new(mind),
        Arc::new(reason),
        Arc::new(TentacleAction::new(tentacle)),
        dir,
        Redaction::new(vec![]),
        Arc::new(FixedClock(1000)),
        BTreeMap::new(),
    )
}

fn plan_for(tool: &str) -> String {
    format!(r#"{{"calls":[{{"tool":"{tool}","args":{{}},"expect":"ok"}}]}}"#)
}

#[tokio::test]
async fn vertical_slice_reaches_mind_reasoning_tentacle_evidence_and_reply() {
    let mock = MockTentacle::new().with_tool("numbers", r#"{"result":14}"#);
    let captured = mock.clone_for_capture();
    let (tentacle_ep, trace_ids, _t_tx, _t_handle) = spawn_mock_tentacle(mock).await;
    let (llm_ep, _l_tx, _l_handle) = spawn_mock_llm(vec![plan_for("numbers"), "The answer is 14.".into()]).await;
    let (mind_ep, queries, _m_tx, _m_handle) = spawn_mock_mind().await;
    let dir = temp_dir("vertical");
    let runtime = build_runtime(&mind_ep, &tentacle_ep, &llm_ep, dir.clone()).await;

    let report = runtime.run_task(TaskRequest { input: "what is 7 + 7?".into() }).await.unwrap();
    assert_eq!(report.status, JobStatus::Completed, "report={report:?}");
    assert_eq!(report.reply.as_deref(), Some("The answer is 14."));
    assert_eq!(report.evidence_ids.len(), 1);
    assert_eq!(report.memory_node_ids, vec!["n1".to_string()]);
    assert_eq!(report.memory_degraded, None);
    assert!(report.checkpoints.iter().any(|c| c.label == "memory_observed"));
    assert!(report.checkpoints.iter().any(|c| c.label == "verdict"));

    let captured_queries = queries.lock().unwrap().clone();
    assert_eq!(captured_queries, vec!["what is 7 + 7?".to_string()], "memory must go through Mind");
    assert_eq!(trace_ids.all(), vec![format!("{}#0", report.period_id)]);
    assert!(!captured.captured_bloom.all().is_empty(), "action must carry replay-guard bloom");

    let rows = read_period(&dir, &report.period_id).unwrap();
    let kinds: Vec<&str> = rows.iter().map(|r| r.event_type.as_str()).collect();
    for expected in ["turn/start", "user/message", "context/inject", "tool/call", "tool/result", "assistant/reply", "verdict/status", "turn/end"] {
        assert!(kinds.contains(&expected), "missing {expected} in {kinds:?}");
    }
    assert!(rows.iter().all(|r| r.data.get("kernel").and_then(|k| k.get("schema")).and_then(|s| s.as_u64()) == Some(1)));

    let replay_journal = SessionJournal::open_replay(dir.clone(), &report.period_id).unwrap();
    let replayed = Kernel::replay(&replay_journal, Arc::new(FixedClock(0))).unwrap();
    assert_eq!(replayed.state().status, JobStatus::Completed);
    assert_eq!(replayed.state().reply, report.reply);
    assert_eq!(replayed.state().evidence_ids(), report.evidence_ids);
    assert_eq!(replayed.state().checkpoints, report.checkpoints);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn vertical_slice_revalidates_redacted_task_with_replayable_report() {
    let mock = MockTentacle::new().with_tool("numbers", r#"{"result":14}"#);
    let (tentacle_ep, _captured, _t_tx, _t_handle) = spawn_mock_tentacle(mock).await;
    let (llm_ep, _l_tx, _l_handle) = spawn_mock_llm(vec![
        plan_for("numbers"),
        "The answer is 14 with Bearer replysecret.".into(),
    ]).await;
    let (mind_ep, _queries, _m_tx, _m_handle) = spawn_mock_mind().await;
    let dir = temp_dir("vertical-redacted");
    let runtime = build_runtime(&mind_ep, &tentacle_ep, &llm_ep, dir.clone()).await;

    let report = runtime.run_task(TaskRequest {
        input: "please explain Bearer supersecret123".into(),
    }).await.unwrap();
    assert_eq!(report.status, JobStatus::Completed, "report={report:?}");
    assert_eq!(
        report.reply.as_deref(),
        Some("The answer is 14 with [REDACTED]."),
        "TaskReport must expose the canonical redacted reply"
    );

    let text = std::fs::read_to_string(dir.join(format!("{}.events.jsonl", report.period_id))).unwrap();
    for secret in ["supersecret123", "replysecret"] {
        assert!(!text.contains(secret), "raw secret {secret:?} leaked into journal: {text}");
    }
    let replay_journal = SessionJournal::open_replay(dir.clone(), &report.period_id).unwrap();
    let replayed = Kernel::replay(&replay_journal, Arc::new(FixedClock(0))).unwrap();
    assert_eq!(replayed.state().status, JobStatus::Completed);
    assert_eq!(replayed.state().reply, report.reply);
    assert_eq!(replayed.state().evidence_ids(), report.evidence_ids);
    assert_eq!(replayed.state().checkpoints, report.checkpoints);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_binary_runs_the_same_vertical_slice() {
    let mock = MockTentacle::new().with_tool("numbers", r#"{"result":14}"#);
    let (tentacle_ep, _captured, _t_tx, _t_handle) = spawn_mock_tentacle(mock).await;
    let (llm_ep, _l_tx, _l_handle) = spawn_mock_llm(vec![plan_for("numbers"), "The answer is 14.".into()]).await;
    let (mind_ep, _queries, _m_tx, _m_handle) = spawn_mock_mind().await;
    let dir = temp_dir("cli");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_foundation_run"))
        .arg("--session-events-dir").arg(&dir)
        .arg("--mind-endpoint").arg(&mind_ep)
        .arg("--tentacle-endpoint").arg(&tentacle_ep)
        .arg("--reasoning-endpoint").arg(&llm_ep)
        .arg("--model").arg("mock")
        .arg("--input").arg("what is 7 + 7?")
        .env("ANAPHASE_TENTACLE_CALLER_KEY", common::tentacle_caller_key_value())
        .output()
        .expect("spawn foundation_run");
    assert!(output.status.success(), "stderr={}", String::from_utf8_lossy(&output.stderr));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("report json");
    assert_eq!(report["status"], "completed");
    assert_eq!(report["reply"], "The answer is 14.");
    let period_id = report["period_id"].as_str().unwrap();
    let journal_path = PathBuf::from(report["journal_path"].as_str().unwrap());
    assert!(journal_path.exists(), "journal file must exist");
    let rows = read_period(&dir, period_id).unwrap();
    assert!(rows.len() >= 8);
    let replay_journal = SessionJournal::open_replay(dir.clone(), period_id).unwrap();
    let replayed = Kernel::replay(&replay_journal, Arc::new(FixedClock(0))).unwrap();
    assert_eq!(replayed.state().status, JobStatus::Completed);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn tool_failure_is_named_and_replayable() {
    let mock = MockTentacle::new().with_failing_tool("numbers", "division by zero");
    let (tentacle_ep, _captured, _t_tx, _t_handle) = spawn_mock_tentacle(mock).await;
    let (llm_ep, _l_tx, _l_handle) = spawn_mock_llm(vec![plan_for("numbers"), "unused".into()]).await;
    let (mind_ep, _queries, _m_tx, _m_handle) = spawn_mock_mind().await;
    let dir = temp_dir("failure");
    let runtime = build_runtime(&mind_ep, &tentacle_ep, &llm_ep, dir.clone()).await;

    let report = runtime.run_task(TaskRequest { input: "failing task".into() }).await.unwrap();
    assert_eq!(report.status, JobStatus::Failed);
    assert_eq!(report.failure_reason.as_deref(), Some("tool_failed: numbers#0"));
    assert_eq!(report.reply, None);
    let replay_journal = SessionJournal::open_replay(dir.clone(), &report.period_id).unwrap();
    let replayed = Kernel::replay(&replay_journal, Arc::new(FixedClock(0))).unwrap();
    assert_eq!(replayed.state().status, JobStatus::Failed);
    let unmet_check = replayed.state().ledger.iter().any(|record| match record {
        LedgerRecord::Verdict { status: VerdictStatus::Unmet, check_reports, .. } => {
            check_reports.iter().any(|c| c.check == "exec_ok" && !c.passed)
        }
        _ => false,
    });
    assert!(unmet_check, "failed tool must leave an Unmet verdict with failed exec_ok check");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn high_risk_tool_is_blocked_before_tentacle() {
    let mock = MockTentacle::new().with_tool("bash", r#"{"should_not_run":true}"#);
    let (tentacle_ep, trace_ids, _t_tx, _t_handle) = spawn_mock_tentacle(mock).await;
    let (llm_ep, _l_tx, _l_handle) = spawn_mock_llm(vec![plan_for("bash"), "unused".into()]).await;
    let (mind_ep, _queries, _m_tx, _m_handle) = spawn_mock_mind().await;
    let dir = temp_dir("blocked");
    let runtime = build_runtime(&mind_ep, &tentacle_ep, &llm_ep, dir.clone()).await;

    let report = runtime.run_task(TaskRequest { input: "run a shell".into() }).await.unwrap();
    assert_eq!(report.status, JobStatus::Failed);
    assert!(report.failure_reason.as_deref().unwrap_or("").starts_with("blocked: capability-undeclared"));
    assert!(trace_ids.all().is_empty(), "blocked call must never reach Tentacle");
    let replay_journal = SessionJournal::open_replay(dir.clone(), &report.period_id).unwrap();
    let replayed = Kernel::replay(&replay_journal, Arc::new(FixedClock(0))).unwrap();
    assert_eq!(replayed.state().step("s0").unwrap().status, StepStatus::Blocked);
    assert!(replayed.state().ledger.iter().any(|r| matches!(r, LedgerRecord::Blocked { .. })));
    let _ = std::fs::remove_dir_all(dir);
}