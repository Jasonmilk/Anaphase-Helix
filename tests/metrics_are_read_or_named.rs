//! **产出的每个 metrics 键必须有人读，或者被具名登记为"暂时没人读"**（2026-12-09）。
//!
//! 缺口形状：`ecosystem_up` / `ecosystem_total` / `ledger_entries` / `episode_step` 四个键
//! 一直在发，Cellrix 侧读方 **0** ⇒ "发了没人看" 与 "没发" 在读数上完全相同。
//!
//! 判据两向：
//!   ① 产出的键要么被某个节点的 `when.field` 读到，要么在 `UNREAD` 里**具名登记**；
//!   ② 登记过的键一旦被读到 ⇒ **红**（登记过期必须清掉，否则名单会撒謊）。

use anaphase::adapters::*;
use anaphase::ci144::project_snapshot;
use anaphase::reflex::ReflexArc;
use anaphase::run_cycle::AgentLoop;
use std::sync::Arc;

/// 暂时没人读的键：**每条都必须写明为什么**（无理由 ⇒ 视为未登记）。
const UNREAD: &[(&str, &str)] = &[
    ("ecosystem_up", "等 `when` 的第一个使用者（全绿/降级面板）——属 UX 裁决"),
    ("ecosystem_total", "同上"),
    ("ledger_entries", "等账本面板按需出现——需先决定'何时值得看'"),
    ("episode_step", "同上"),
];

fn agent() -> AgentLoop {
    let (memory, reason, tool, safety, ui, fear) = (
        Arc::new(NoopMemoryAdapter) as Arc<dyn MemoryAdapter>,
        Arc::new(NoopReasoningAdapter) as Arc<dyn ReasoningAdapter>,
        Arc::new(NoopToolAdapter) as Arc<dyn ToolAdapter>,
        Arc::new(NoopSafetyAdapter) as Arc<dyn SafetyAdapter>,
        Arc::new(NoopUiAdapter) as Arc<dyn UiAdapter>,
        Arc::new(NoopFearAdapter) as Arc<dyn FearAdapter>,
    );
    AgentLoop::new(memory, reason, tool, safety, ui, fear, ReflexArc { safety_rules: vec![] })
}

#[test]
fn every_produced_metric_is_either_read_or_named_as_unread() {
    let snap = project_snapshot(&agent().capture(), 1700000000);
    let produced: Vec<String> = snap
        .metrics
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    assert!(!produced.is_empty(), "快照必须带 metrics，否则这条判据什么都没查");

    // 谁在读：节点的 `when.field`
    let read: Vec<String> = snap
        .semantic_tree
        .iter()
        .filter_map(|n| n.content.get("when").and_then(|w| w.get("field")).and_then(|f| f.as_str()))
        .map(str::to_string)
        .collect();

    for key in &produced {
        let is_read = read.iter().any(|f| f == key);
        let named = UNREAD.iter().any(|(k, _)| k == key);
        assert!(
            is_read || named,
            "metrics 键 `{key}` 既没人读、也没登记为未读 —— 发了没人看与没发同读数"
        );
        assert!(
            !(is_read && named),
            "`{key}` 已被读到，却还留在未读登记里 —— 登记过期会撒谎"
        );
    }
}
