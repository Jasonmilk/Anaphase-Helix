//! P10a T3 集成测试：Helix-Mind gRPC 记忆契约闭环
//!
//! 覆盖（mock Mind server，不依赖真实 Helix-Mind 二进制）：
//! 1. 正常闭环：HelixQuery → QueryResult 节点返回
//! 2. trace 透传：请求 traceparent 为 W3C 格式，响应 echo 一致
//! 3. budget_tier 传递：EnergyContext.budget_tier 按查询特征推导
//! 4. Mind 离线 fail-open：连接失败 → resolve 回退 Noop（不 panic）；server 下线 → query 返回 Err

use anaphase::adapters::mind::GrpcMindAdapter;
use anaphase::adapters::{
    resolve_memory_adapter, FearAdapter, MemoryAdapter, NoopFearAdapter, NoopMemoryAdapter,
    NoopReasoningAdapter, NoopSafetyAdapter, NoopToolAdapter, NoopUiAdapter, ReasoningAdapter,
    SafetyAdapter, ToolAdapter, UiAdapter,
};
use anaphase::run_cycle::AgentLoop;
use anaphase::config::AnaphaseConfig;
use anaphase::helix_mind_api::helix_mind_server::{HelixMind, HelixMindServer};
use anaphase::helix_mind_api::{
    AdvancedQueryRequest, AlarmDue, CognitiveMode, ForgetRequest, ForgetResponse,
    HelixConsolidateRequest, HelixConsolidateResult, HelixCraftRequest, HelixCraftResult,
    HelixQueryRequest, HelixQueryResult, Node, L2ClaimGetRequest, L2ClaimGetResult,
    L2ClaimListRequest, L2ClaimListResult, L2ClaimSummary, L2VerifyDerivationRequest, L2VerifyDerivationResult,
    QueryKeywordsRequest, QueryKeywordsResponse, QueryRequest, QueryResponse, ReloadGeneLockRequest, ReloadGeneLockResponse, RememberRequest,
    RememberResponse, SuggestedAction, SyncHumanViewRequest, SyncHumanViewResponse,
    TriggerReincarnationRequest, TriggerReincarnationResponse,
};
use anaphase::reflex::ReflexArc;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status};

/// 捕获所有进入 mock 的 HelixQueryRequest（用于断言 traceparent / budget_tier）。
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<HelixQueryRequest>>>);

#[derive(Default)]
struct MockMind {
    captured: Captured,
    /// P11b：mock Mind 返回的 suggested_actions（模拟 Mind 认知工艺产出的动作建议）
    suggested_actions: Vec<SuggestedAction>,
    /// P10d (helix-mind:ADR-0032)：ana_wakeup 返回的 due alarms（默认空；测试注入）。
    due_alarms: Vec<anaphase::helix_mind_api::AlarmDue>,
    /// P10d：ack 调用记录（claim_id, status）。
    acked: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>,
}

fn mock_node(content: &str) -> Node {
    Node {
        id: "n1".into(),
        node_type: "L3".into(),
        content_json: content.into(),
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

#[tonic::async_trait]
impl HelixMind for MockMind {
    async fn helix_query(
        &self,
        request: Request<HelixQueryRequest>,
    ) -> Result<Response<HelixQueryResult>, Status> {
        let req = request.into_inner();
        self.captured.0.lock().unwrap().push(req.clone());
        // **Deliberately overrides the body's suggestion.** An echoing mock would make
        // `suggested_mode == effective_mode` and could not tell a captured override from
        // a copied echo — which is the only thing this record exists to show
        // (VISION 原则 3: Mind 决策，身体建议). The test below asserts they DIFFER.
        let overridden = if req.suggested_mode == CognitiveMode::Imagination as i32 {
            CognitiveMode::Anchor as i32
        } else {
            CognitiveMode::Imagination as i32
        };
        let result = HelixQueryResult {
            effective_mode: overridden,
            mode_negotiation: "mock override: body suggested a cheaper mode".into(),
            nodes: vec![mock_node("test-node-content")],
            edges: vec![anaphase::helix_mind_api::Edge { source_id: "n1".into(), target_id: "n2".into(), weight: 0.75, relation_type: "Semantic".into(), is_soft: false }],
            trace_id: "mock-trace".into(),
            latency_ms: 1,
            tokens_consumed: 10,
            is_partial: false,
            exhaustion_reason: "".into(),
            impasse_level: 0,
            stages_attempted: 1,
            suggested_actions: self.suggested_actions.clone(),
            activation_vector: vec![],
            // 响应 echo 请求的 traceparent（Mind 只透传不生成）
            traceparent: req.traceparent.clone(),
        };
        Ok(Response::new(result))
    }

    async fn remember(
        &self,
        _request: Request<RememberRequest>,
    ) -> Result<Response<RememberResponse>, Status> {
        Ok(Response::new(RememberResponse {
            node_id: "m1".into(),
        }))
    }

    // 以下 RPC 不在 T3 覆盖范围，提供最小默认实现（不 panic）。
    async fn query(
        &self,
        _request: Request<QueryRequest>,
    ) -> Result<Response<QueryResponse>, Status> {
        Ok(Response::new(QueryResponse {
            nodes: vec![],
            edges: vec![],
            trace_id: "".into(),
            latency_ms: 0,
            is_partial: false,
            exhaustion_reason: "".into(),
            // Not exercised by this fixture; the HelixQuery mock below is the one the
            // provenance path runs through.
            effective_mode: CognitiveMode::Skilled as i32,
            mode_negotiation: "".into(),
            retrieval_keywords: vec![],
        }))
    }
    async fn advanced_query(
        &self,
        _request: Request<AdvancedQueryRequest>,
    ) -> Result<Response<QueryResponse>, Status> {
        Ok(Response::new(QueryResponse {
            nodes: vec![],
            edges: vec![],
            trace_id: "".into(),
            latency_ms: 0,
            is_partial: false,
            exhaustion_reason: "".into(),
            // Not exercised by this fixture; the HelixQuery mock below is the one the
            // provenance path runs through.
            effective_mode: CognitiveMode::Skilled as i32,
            mode_negotiation: "".into(),
            retrieval_keywords: vec![],
        }))
    }
    async fn forget(
        &self,
        _request: Request<ForgetRequest>,
    ) -> Result<Response<ForgetResponse>, Status> {
        Ok(Response::new(ForgetResponse { success: true }))
    }
    async fn query_keywords(
        &self,
        _request: Request<QueryKeywordsRequest>,
    ) -> Result<Response<QueryKeywordsResponse>, Status> {
        Ok(Response::new(QueryKeywordsResponse { keywords: vec!["test-keyword".into()] }))
    }
    async fn helix_consolidate(
        &self,
        _request: Request<HelixConsolidateRequest>,
    ) -> Result<Response<HelixConsolidateResult>, Status> {
        Ok(Response::new(HelixConsolidateResult {
            success: true,
            message: "mock".into(),
        }))
    }
    async fn ana_wakeup(
        &self,
        _request: Request<anaphase::helix_mind_api::AnaWakeupRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::AnaWakeupResult>, Status> {
        Ok(Response::new(anaphase::helix_mind_api::AnaWakeupResult {
            alarms: self.due_alarms.clone(),
            claimed: self.due_alarms.len() as u32,
        }))
    }

    async fn ana_wakeup_ack(
        &self,
        request: Request<anaphase::helix_mind_api::AnaWakeupAckRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::AnaWakeupAckResult>, Status> {
        let req = request.into_inner();
        self.acked.lock().unwrap().push((req.claim_id, req.status));
        Ok(Response::new(anaphase::helix_mind_api::AnaWakeupAckResult {
            success: true,
            message: "mock".into(),
        }))
    }

    async fn federated_dag_share(
        &self,
        _request: Request<anaphase::helix_mind_api::FederatedDagShareRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::FederatedDagShareResponse>, Status> {
        Ok(Response::new(
            anaphase::helix_mind_api::FederatedDagShareResponse { cid: "".into() },
        ))
    }
    async fn trigger_reincarnation(
        &self,
        _request: Request<TriggerReincarnationRequest>,
    ) -> Result<Response<TriggerReincarnationResponse>, Status> {
        Ok(Response::new(TriggerReincarnationResponse {
            new_generation: 1,
        }))
    }
    async fn reload_gene_lock(
        &self,
        _request: Request<ReloadGeneLockRequest>,
    ) -> Result<Response<ReloadGeneLockResponse>, Status> {
        Ok(Response::new(ReloadGeneLockResponse {
            l0_hash: "".into(),
            lineage_name: "".into(),
            core_principles: vec![],
        }))
    }
    async fn sync_human_view(
        &self,
        _request: Request<SyncHumanViewRequest>,
    ) -> Result<Response<SyncHumanViewResponse>, Status> {
        Ok(Response::new(SyncHumanViewResponse {
            success: true,
            conflicts: vec![],
        }))
    }
    // P10a (helix-mind:ADR-0031): deterministic craft stub — echo a fixed synthesis
    // so integration tests can assert the trigger path end to end.
    async fn helix_craft(
        &self,
        request: Request<HelixCraftRequest>,
    ) -> Result<Response<HelixCraftResult>, Status> {
        let req = request.into_inner();
        Ok(Response::new(HelixCraftResult {
            trace_id: format!("craft#{}", req.job_id),
            steps: vec![],
            synthesis: "mock-converged".into(),
            value_grade: "".into(),
            tokens_consumed: 0,
            traceparent: req.traceparent.clone(),
        }))
    }

    // The HelixMind service gained these two read-only RPCs on 2026-12-15
    // (G3-2). This mock predates them; stub them minimally so the test crate
    // still compiles. The tests here exercise the older query/craft path, not
    // assembly or arbitration.
    async fn assemble_context(
        &self,
        _request: Request<anaphase::helix_mind_api::AssembleContextRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::AssembleContextResult>, Status> {
        Ok(Response::new(
            anaphase::helix_mind_api::AssembleContextResult {
                stable_prefix: String::new(),
                volatile_tail: String::new(),
                budget_report: None,
                dropped: vec![],
                snapshot_coord: String::new(),
                rule_id: String::new(),
                traceparent: String::new(),
                mind_llm_calls: 0,
            },
        ))
    }

    async fn need_arbitration(
        &self,
        _request: Request<anaphase::helix_mind_api::ArbitrationRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::ArbitrationResult>, Status> {
        Ok(Response::new(
            anaphase::helix_mind_api::ArbitrationResult {
                decision: String::new(),
                rule_id: String::new(),
                snapshot_coord: String::new(),
                unresolved_reason: "mock: no decision".into(),
                traceparent: String::new(),
            },
        ))
    }

    // Lodestone tool contract (2026-12-17): deterministic mock values so the
    // adapter test can verify field mapping on all three RPCs.
    async fn lodestone_list(
        &self,
        _request: Request<anaphase::helix_mind_api::LodestoneListRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::LodestoneListResult>, Status> {
        Ok(Response::new(
            anaphase::helix_mind_api::LodestoneListResult { cards: vec!["sessions/test.md".into()] },
        ))
    }

    async fn lodestone_read(
        &self,
        request: Request<anaphase::helix_mind_api::LodestoneReadRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::LodestoneReadResult>, Status> {
        let req = request.into_inner();
        Ok(Response::new(
            anaphase::helix_mind_api::LodestoneReadResult {
                text: format!("mock {} {}", req.depth, req.card),
                diagnostics: vec!["mock diag".into()],
                slugs: vec!["slice-a".into()],
                handles: vec!["@r9".into()],
            },
        ))
    }

    async fn lodestone_apply(
        &self,
        request: Request<anaphase::helix_mind_api::LodestoneApplyRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::LodestoneApplyResult>, Status> {
        let req = request.into_inner();
        Ok(Response::new(
            anaphase::helix_mind_api::LodestoneApplyResult {
                ok: true,
                text: req.text,
                audit: format!("{}:{}:{}", req.card, req.op, req.slug),
                diagnostics: vec![],
                event_seq: 7,
                slug: req.slug.clone(),
                handle: "@r9".into(),
                accepted_revisions: 2,
            },
        ))
    }

    async fn conversation_append(
        &self,
        request: Request<anaphase::helix_mind_api::ConversationAppendRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::ConversationAppendResult>, Status> {
        let req = request.into_inner();
        let entries = req
            .entries
            .into_iter()
            .enumerate()
            .map(|(i, e)| anaphase::helix_mind_api::ConversationEntry {
                seq: i as u64 + 1,
                role: e.role,
                text: e.text,
            })
            .collect();
        Ok(Response::new(anaphase::helix_mind_api::ConversationAppendResult {
            as_of_seq: 2,
            entries,
        }))
    }

    async fn conversation_tail(
        &self,
        request: Request<anaphase::helix_mind_api::ConversationTailRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::ConversationTailResult>, Status> {
        let req = request.into_inner();
        Ok(Response::new(anaphase::helix_mind_api::ConversationTailResult {
            entries: vec![anaphase::helix_mind_api::ConversationEntry {
                seq: 2,
                role: "helix".into(),
                text: format!("mock tail {}", req.limit),
            }],
            as_of_seq: 2,
            has_more: true,
        }))
    }

    async fn conversation_card(
        &self,
        _request: Request<anaphase::helix_mind_api::ConversationCardRequest>,
    ) -> Result<Response<anaphase::helix_mind_api::ConversationCardResult>, Status> {
        Ok(Response::new(anaphase::helix_mind_api::ConversationCardResult {
            found: true,
            card: "sessions/abc.md".into(),
        }))
    }
    async fn l2_claim_list(&self, _request: Request<L2ClaimListRequest>) -> Result<Response<L2ClaimListResult>, Status> {
        Ok(Response::new(L2ClaimListResult { claims: vec![L2ClaimSummary {
            claim_id: "first_law".into(), version: 1, name: "热力学第一定律".into(),
            aliases: vec!["闭系能量守恒".into()], gloss: "闭系能量守恒".into(),
            formal_json: "{\"kind\":\"eq\"}".into(), scope: vec!["thermo".into()], assumptions: vec![],
            source_ids: vec!["src".into()], phase: "crystal".into(), use_class: "citable".into(),
            supported: 1, total: 1, originators: vec!["Jason".into()], registrars: vec!["Helix 7th Dash".into()],
            content_cid: "sha256:test".into(), language: "zh".into(), claim_kind: "law".into(),
        }], total: 1 }))
    }
    async fn l2_claim_get(&self, _request: Request<L2ClaimGetRequest>) -> Result<Response<L2ClaimGetResult>, Status> {
        Ok(Response::new(L2ClaimGetResult { found: false, claim: None }))
    }
    async fn l2_verify_derivation(&self, request: Request<L2VerifyDerivationRequest>) -> Result<Response<L2VerifyDerivationResult>, Status> {
        let req = request.into_inner();
        Ok(Response::new(L2VerifyDerivationResult {
            verdict: "green".into(), reason: String::new(), used_premise_indices: vec![0, 1],
            used_premises: req.premises.into_iter().take(2).collect(),
            target_claim_id: req.target_claim_id, target_slot_id: req.target_slot_id, target_version: 1,
            derivation_json: "{}".into(), admitted: false, proof_chain: "premise → target".into(), edge_candidate_json: "{}".into(),
        }))
    }
    async fn l2_admit_derivation(&self, _request: Request<anaphase::helix_mind_api::L2AdmitDerivationRequest>) -> Result<Response<anaphase::helix_mind_api::L2AdmitDerivationResult>, Status> {
        Ok(Response::new(anaphase::helix_mind_api::L2AdmitDerivationResult { admitted: false, reason: "mock".into(), target_phase: String::new() }))
    }
}

/// 在随机端口启动 mock Mind server，返回 (endpoint, captured, shutdown_tx, handle)。
/// 停机使用 `serve_with_incoming_shutdown` + oneshot，确保已接受连接也优雅关闭。
async fn spawn_mock_mind() -> (
    String,
    Captured,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Captured::default();
    let svc = HelixMindServer::new(MockMind {
        captured: captured.clone(),
        suggested_actions: vec![],
        due_alarms: vec![],
        acked: std::sync::Arc::new(std::sync::Mutex::new(vec![])),
    });
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(svc)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });
    (format!("http://{}", addr), captured, shutdown_tx, handle)
}

/// P11b：spawn 一个返回指定 suggested_actions 的 mock Mind（模拟 Mind 认知工艺产出的动作建议）
async fn spawn_mock_mind_with_actions(actions: Vec<SuggestedAction>) -> (
    String,
    Captured,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Captured::default();
    let svc = HelixMindServer::new(MockMind {
        captured: captured.clone(),
        suggested_actions: actions,
        due_alarms: vec![],
        acked: std::sync::Arc::new(std::sync::Mutex::new(vec![])),
    });
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(svc)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });
    (format!("http://{}", addr), captured, shutdown_tx, handle)
}

/// P10d (helix-mind:ADR-0032)：spawn 一个返回指定 due alarms 的 mock Mind，暴露 ack 记录句柄。
async fn spawn_mock_mind_with_alarms(alarms: Vec<AlarmDue>) -> (
    String,
    Captured,
    Arc<Mutex<Vec<(String, String)>>>,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Captured::default();
    let acked: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(vec![]));
    let svc = HelixMindServer::new(MockMind {
        captured: captured.clone(),
        suggested_actions: vec![],
        due_alarms: alarms,
        acked: acked.clone(),
    });
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(svc)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });
    (format!("http://{}", addr), captured, acked, shutdown_tx, handle)
}

#[tokio::test]
async fn normal_closed_loop_returns_nodes() {
    let (endpoint, _, _tx, _handle) = spawn_mock_mind().await;
    let adapter = GrpcMindAdapter::new(&endpoint, Default::default()).await.expect("adapter connect");
    let result = adapter
        .query("帮我查一下昨天的会议记录", false)
        .await
        .expect("query ok");
    assert_eq!(result.nodes.len(), 1);
    assert_eq!(result.nodes[0].content, "test-node-content");
    assert_eq!(result.nodes[0].tier, "L3");
    assert_eq!(result.nodes[0].phase, "liquid");
    assert_eq!(result.nodes[0].activation, 0.5);
    assert_eq!(result.nodes[0].id, "n1");
    assert_eq!(result.retrieval_keywords.as_deref(), Some(&["test-keyword".to_string()][..]), "Mind QueryKeywords RPC result is carried, not recomputed in Anaphase");
}

#[tokio::test]
async fn query_result_carries_mind_edges_and_trace_meta() {
    let (endpoint, _, _tx, _handle) = spawn_mock_mind().await;
    let adapter = GrpcMindAdapter::new(&endpoint, Default::default()).await.unwrap();
    let r = adapter.query("查询", false).await.unwrap();
    let edges = r.edges.as_ref().expect("edges reported by this adapter");
    assert_eq!(edges.len(), 1);
    assert_eq!((edges[0].source_id.as_str(), edges[0].target_id.as_str()), ("n1", "n2"));
    assert_eq!(edges[0].relation_type, "Semantic");
    assert!((edges[0].weight - 0.75).abs() < f64::EPSILON);
    assert_eq!(r.trace_id.as_deref(), Some("mock-trace"));
    assert_eq!(r.latency_ms, Some(1));
    assert_eq!(r.is_partial, Some(false));
}

#[tokio::test]
async fn trace_passthrough_is_w3c_and_echoed() {
    let (endpoint, captured, _tx, _handle) = spawn_mock_mind().await;
    let adapter = GrpcMindAdapter::new(&endpoint, Default::default()).await.unwrap();
    let _ = adapter.query("查询", false).await.unwrap();

    let reqs = captured.0.lock().unwrap();
    assert_eq!(reqs.len(), 1, "捕获到一次请求");
    let tp = &reqs[0].traceparent;
    let parts: Vec<&str> = tp.split('-').collect();
    assert_eq!(parts.len(), 4, "traceparent 4 段: {tp}");
    assert_eq!(parts[0], "00");
    assert_eq!(parts[1].len(), 32);
    assert_eq!(parts[2].len(), 16);
    assert_eq!(parts[3], "01");
    assert!(parts[1].chars().all(|c| c.is_ascii_hexdigit()));
}

#[tokio::test]
async fn budget_tier_propagates_with_query_complexity() {
    let (endpoint, captured, _tx, _handle) = spawn_mock_mind().await;
    let adapter = GrpcMindAdapter::new(&endpoint, Default::default()).await.unwrap();

    // 中等查询 → AUGMENTABLE (0)
    adapter.query("帮我查一下昨天的会议记录", false).await.unwrap();
    // 极简查询 → ENDOGENOUS (1)
    adapter.query("你好", false).await.unwrap();
    // 探索查询 → EXOGENOUS_REQUIRED (2)
    adapter.query("帮我研究一下这个课题", false).await.unwrap();

    let reqs = captured.0.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    let ec0 = reqs[0].energy_context.as_ref().expect("energy_context 存在");
    assert_eq!(ec0.budget_tier, 0, "中等查询 → AUGMENTABLE");
    assert!(ec0.system_load >= 0.0 && ec0.system_load <= 1.0, "system_load 真实感知");
    let ec1 = reqs[1].energy_context.as_ref().expect("energy_context 存在");
    assert_eq!(ec1.budget_tier, 1, "极简查询 → ENDOGENOUS");
    let ec2 = reqs[2].energy_context.as_ref().expect("energy_context 存在");
    assert_eq!(ec2.budget_tier, 2, "探索查询 → EXOGENOUS_REQUIRED（System 0 门控前置路由链路）");
}

#[tokio::test]
async fn mind_offline_resolve_falls_back_to_noop() {
    // 不可达端点（127.0.0.1:1 立即 refused）：resolve 必须回退 Noop，绝不 panic
    let cfg = AnaphaseConfig {
        mind_endpoint: Some("http://127.0.0.1:1".into()),
        ..Default::default()
    };
    let adapter = resolve_memory_adapter(&cfg).await;
    // Noop 返回空结果（fail-open），不抛错
    let result = adapter.query("anything", false).await.expect("fail-open 不报错");
    assert!(result.nodes.is_empty(), "Noop 降级返回空节点");
}

#[tokio::test]
async fn mind_offline_empty_endpoint_is_noop_not_panic() {
    // mind_endpoint 为空串 → Noop（不尝试连接、不 panic）
    let cfg = AnaphaseConfig {
        mind_endpoint: Some(String::new()),
        ..Default::default()
    };
    let adapter = resolve_memory_adapter(&cfg).await;
    let result = adapter.query("anything", false).await.expect("空端点 fail-open");
    assert!(result.nodes.is_empty());
}

#[tokio::test]
async fn grpc_adapter_connect_failure_returns_err() {
    // GrpcMindAdapter 连不可达端口 → 返回 Err（而非 panic）
    let result = GrpcMindAdapter::new("http://127.0.0.1:1", Default::default()).await;
    assert!(result.is_err(), "连接失败必须返回 Err 而非 panic");
}

#[tokio::test]
async fn suggested_mode_state_driven_overrides_length() {
    // P10b T2：set_complexity 状态驱动 suggested_mode（无视 query 长度），兜底保留
    let (endpoint, captured, _tx, _handle) = spawn_mock_mind().await;
    let adapter = GrpcMindAdapter::new(&endpoint, Default::default()).await.unwrap();

    // 状态=复杂(3)：短 query 也走 IMAGINATION(2)
    adapter.set_complexity(3);
    adapter.query("你好", false).await.unwrap();
    // 状态=简单(1)：长 query 也走 SKILLED(0)
    adapter.set_complexity(1);
    let long = "请深入分析这个复杂系统的架构与多维度权衡并给出完整方案建议与风险边界以及所有潜在的未知变量和未来可能的演进方向与备选路径";
    adapter.query(long, false).await.unwrap();

    let reqs = captured.0.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].suggested_mode, 2, "状态复杂 → IMAGINATION");
    assert_eq!(reqs[1].suggested_mode, 0, "状态简单 → SKILLED");
}

#[tokio::test]
async fn mind_offline_query_returns_err_after_server_down() {
    // server 上线 → adapter 连接成功 → 优雅停机（shutdown）→ query 必须返回 Err（fail-open 钩子），不 panic
    let (endpoint, _captured, shutdown_tx, handle) = spawn_mock_mind().await;
    let adapter = GrpcMindAdapter::new(&endpoint, Default::default()).await.unwrap();
    let _ = shutdown_tx.send(()); // 优雅停机：关闭 listener 与所有已接受连接
    let _ = handle.await;

    let result = adapter.query("查询", false).await;
    assert!(result.is_err(), "server 下线后 query 必须返回 Err（非 panic）");
}

/// P11b 验证闭环：mock Mind 返回 suggested_actions → 断言流转到 Execution。
/// 验证 Anaphase 侧单向编排链路（Mind 产出由真实 Mind 侧独立验证；mock 验证不阻塞）。
#[tokio::test]
async fn p11b_suggested_actions_flow_to_execution() {
    let actions = vec![SuggestedAction {
        action_type: "web_search".into(),
        parameters: "{}".into(),
        reason: "P11b mock：模拟 Mind 认知工艺产出动作建议".into(),
    }];
    let (endpoint, _captured, _tx, _handle) = spawn_mock_mind_with_actions(actions).await;
    let adapter = Arc::new(GrpcMindAdapter::new(&endpoint, Default::default()).await.unwrap());

    // 1) adapter 层：Mind 返回的 suggested_actions 被消费
    let result = adapter.query("帮我查一下最新研究", false).await.unwrap();
    assert_eq!(result.suggested_actions, vec!["web_search"], "suggested_actions 应从 Mind 响应消费");

    // 2) run_cycle 全流程：suggested_actions 注入 context → 流转到 Execution（HITL 闸就位）
    let reason: Arc<dyn ReasoningAdapter> = Arc::new(NoopReasoningAdapter);
    let tool: Arc<dyn ToolAdapter> = Arc::new(NoopToolAdapter);
    let safety: Arc<dyn SafetyAdapter> = Arc::new(NoopSafetyAdapter);
    let ui: Arc<dyn UiAdapter> = Arc::new(NoopUiAdapter);
    let fear: Arc<dyn FearAdapter> = Arc::new(NoopFearAdapter);
    let reflex = ReflexArc { safety_rules: vec![] };
    let mut agent = AgentLoop::new(adapter.clone(), reason, tool, safety, ui, fear, reflex);
    agent.run_cycle("帮我查一下最新研究").await.unwrap();
    assert_eq!(
        agent.context.suggested_actions,
        vec!["web_search"],
        "suggested_actions 应流转到 Execution（MemoryRetrieval → context）"
    );
}

/// O-4 T3 (ADR-0022): Drive mode never contacts Mind — zero runtime branch.
/// Drive is assembled with NoopMemoryAdapter, so even with a live Mind
/// endpoint reachable, the cognitive-craft trigger chain must stay silent.
#[tokio::test]
async fn drive_mode_never_contacts_mind() {
    let (endpoint, captured, _tx, _handle) = spawn_mock_mind().await;
    // Sanity: the mock is reachable (Partner path would hit it).
    let adapter = GrpcMindAdapter::new(&endpoint, Default::default())
        .await
        .unwrap();
    adapter.query("探测", false).await.unwrap();
    assert_eq!(captured.0.lock().unwrap().len(), 1, "mock reachable");

    // Drive mode: NoopMemoryAdapter assembled directly — zero runtime branch,
    // the mode gate is the assembly itself.
    let reason: Arc<dyn ReasoningAdapter> = Arc::new(NoopReasoningAdapter);
    let tool: Arc<dyn ToolAdapter> = Arc::new(NoopToolAdapter);
    let safety: Arc<dyn SafetyAdapter> = Arc::new(NoopSafetyAdapter);
    let ui: Arc<dyn UiAdapter> = Arc::new(NoopUiAdapter);
    let fear: Arc<dyn FearAdapter> = Arc::new(NoopFearAdapter);
    let reflex = ReflexArc { safety_rules: vec![] };
    let mut agent = AgentLoop::new(
        Arc::new(NoopMemoryAdapter),
        reason,
        tool,
        safety,
        ui,
        fear,
        reflex,
    );
    agent.run_cycle("帮我查一下最新研究").await.unwrap();

    assert_eq!(
        captured.0.lock().unwrap().len(),
        1,
        "Drive mode must never issue helix_query (count stays at sanity probe)"
    );
}

// ── P10a / P10d gRPC 级闭环（真实 GrpcMindAdapter → MockMind server）──

#[tokio::test]
async fn craft_via_grpc_returns_deterministic_synthesis() {
    let (addr, _captured, _tx, handle) = spawn_mock_mind().await;
    let adapter = GrpcMindAdapter::new(&addr, anaphase::config::MindConfig::default())
        .await
        .unwrap();

    let note = adapter.craft("评估风险", "job-1").await.unwrap();
    assert_eq!(note.trace_id, "craft#job-1", "deterministic trace");
    assert!(!note.synthesis.is_empty(), "synthesis from mock");
    handle.abort();
}

#[tokio::test]
async fn wakeup_via_grpc_lists_due_alarms_then_ack_done() {
    let (addr, _captured, acked, _tx, handle) = spawn_mock_mind_with_alarms(vec![AlarmDue {
        job_id: "job-alarm-1".into(),
        action: "hibernate".into(),
        due_at: "2026-09-06T08:00:00+00:00".into(),
        mode: "jittered".into(),
        claim_id: "claim#job-alarm-1".into(),
    }])
    .await;
    let adapter = GrpcMindAdapter::new(&addr, anaphase::config::MindConfig::default())
        .await
        .unwrap();

    let alarms = adapter.wakeup(60).await.unwrap();
    assert_eq!(alarms.len(), 1);
    assert_eq!(alarms[0].action, "hibernate");
    assert_eq!(alarms[0].claim_id, "claim#job-alarm-1");

    adapter.wakeup_ack(&alarms[0].claim_id, "done").await.unwrap();
    assert_eq!(
        acked.lock().unwrap().clone(),
        vec![("claim#job-alarm-1".to_string(), "done".to_string())],
        "ack reached the mock server"
    );
    handle.abort();
}

#[tokio::test]
async fn consolidate_via_grpc_runs_sleep_review_chain() {
    let (addr, _captured, _tx, handle) = spawn_mock_mind().await;
    let adapter = GrpcMindAdapter::new(&addr, anaphase::config::MindConfig::default())
        .await
        .unwrap();

    adapter.consolidate("hibernate").await.unwrap();
    handle.abort();
}

/// The mode Mind **actually ran**, and its reason, must reach Anaphase's own type.
///
/// Both rode the wire all along (`HelixQueryResult` fields 1-2) and were simply not
/// copied out of the response — so the ProveTrack could not say which mode a loop used.
/// The mock above **deliberately overrides** the body's suggestion, because an echoing
/// mock would make the two equal and could not tell a captured override from a copied
/// echo. The override is the only thing this record exists to show
/// (VISION 原则 3: Mind 决策，身体建议).
#[tokio::test]
async fn mind_mode_provenance_reaches_the_body() {
    let (endpoint, _captured, _tx, _handle) = spawn_mock_mind().await;
    let adapter = GrpcMindAdapter::new(&endpoint, Default::default()).await.unwrap();
    let result = adapter.query("查询", false).await.unwrap();

    let prov = result
        .provenance
        .expect("a gRPC Mind adapter must report provenance");
    assert!(!prov.effective_mode.is_empty(), "the effective mode must arrive");
    assert!(
        prov.negotiation.contains("override"),
        "the REASON must survive too, not just the mode: {:?}",
        prov.negotiation
    );
    assert_ne!(
        prov.suggested_mode, prov.effective_mode,
        "the mock overrides on purpose: equal values mean either the mock echoed or the \
         capture copied the wrong field"
    );
}

#[tokio::test]
async fn lodestone_adapter_maps_list_read_and_apply_to_three_rpcs() {
    let (endpoint, _captured, _tx, _handle) = spawn_mock_mind().await;
    let adapter = GrpcMindAdapter::new(&endpoint, Default::default()).await.unwrap();

    let listed = adapter.lodestone(&serde_json::json!({"op": "list"})).await.unwrap();
    assert_eq!(listed["ok"], true);
    assert_eq!(listed["cards"], serde_json::json!(["sessions/test.md"]));

    let read = adapter
        .lodestone(&serde_json::json!({"op": "read", "card": "sessions/test.md", "depth": "lode"}))
        .await
        .unwrap();
    assert_eq!(read["text"], "mock lode sessions/test.md");
    assert_eq!(read["ok"], true);
    assert_eq!(read["diagnostics"], serde_json::json!(["mock diag"]));
    assert_eq!(read["slugs"], serde_json::json!(["slice-a"]));
    assert_eq!(read["handles"], serde_json::json!(["@r9"]));

    let applied = adapter
        .lodestone(&serde_json::json!({
            "op": "self_sign", "card": "sessions/test.md", "slug": "片A",
            "signer": "helix", "reason": "r", "text": "body"
        }))
        .await
        .unwrap();
    assert_eq!(applied["audit"], "sessions/test.md:self_sign:片A");
    assert_eq!(applied["text"], "body");
    assert_eq!(applied["event_seq"], 7);
    assert_eq!(applied["slug"], "片A");
    assert_eq!(applied["handle"], "@r9");
    assert_eq!(applied["accepted_revisions"], 2);
    assert!(adapter.lodestone(&serde_json::json!({"op": "nope"})).await.is_err());
}

#[tokio::test]
async fn conversation_adapter_maps_append_and_tail() {
    let (endpoint, _captured, _tx, _handle) = spawn_mock_mind().await;
    let adapter = GrpcMindAdapter::new(&endpoint, Default::default()).await.unwrap();
    let seq = adapter
        .conversation_append(
            "run-abc-p1",
            "turn-1",
            &[("driver".to_string(), "hello".to_string()), ("helix".to_string(), "hi".to_string())],
            Some("sessions/abc.md"),
        )
        .await
        .unwrap();
    assert_eq!(seq, 2);
    let tail = adapter.conversation_tail("run-abc-p1", 50).await.unwrap();
    assert_eq!(tail["as_of_seq"], 2);
    assert_eq!(tail["has_more"], true);
    assert_eq!(tail["entries"][0]["role"], "helix");
    assert_eq!(tail["entries"][0]["text"], "mock tail 50");
    assert_eq!(adapter.conversation_card("run-abc-p1").await.unwrap().as_deref(), Some("sessions/abc.md"));
}


#[tokio::test]
async fn l2_claims_maps_grpc_citable_projection() {
    let (endpoint, _, _tx, _handle) = spawn_mock_mind().await;
    let adapter = GrpcMindAdapter::new(&endpoint, Default::default()).await.unwrap();
    let claims = adapter.l2_claims("热力学").await.unwrap();
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].claim_id, "first_law");
    assert_eq!(claims[0].name, "热力学第一定律");
    assert_eq!(claims[0].use_class, "citable");
    assert_eq!(claims[0].scope, vec!["thermo"]);
    assert_eq!(claims[0].originators, vec!["Jason"]);
}


#[tokio::test]
async fn verify_derivation_tool_maps_grpc_candidate_not_admitted() {
    let (endpoint, _, _tx, _handle) = spawn_mock_mind().await;
    let adapter = GrpcMindAdapter::new(&endpoint, Default::default()).await.unwrap();
    let out = adapter.verify_derivation(&serde_json::json!({
        "premises": [{"claim_id":"c1","version":"v1","slot_id":"s1"},{"claim_id":"c3","version":1,"slot_id":"s1"}],
        "target_claim_id":"target", "target_slot_id":"s1",
        "certificate": [{"kind":"num","value":"-1"},{"kind":"num","value":"1"}]
    })).await.unwrap();
    assert_eq!(out["verdict"], "green");
    assert_eq!(out["admitted"], false);
    assert_eq!(out["used_premise_indices"], serde_json::json!([0,1]));
    assert_eq!(out["used_premises"].as_array().unwrap().len(), 2);
    assert_eq!(out["proof_chain"], "premise → target");
}
