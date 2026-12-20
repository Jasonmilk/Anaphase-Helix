//! CI-144 transport layer for Anaphase (ADR-0017).
//!
//! Vendored protocol types (serde-compatible with Cellrix `cellrix-protocol`,
//! commit 21d13d4) + CIB/1.0 handshake + little-endian length-prefixed
//! MessagePack frames. This is the agent (server) side: the cockpit/client
//! (Cellrix `StdioTransport`) speaks the mirror contract.
//!
//! Event flow: handshake line -> `CIB/1.0 MSGPACK` -> Manifest (first frame)
//! -> Snapshot push loop (configurable cadence) + ActionRequest handling.
//!
//! Deterministic: clock is injected, projection is pure, no UUID.

pub mod server;

mod band;
use serde::{Deserialize, Serialize};
use std::time::Duration;

// ---------------------------------------------------------------------------
// Vendored protocol types (Cellrix cellrix-protocol @ 21d13d4, serde shapes
// must stay field-for-field identical for MessagePack interop).
// ---------------------------------------------------------------------------

/// Events an agent pushes to the cockpit over the transport.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum AgentEvent {
    /// Initial capability manifest (must be the first event after handshake).
    Manifest(CapabilityManifest),
    /// A full state snapshot for the UI to render.
    Snapshot(SemanticSnapshot),
    /// Periodic liveness signal.
    Heartbeat { epoch: u64 },
    /// An error that caused the event stream to terminate.
    StreamError(String),
    // v2 追加（与 Cellrix 上游逐字段含顺序一致；K18 守）
    RunStarted { thread_id: String, run_id: String },
    TextMessageStart { message_id: String, role: String },
    TextMessageContent { message_id: String, delta: String },
    TextMessageEnd { message_id: String },
    ToolCallStart { call_id: String, tool: String },
    ToolCallEnd { call_id: String, ok: bool },
    RunFinished { thread_id: String, run_id: String },
}

/// Agent capability declaration (CAP protocol manifest endpoint).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityManifest {
    pub agent_name: String,
    pub version: String,
    pub actions: Vec<Action>,
    pub layout_hints: Option<LayoutHints>,
}

/// A single triggerable action.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Action {
    pub id: String,
    pub label: String,
    pub security_class: SecurityClass,
    /// HITL approval window duration in milliseconds (present = lease enabled).
    pub lease_ms: Option<u64>,
    /// JSON Schema describing the parameter structure.
    pub parameters: serde_json::Value,
}

/// Security classification: normal vs critical (explicit human confirmation).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SecurityClass {
    Normal,
    Critical,
}

/// Layout hints (optional, higher priority than implicit heuristics).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutHints {
    pub preferred_panels: Vec<String>,
    pub grid: Option<GridDefinition>,
}

/// Explicit grid layout definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridDefinition {
    pub rows: Vec<GridSlot>,
}

/// Single layout slot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridSlot {
    pub id: String,
    pub constraint: SlotConstraint,
    // v1.1（2026-12-06）：横向再分；空 = 纯竖向（旧数据一字不改）
    #[serde(default)]
    pub columns: Vec<GridSlot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotConstraint {
    Percentage(f64),
    FixedLines(u16),
    Min(u16),
}

/// Agent's state projection (CAP protocol snapshot endpoint).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticSnapshot {
    pub epoch_time: u64,
    pub status: String,
    pub metrics: serde_json::Value,
    pub semantic_tree: Vec<SemanticNode>,
    pub active_focus: Option<String>,
    pub layout_overrides: Option<LayoutHints>,
    /// PFP-xCF14 physical fingerprint (4 bytes, optional, CI-144 family).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pfp: Option<[u8; 4]>,
    /// SAP-xCF14 security proof (28 bytes, optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sap: Option<[u8; 28]>,
    /// Bounded conversation projection supplied by the memory layer. The body
    /// carries it opaque and unchanged; the schema lives in cellrix-protocol,
    /// not in a second vendored conversation type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<serde_json::Value>,
}

/// A single node in the semantic tree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticNode {
    pub id: String,
    pub node_type: NodeType,
    pub label: String,
    pub content: serde_json::Value,
    pub slot_binding: Option<String>,
    pub focused: bool,
}

/// Node type (unknown types degrade safely).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NodeType {
    StateTree,
    TextPanel,
    ActionButton,
    ProgressBar,
    CodeDiff,
    Metrics,
    /// 标签条（2026-12-09）：`{"tags":[{label,state,meta,source}]}`。Cellrix 早已能画，
    /// 生产者侧此前发不出来——**扩展走预留区**：新增变体即可，旧消费者由 `Unknown` 兜底。
    TagStrip,
    /// Unknown node type (tolerant parse).
    #[serde(other)]
    Unknown,
}

/// Action request triggered by the user or the system (CAPABILITY-13 endpoint).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionRequest {
    pub action_id: String,
    pub parameters: serde_json::Value,
    /// View hash of the last rendered state (CIC13 verification).
    pub view_hash: Option<ViewHash>,
}

/// Result of an action execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionResponse {
    Success { message: String },
    Failure { error: String, recoverable: bool },
    Pending { poll_id: String },
}

/// View hash: cryptographic anchor of "what you see is what you sign".
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ViewHash(pub [u8; 32]);

// ---------------------------------------------------------------------------
// Handshake + framing (CIB/1.0, little-endian length prefix).
// ---------------------------------------------------------------------------

/// Client handshake header we accept.
const HANDSHAKE_HEADER: &str = "CIB/1.0";
/// Our chosen wire format response (matches Cellrix `WireFormat::MessagePack`).
const FORMAT_RESPONSE: &str = "CIB/1.0 MSGPACK\n";
/// Default heartbeat interval (BIND-19 prime-number anti-resonance, 19s).
pub const HEARTBEAT_INTERVAL_SECS: u64 = 19;

/// Encode a message as a length-prefixed MessagePack frame (LE u32 + payload).
pub fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, std::io::Error> {
    let payload = rmp_serde::to_vec_named(msg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Decode a length-prefixed MessagePack frame from a byte buffer.
/// Returns (frame, remaining_bytes) or an error on a truncated/invalid frame.
pub fn decode_frame<T: for<'de> Deserialize<'de>>(
    buf: &[u8],
) -> Result<(T, usize), std::io::Error> {
    if buf.len() < 4 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "frame header truncated",
        ));
    }
    let len = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    let total = 4 + len;
    if buf.len() < total {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "frame payload truncated",
        ));
    }
    let msg = rmp_serde::from_slice(&buf[4..total])
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    Ok((msg, total))
}

/// Perform the CIB/1.0 handshake as the agent: read the client's header line,
/// reply with our format line. Pure byte-level contract (ADR-0017 D2).
pub fn handshake_response(first_line: &str) -> Result<&'static str, String> {
    if first_line.trim_start().starts_with(HANDSHAKE_HEADER) {
        Ok(FORMAT_RESPONSE)
    } else {
        Err(format!(
            "invalid CI-144 handshake header: {:?}",
            first_line.trim()
        ))
    }
}

// ---------------------------------------------------------------------------
// Projection: AgentSnapshot (ADR-0010) -> SemanticSnapshot (CI-144 cockpit).
// ---------------------------------------------------------------------------

/// Project the agent's live snapshot into the cockpit semantic tree
/// (ADR-0017 D4). Pure: clock injected, no hidden state.
pub fn project_snapshot(
    snap: &crate::run_cycle::AgentSnapshot,
    clock_secs: u64,
) -> SemanticSnapshot {
    use crate::states::HelixState;

    /* ONE MAPPING, NOT TWO (Cellrix:ADR-0048 §340): the strings live in `config::mode_wire`, so the panel and this
     * envelope can never drift apart again. */
    let mode_str = crate::config::mode_wire(snap.mode);
    let state_str = match snap.state {
        HelixState::Perception => "Perception",
        HelixState::PreAssessment => "PreAssessment",
        HelixState::MemoryRetrieval => "MemoryRetrieval",
        HelixState::Reasoning => "Reasoning",
        HelixState::ReflexCheck => "ReflexCheck",
        HelixState::Execution => "Execution",
        HelixState::Reflection => "Reflection",
    };

    let (ecosystem_up, ecosystem_total) = {
        let list = snap.ecosystem.clone();
        let up = list.iter().filter(|g| g.status != crate::gloves::GloveStatus::Unavailable).count();
        (up, list.len())
    };
    let ledger_len = snap.ledger.len();
    let episode_step = snap.episode.as_ref().map(|e| e.step).unwrap_or(0);

    let ecosystem_nodes: Vec<SemanticNode> = snap
        .ecosystem
        .iter()
        .map(|g| SemanticNode {
            id: format!("ecosystem-{}", g.name),
            node_type: NodeType::Metrics,
            label: g.name.clone(),
            content: serde_json::json!({ "status": format!("{:?}", g.status), "tier": format!("{:?}", g.tier) }),
            slot_binding: Some("trajectory".into()),
            focused: false,
        })
        .collect();

    SemanticSnapshot {
        epoch_time: clock_secs,
        status: mode_str.to_string(),
        metrics: serde_json::json!({
            "ecosystem_up": ecosystem_up,
            "ecosystem_total": ecosystem_total,
            "ledger_entries": ledger_len,
            "episode_step": episode_step,
            // 派生量（不是新事实）：全绿时 = 0，用于"生态面板只在有降级时出现"。
            "ecosystem_down": ecosystem_total.saturating_sub(ecosystem_up),
        }),
        semantic_tree: vec![
            SemanticNode {
                id: "cognitive-loop".to_string(),
                node_type: NodeType::StateTree,
                label: "Cognitive Loop".to_string(),
                content: serde_json::json!(
                    "Perception -> PreAssessment -> MemoryRetrieval -> Reasoning -> ReflexCheck -> Execution -> Reflection"
                ),
                slot_binding: Some("sidebar".into()),
                focused: false,
            },
            band::gated_text("ledger", "账本", &format!("{ledger_len} 条记录"), "ledger_entries"),
            // 第三位 `when` 使用者：没有回合时这块没有意义（步骤号只对"正在进行的回合"有用）。
            band::gated_text("episode", "回合", &format!("第 {episode_step} 步"), "episode_step"),
            band::history_panel(),
            SemanticNode {
                id: "status".to_string(),
                node_type: NodeType::TextPanel,
                label: "Status".to_string(),
                content: serde_json::json!({
                    "mode": mode_str,
                    "state": state_str,
                    "episode_step": episode_step,
                    "ledger_entries": ledger_len, "context_budget": snap.context_budget.clone(),
                    "conversation_root": snap.conversation_root, "model_preference": snap.model_preference, "active_model": snap.active_model,
                }),
                slot_binding: Some("sidebar".into()),
                focused: false,
            },
            SemanticNode {
                id: "ecosystem".to_string(),
                node_type: NodeType::Metrics,
                label: "Ecosystem".to_string(),
                content: serde_json::json!({
                    "up": ecosystem_up,
                    "total": ecosystem_total,
                    // 第一个真实使用者（2026-12-09）：生态**全绿时这块是噪音**，
                    // 交给条件挡下；降级时自动回来。隐藏仍会被计数（`[nodes:hidden N]`）。
                    "when": { "field": "ecosystem_down", "op": ">", "value": 0 },
                }),
                slot_binding: Some("chat".into()),
                focused: false,
            },
            SemanticNode {
                id: "send_message".to_string(),
                node_type: NodeType::ActionButton,
                label: "Send message".to_string(),
                // needs_input: the cockpit UI opens a text input for this
                // action (declarative — the UI needs no manifest knowledge).
                content: serde_json::json!({
                    "action_id": "send_message",
                    "needs_input": true,
                    "placeholder": "message to Helix...",
                }),
                slot_binding: Some("chat".into()),
                focused: false,
            },
            /* 2026-12-09：`confirm-action` 已移除 —— 它声明的 `confirm_intent` **没有任何处理者**
             * （`main.rs` 的 match 只有 send_message / status），按下去必然失败。Q6 的裁决是
             * "确认门归事实层、展示层只渲染"，但事实层**没有"待确认数"这个事实**，
             * 于是这个按钮从上线起就是死的。**先删，等事实存在再声明**（代码是负债）。 */
            /* **`status-action` 已删**（2026-12-11 · 前端修正 F1/C）：状态已由状态栏回答，
             * 一个只有 "Click to execute" 的按钮占一整行是纯占位；要"看详细状态"应由**状态栏**
             * 提供入口（下一步：状态栏可聚焦展开），而不是列表里多一个按钮。 */
        ]
        .into_iter()
        // 过程带已撤：过程在消息块里；全量审计由证轨承担（同一事实不再第三份显示）。
        /* **生态读数进状态栏，不各占一格**（2026-12-11 · 前端修正 F1）：
         * 它们本来是 4 个 Metrics 节点绑定同一槽位，把底部整条拿走；而"哪些组件在"已经由
         * TUI 的状态栏（健康探针）显示 ⇒ 同一事实不再两处占位。 */
        .collect(),
        /* 2026-12-03（件丁·格 A）：`active_focus` 的**节点 id**契约：
         * 值域必须是当前语义树里的 id；`status-action` 已于 2026-12-11 删除，
         * 旧值会使 TUI 首帧的 `pending_chat` 分支误以为 agent 已声明焦点，
         * 从而不置 `input_action`（用户输入无反应）。**没有推荐焦点时写 None**，
         * 让 TUI 按既有首帧规则自动打开 `needs_input` 的聊天输入。 */
        active_focus: None,
        layout_overrides: None,
        pfp: None,
        sap: None,
        conversation: snap.conversation.clone(),
    }
}

/// Step 1 (2026-12-18): the UI's `sessions` node is a read-only view of
/// conversation roots. `conversation_ids` is parallel to `branches` so a
/// selection sends the stable root id (never an index). Empty id = new.
pub fn with_experiences(mut snap: SemanticSnapshot, rows: &[(String, String)]) -> SemanticSnapshot {
    if rows.is_empty() { return snap; }
    let mut branches = vec!["＋ 新会话".to_string()]; branches.extend(rows.iter().map(|(_, t)| t.clone())); let mut ids = vec![String::new()]; ids.extend(rows.iter().map(|(i, _)| i.clone()));
    snap.semantic_tree.push(SemanticNode { id: "sessions".into(), node_type: NodeType::StateTree, label: "经历".into(), content: serde_json::json!({"branches": branches, "conversation_ids": ids}), slot_binding: Some("sidebar".into()), focused: false });
    snap
}

pub use band::{collapse_band, gated_text, history_panel};

/// The default snapshot push cadence (configurable via config, ADR-0017 D3).
pub const SNAPSHOT_PUSH_INTERVAL: Duration = Duration::from_secs(1);

#[cfg(test)]
mod five_region_tests {
    /// agent 声明的五区必须真的传出去：断了它界面退回三带启发式，而没有判据会响。
    #[test]
    fn the_manifest_declares_five_regions() {
        let m = super::server::make_manifest();
        let g = m.layout_hints.as_ref().and_then(|h| h.grid.as_ref()).expect("必须声明 grid");
        let ids: Vec<String> = g.rows.iter().flat_map(|r| {
            std::iter::once(r.id.clone()).chain(r.columns.iter().map(|c| c.id.clone()))
        }).filter(|id| id != "middle").collect();
        assert_eq!(ids, vec!["sidebar", "conversation", "trajectory", "chat"]);
    }
}

/// 用**当前时刻**投影一份快照（HTTP `/v1/agent/snapshot` 的可选字段用）。
/// 放在这里是为了让"怎么投影"只有一处（ADR-0048 ONE MAPPING）。
pub fn projection_now(snap: &crate::run_cycle::AgentSnapshot) -> SemanticSnapshot {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    project_snapshot(snap, now)
}
