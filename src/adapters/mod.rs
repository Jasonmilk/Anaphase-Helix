pub mod mind; pub mod tentacle;
// New: Declare HTTP reasoning adapter module
pub mod http_reasoning;
// The door the production path was missing: an HTTP SecurityGate (see the module docs).
pub mod security_gate;
pub mod safety_audit;
pub mod usage;

use async_trait::async_trait;
use serde::{Serialize, Deserialize};
use std::sync::Arc;

// ---------- Memory Adapter ----------
/// One retrieved memory node with its provenance metadata (helix-mind:ADR-0033):
/// Mind's Node carries layer/activation/phase already — the adapter must not
/// discard them, or the cockpit cannot show what SA-Core actually chose.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemoryNode {
    /// The node's text (what gets folded into the prompt).
    pub content: String,
    /// Deterministic node id in Mind (for provenance display).
    pub id: String,
    /// 节点时间（wire 上已有）。**不进 prompt**，只由内置工具 `memory_when` 按需返回。
    pub when: Option<String>,
    /// Mind 的浓度标记（`dissolved`/`colloidal`）：**胶体是液态上的标记，不是独立枚举**
    /// （`helix-mind-core/src/graph.rs:112-117`）。这里透传只为"看得见"，不进 prompt。
    pub concentration: String,
    /// Layer label: "L0"|"L1"|"L2"|"L3" (Mind's own serialization).
    pub tier: String,
    /// Heat score (relevance) reported by retrieval.
    /// THIS CYCLE's SA-Core activation, from `activation_vector` (proto field 13).
    ///
    /// It used to carry Mind's persisted `heat` column, which is a field nothing
    /// ever writes: measured on the live store, `heat` was 0.5 for all 565 nodes
    /// with zero exceptions, so the panel's "energy" was a construction default
    /// rather than Helix's state (ADR-0042 T6). Named `activation`, not `heat`,
    /// because calling a per-cycle activation a heat would be a lie about what
    /// the number means.
    pub activation: f64,
    /// Phase state: "gas"|"liquid"|"crystal" (SA-Core phase semantics).
    pub phase: String,
    /// Recessive (隐性) flag — surfaced but never injected by default.
    pub recessive: bool, #[serde(default)] pub abstract_provenance: String,
}

/// What Mind **actually did**, and why — the part this side used to drop.
///
/// Mind *negotiates* the mode: the caller suggests, and Mind may override on impasse
/// depth, energy, and autonomy level, returning the effective mode plus its reason.
/// Both were on the wire all along (`HelixQueryResult` fields 1-2); this side simply
/// never copied them out of the response, so the ProveTrack could not say which mode a
/// loop ran in, nor tell the mode it *asked for* from the mode that *ran*.
///
/// `suggested_mode` is kept next to `effective_mode` on purpose: the interesting fact is
/// usually the **difference** between them. Keeping only the effective one would hide
/// that Mind overrode the body — which is the one thing this record exists to show
/// (VISION 原则 3: 意志优先于框架，Mind 决策、身体建议).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MindProvenance {
    /// What Anaphase asked for (its suggestion; Mind may ignore it).
    pub suggested_mode: String,
    /// What Mind ran.
    pub effective_mode: String,
    /// Mind's reason for the override. Empty = no negotiation happened.
    pub negotiation: String,
}

/// Mind 的 `AssembleContext` 结果（G3-2 · 四样形状 + 账）。
#[derive(Debug, Clone, Default)]
pub struct AssembledContext {
    pub stable_prefix: String, pub volatile_tail: String,
    pub budget_chars: u32, pub used_chars: u32, pub nodes_total: u32, pub nodes_kept: u32, pub nodes_dropped: u32,
    pub budget_full: bool, pub stripped_tail_lines: u32, pub stripped_ids: Vec<String>,
    /// Node ids dropped by the Mind assembly budget (exact, from `dropped[]`).
    pub dropped_ids: Vec<String>,
    pub snapshot_coord: String, pub rule_id: String,
    pub mind_llm_calls: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)] pub struct MemoryEdge { pub source_id: String, pub target_id: String, pub weight: f64, pub relation_type: String, pub is_soft: bool }

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QueryResult {
    pub nodes: Vec<MemoryNode>, pub impasse_level: u8, pub suggested_actions: Vec<String>,
    pub edges: Option<Vec<MemoryEdge>>, pub trace_id: Option<String>, pub latency_ms: Option<u64>, pub is_partial: Option<bool>, pub exhaustion_reason: Option<String>,
    /// `None` means **this adapter does not report provenance** (Noop, test doubles) —
    /// which is a different fact from "Mind reported no negotiation". Collapsing the two
    /// is the same defect as `security_gate: None` (B7) and `last_reflex_block: Option`.
    pub provenance: Option<MindProvenance>, pub retrieval_keywords: Option<Vec<String>>,
}

/// Read-only L2 claim projection injected into reasoning (helix-mind ADR-0046).
/// Not a memory node; not written back; default list is Citable only.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct L2ClaimBrief {
    pub claim_id: String, pub name: String, pub aliases: Vec<String>, pub formal_json: String,
    pub scope: Vec<String>, pub assumptions: Vec<String>, pub phase: String, pub use_class: String,
    pub supported: u32, pub total: u32, pub originators: Vec<String>, pub registrars: Vec<String>,
    pub content_cid: String,
}

/// Cognitive craft outcome (P10a, helix-mind:ADR-0031): the deterministic orchestration
/// synthesis from Mind's helix_craft. Injected into the Reasoning prompt as a
/// zero-token "think first" note.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CraftNote {
    /// Deterministic trace (craft#{job_id}), replayable.
    pub trace_id: String,
    /// Hegelian convergence synthesis (the orchestration result).
    pub synthesis: String,
    /// P10b (helix-mind:ADR-0031 D3) fills value_grade from Mind's deterministic assessor
    /// (helix-mind-api/src/layer3.rs:374 echoes `format!("{grade:?}")`, e.g.
    /// "Low"/"Medium"/"High"). Empty only when the adapter degrades (Noop).
    pub value_grade: String,
}

/// One due alarm handed to the waker (P10d, helix-mind:ADR-0032): the semantic action
/// Anaphase will execute (action → consolidate kind), plus the deterministic
/// claim handle used for the ack.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WakeupAlarm {
    pub job_id: String,
    pub action: String,
    pub due_at: String,
    pub mode: String,
    pub claim_id: String,
}

#[async_trait]
pub trait MemoryAdapter: Send + Sync {
    async fn query(&self, query: &str, include_recessive: bool) -> Result<QueryResult, String>;
    /// **G3-2 最后一跳**（2026-12-15）：Mind 侧结构化组装（`AssembleContext`，只读、零 LLM）。
    /// 默认不可用 ⇒ 调用方按"没有组装结果"降级（enhancement，不是依赖）。
    async fn assemble_context(&self, _query: &str, _job_id: &str, _budget_tier: i32, _stable_head: &str, _snapshot_coord: &str, _card: Option<&str>) -> Result<AssembledContext, String> {
        Err("assemble unavailable".to_string())
    }
    /// Write an episodic note and return the id Mind assigned to it.
    ///
    /// `parent_ids` are the Mind node ids this note DERIVES FROM (ADR-0043 T5b):
    /// the memories this cycle actually retrieved and reasoned over. Mind turns
    /// them into `derived_from` plus one edge per parent; an empty slice means no
    /// edges, which is the pre-ADR-0043 behaviour (tolerant degradation).
    ///
    /// The returned id is new: the old signature was `Result<(), String>` and threw
    /// away `RememberResponse.node_id`, so a writer could not reference what it had
    /// just written (ADR-0043 D3).
    async fn remember(&self, content: &str, parent_ids: &[String]) -> Result<String, String>;
    /// Explicit-layer write (L0-L3). Default = plain remember (protocol L3).
    /// Adapters that understand layers override; the trait stays minimal.
    async fn remember_node(&self, _content: &str, _node_type: i32, _parent_ids: &[String]) -> Result<String, String> {
        Err("layer-aware remember not supported".to_string())
    }
    /// 状态驱动钩子（P10b T2）：Amygdala PreAssessment 输出复杂度（1=简单/2=中等/3=复杂），
    /// adapter 据此调整 `suggested_mode`。默认实现为空操作（Noop 等忽略）。
    fn set_complexity(&self, _level: u8) {}
    /// P10a (helix-mind:ADR-0031): cognitive craft trigger — deterministic orchestration
    /// before the LLM reasoning step (zero tokens). Default = unavailable
    /// (Noop and other adapters ignore; GrpcMindAdapter implements). Callers
    /// degrade silently on Err: craft is an enhancement, never a dependency.
    async fn craft(&self, _query: &str, _job_id: &str) -> Result<CraftNote, String> {
        Err("craft unavailable".to_string())
    }
    /// P10d (helix-mind:ADR-0032): wake-up check — list due alarms from Mind's agenda
    /// (ana_wakeup). Default = unavailable (Noop ignores; GrpcMindAdapter
    /// implements). Callers degrade silently on Err: wake-up is an
    /// enhancement, never a dependency.
    async fn wakeup(&self, _jitter_minutes: u32) -> Result<Vec<WakeupAlarm>, String> {
        Err("wakeup unavailable".to_string())
    }
    /// P10d (helix-mind:ADR-0032): acknowledge a claimed alarm (ana_wakeup_ack).
    /// Default = unavailable; GrpcMindAdapter implements.
    async fn wakeup_ack(&self, _claim_id: &str, _status: &str) -> Result<(), String> {
        Err("wakeup_ack unavailable".to_string())
    }
    /// P10d (helix-mind:ADR-0032): run a Mind metabolism action (helix_consolidate).
    /// Default = unavailable; GrpcMindAdapter implements.
    async fn consolidate(&self, _kind: &str) -> Result<(), String> {
        Err("consolidate unavailable".to_string())
    }
    /// Lodestone tool (2026-12-17): one generic entry point for the model's
    /// `lodestone` builtin. The adapter owns only the transport; the Mind store
    /// owns validation, effects and the sign journal. Default = unavailable.
    async fn lodestone(&self, _args: &serde_json::Value) -> Result<serde_json::Value, String> { Err("lodestone unavailable".to_string()) }
    /// P4 (helix-mind:ADR-0046): read-only Citable L2 claims for this query.
    /// Default = unavailable; loop treats absence as no L2 injection, never as a claim.
    async fn l2_claims(&self, _query: &str) -> Result<Vec<L2ClaimBrief>, String> { Err("l2 claims unavailable".to_string()) }
    /// P5 (helix-mind:ADR-0046): deterministic, read-only algebraic derivation
    /// certificate check. Args are the JSON shape of L2VerifyDerivation; result
    /// is always a candidate (admitted=false), never a phase write.
    async fn verify_derivation(&self, _args: &serde_json::Value) -> Result<serde_json::Value, String> { Err("verify_derivation unavailable".to_string()) }

    /// 统一记忆搜索（白盒计划 P1）：一个调用，两个来源 lane。
    /// scope=both 默认；memory=只查 Mind 原始记忆；cards=只查主题卡。
    /// 结果不混分、不合并来源：memory_hits / card_hits 分开返回。
async fn memory_search(&self, args: &serde_json::Value) -> Result<serde_json::Value, String> { let mut queries: Vec<String> = args.get("queries").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default(); if queries.is_empty() { let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("").trim().to_string(); if !q.is_empty() { queries.push(q); } } queries.truncate(8); if queries.is_empty() { return Err("memory_search: need query or queries".to_string()); } let scope = args.get("scope").and_then(|v| v.as_str()).unwrap_or("both").to_ascii_lowercase(); let both = scope == "both" || scope == "all"; if !(both || scope == "memory" || scope == "cards") { return Err(format!("memory_search: unknown scope {scope} (use both|memory|cards)")); } let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(5).clamp(1, 20) as usize; let max_chars = args.get("max_chars").and_then(|v| v.as_u64()).unwrap_or(1200).clamp(80, 12000) as usize; let mut mem: Vec<(String, serde_json::Value)> = Vec::new(); let mut mem_error: Option<String> = None; if both || scope == "memory" { for q in &queries { match self.query(q, false).await { Ok(r) => for n in r.nodes { if !mem.iter().any(|(id, _)| id == &n.id) { let content: String = n.content.chars().take(max_chars).collect(); mem.push((n.id.clone(), serde_json::json!({"kind": "memory", "id": n.id, "snippet": content, "when": n.when, "tier": n.tier, "activation": n.activation, "concentration": n.concentration, "phase": n.phase, "recessive": n.recessive}))); } }, Err(e) => { mem_error = Some(e); break; } } } } let mem_total = mem.len(); mem.truncate(limit); let mut cards: Vec<serde_json::Value> = Vec::new(); let mut card_error: Option<String> = None; let mut card_used: u64 = 0; let mut card_truncated = false; if both || scope == "cards" { let mut a = serde_json::json!({"op": "recall", "queries": queries, "limit": limit, "max_chars": max_chars}); if let Some(c) = args.get("card").and_then(|v| v.as_str()) { if !c.is_empty() { a["card"] = serde_json::json!(c); } } match self.lodestone(&a).await { Ok(v) => { card_used = v.get("used_chars").and_then(|x| x.as_u64()).unwrap_or(0); card_truncated = v.get("truncated").and_then(|x| x.as_bool()).unwrap_or(false); if let Some(h) = v.get("hits").and_then(|x| x.as_array()) { cards = h.clone(); } } Err(e) => card_error = Some(e), } } let mem_hits: Vec<serde_json::Value> = mem.into_iter().map(|(_, v)| v).collect(); let both_failed = mem_error.is_some() && card_error.is_some(); let requested_failed = (scope == "memory" && mem_error.is_some()) || (scope == "cards" && card_error.is_some()); if both_failed && both || requested_failed { return Err(format!("memory_search failed: memory={:?} cards={:?}", mem_error, card_error)); } let mut errors = serde_json::Map::new(); if let Some(e) = mem_error { errors.insert("memory".to_string(), serde_json::json!(e)); } if let Some(e) = card_error { errors.insert("cards".to_string(), serde_json::json!(e)); } Ok(serde_json::json!({ "ok": true, "scope": scope, "queries": queries, "memory_hits": mem_hits, "memory_total": mem_total, "memory_omitted": mem_total.saturating_sub(limit), "card_hits": cards, "card_used_chars": card_used, "card_truncated": card_truncated, "errors": errors, "note": "memory and card lanes are separate; scores are not comparable. Default only snippets/index; read a lode explicitly before expanding." })) }
    /// Writer A (2026-12-17): append a completed turn's raw entries; Mind owns
    /// the conversation record. `turn_key` is the idempotency key. Returns the
    /// conversation's as_of_seq. Default = unavailable.
    /// Writer A: append + bounded tail; both default unavailable.
    async fn conversation_append(&self, _conversation_id: &str, _turn_key: &str, _entries: &[(String, String)], _card: Option<&str>) -> Result<u64, String> { Err("conversation append unavailable".to_string()) } async fn conversation_tail(&self, _conversation_id: &str, _limit: u32) -> Result<serde_json::Value, String> { Err("conversation tail unavailable".to_string()) } async fn conversation_card(&self, _conversation_id: &str) -> Result<Option<String>, String> { Err("conversation card unavailable".to_string()) }
}

pub struct NoopMemoryAdapter;

#[async_trait]
impl MemoryAdapter for NoopMemoryAdapter {
    async fn query(&self, _query: &str, _include_recessive: bool) -> Result<QueryResult, String> {
        Ok(QueryResult {
            nodes: vec![],
            impasse_level: 0,
            suggested_actions: vec![],
            // Noop has no provenance to report — which is NOT the same as
            // "Mind reported no negotiation".
            provenance: None, ..Default::default()
        })
    }
    async fn remember(&self, _content: &str, _parent_ids: &[String]) -> Result<String, String> {
        Ok(String::new())
    }
    async fn remember_node(&self, content: &str, node_type: i32, parent_ids: &[String]) -> Result<String, String> {
        if node_type == -1 || node_type == 3 {
            self.remember(content, parent_ids).await
        } else {
            Ok(String::new())
        }
    }
}

/// 解析记忆适配器（DNA 铁律 6：所有依赖必须有降级策略，fail-open）。
/// - `mind_endpoint` 为空/未配置 → `NoopMemoryAdapter`（离线模式）
/// - 非空但连接失败 → 记录降级事件，回退 `NoopMemoryAdapter`（不 panic）
/// - 非空且连接成功 → `GrpcMindAdapter`
pub async fn resolve_memory_adapter(config: &crate::config::AnaphaseConfig) -> Arc<dyn MemoryAdapter> {
    match config.mind_endpoint.as_deref() {
        Some(ep) if !ep.is_empty() => {
            match mind::GrpcMindAdapter::new(ep, config.mind.clone()).await {
                Ok(adapter) => Arc::new(adapter),
                Err(e) => {
                    tracing::warn!(
                        "mind degraded at resolve: endpoint={} err={}; fallback Noop (fail-open)",
                        ep,
                        e
                    );
                    Arc::new(NoopMemoryAdapter)
                }
            }
        }
        _ => Arc::new(NoopMemoryAdapter),
    }
}

// ---------- Reasoning Adapter ----------
/// One streaming slice of a reasoning round. `content` is the answer
/// surface (what the client types out); `thinking` is the model's private
/// deliberation (rendered as a collapsible disclosure, never injected into
/// judgement — the cycle always runs on the full content).
#[derive(Debug, Clone, Default)]
pub struct StreamDelta {
    pub content: String, pub thinking: String,
    /// Attempt boundary for a live transport: reset its answer/plan gate so a tool-plan attempt's
    /// JSON is not shown as answer text, while the next (post-tool) attempt can stream its answer.
    pub reset: bool,
}

// The reasoning adapter's data shapes live in `usage` (ADR-0038): the
// contracts stay here, the wire parsing lives with its own tests.
pub use usage::{UpstreamMeta, UsageSnapshot};

#[async_trait]
pub trait ReasoningAdapter: Send + Sync {
    /// Upstream response metadata of the last round trip (ADR-0036 + 0038).
    /// Default empty: only adapters that see the upstream response override
    /// this. Zero tokens — it is response metadata already on the wire, never
    /// a prompt cost.
    fn last_meta(&self) -> UpstreamMeta {
        UpstreamMeta::default()
    }

    /// The physical model that actually served the last round trip
    /// (ADR-0036): the routed fact, not the config's declared name.
    /// A derived view over `last_meta()` — the ADR-0036 contract is unchanged
    /// (ADR-0038 D8).
    fn last_model(&self) -> Option<String> { self.last_meta().model }
    /// New Turn boundary: clear prior served model before route/call.
    fn begin_turn(&self) {}
    /// Run one reasoning round trip. `trace_id` is the derived job id —
    /// carried to the gateway (x-tuck-trace) so the Tuck audit chain, the
    /// Anaphase body trace and the ledger share one join key (ProveTrack).
    /// `mode` is the COGNITIVE MODE (`auto` / `left_brain` / ...) — that is what
    /// the wire field always meant (`flowmodus.proto` says so), even while this
    /// parameter was named `model` and the caller passed `reasoning_mode` into
    /// it. The model is a separate fact and lives in the adapter, which is built
    /// from config (measured 2026-09-24: overloading the one field let two repos
    /// disagree without either erroring).
    async fn reason(&self, prompt: &str, mode: &str, trace_id: &str) -> Result<String, String>;

    /// Streaming variant: emits content/thinking deltas into `deltas` as they
    /// arrive and returns the full text (same contract as `reason`). Default
    /// = the buffered path (every adapter stays valid; only HTTP streams).
    /// The channel keeps the callback out of the async trait — no lifetime
    /// glue. `thinking` is a sink the streaming implementation appends the
    /// model's private reasoning to, so the period can persist it as an
    /// `assistant/think` event (ADR-0029) without re-parsing the stream.
    async fn reason_stream(
        &self,
        prompt: &str,
        model: &str,
        trace_id: &str,
        deltas: tokio::sync::mpsc::UnboundedSender<StreamDelta>,
        _thinking: &std::sync::Mutex<String>,
    ) -> Result<String, String> {
        let out = self.reason(prompt, model, trace_id).await?;
        let _ = deltas.send(StreamDelta {
            content: out.clone(),
            thinking: String::new(), ..Default::default()
        });
        Ok(out)
    }
}

pub struct NoopReasoningAdapter;

#[async_trait]
impl ReasoningAdapter for NoopReasoningAdapter {
    async fn reason(&self, _prompt: &str, _mode_label: &str, _trace_id: &str) -> Result<String, String> {
        Ok("No reasoning available".to_string())
    }
}

// ---------- Tool Adapter ----------
#[async_trait]
pub trait ToolAdapter: Send + Sync {
    async fn execute(&self, command: &str, args: &[String]) -> Result<String, String>;
    async fn perceive(&self, query: &str) -> Result<String, String>;
}

pub struct NoopToolAdapter;

#[async_trait]
impl ToolAdapter for NoopToolAdapter {
    async fn execute(&self, _command: &str, _args: &[String]) -> Result<String, String> {
        Ok("Tool execution unavailable".to_string())
    }
    async fn perceive(&self, _query: &str) -> Result<String, String> {
        Ok("Perception unavailable".to_string())
    }
}

// ---------- Safety Adapter ----------
#[async_trait]
pub trait SafetyAdapter: Send + Sync {
    async fn audit(&self, action: &str, content: &str) -> Result<bool, String>;
}

pub struct NoopSafetyAdapter;

#[async_trait]
impl SafetyAdapter for NoopSafetyAdapter {
    async fn audit(&self, _action: &str, _content: &str) -> Result<bool, String> {
        Ok(true)
    }
}

// ---------- UI Adapter ----------
#[async_trait]
pub trait UiAdapter: Send + Sync {
    async fn render(&self, state: &str) -> Result<(), String>;
    async fn get_input(&self) -> Result<String, String>;
}

pub struct NoopUiAdapter;

#[async_trait]
impl UiAdapter for NoopUiAdapter {
    async fn render(&self, _state: &str) -> Result<(), String> {
        Ok(())
    }
    async fn get_input(&self) -> Result<String, String> {
        Ok("No UI available".to_string())
    }
}

// ---------- Fear Adapter ----------
#[async_trait]
pub trait FearAdapter: Send + Sync {
    async fn predict_death(&self, context: &str) -> Result<f64, String>;
}

pub struct NoopFearAdapter;

#[async_trait]
impl FearAdapter for NoopFearAdapter {
    async fn predict_death(&self, _context: &str) -> Result<f64, String> {
        Ok(0.0)
    }
}
