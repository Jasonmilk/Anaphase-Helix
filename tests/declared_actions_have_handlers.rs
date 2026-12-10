//! **快照里声明的按钮必须有落点**（2026-12-09）。
//!
//! 实测缺陷：`confirm-action` 声明 `confirm_intent`，而 `main.rs` 的动作 match 只有
//! `send_message` 与 `status` ⇒ 那个按钮从上线起按下去必然失败（"有门没上工"的展示层版本）。
//!
//! 判据：快照里出现的每个 `action_id` 必须在**已处理清单**里。
//! 反样本：再声明一个没处理的动作 ⇒ 红。

use anaphase::ci144::project_snapshot;
use anaphase::adapters::*;
use anaphase::run_cycle::AgentLoop;
use std::sync::Arc;

/// 已处理的动作（与 `main.rs` 的 match 一一对应；新增处理者时同步这里）。
const HANDLED: &[&str] = &["send_message", "status"];

#[test]
fn every_declared_action_has_a_handler() {
    // 与 ci144_transport 的 make_agent 同构：无副作用适配器，只为拿一份真快照。
    let (memory, reason, tool, safety, ui, fear) = (
        Arc::new(NoopMemoryAdapter) as Arc<dyn MemoryAdapter>,
        Arc::new(NoopReasoningAdapter) as Arc<dyn ReasoningAdapter>,
        Arc::new(NoopToolAdapter) as Arc<dyn ToolAdapter>,
        Arc::new(NoopSafetyAdapter) as Arc<dyn SafetyAdapter>,
        Arc::new(NoopUiAdapter) as Arc<dyn UiAdapter>,
        Arc::new(NoopFearAdapter) as Arc<dyn FearAdapter>,
    );
    let agent = AgentLoop::new(
        memory, reason, tool, safety, ui, fear,
        anaphase::reflex::ReflexArc { safety_rules: vec![] },
    );
    let snap = project_snapshot(&agent.capture(), 1700000000);
    let declared: Vec<String> = snap
        .semantic_tree
        .iter()
        .filter_map(|n| n.content.get("action_id").and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    let orphans: Vec<&String> = declared.iter().filter(|id| !HANDLED.contains(&id.as_str())).collect();
    assert!(orphans.is_empty(), "这些按钮没有处理者：{orphans:?}");
}
