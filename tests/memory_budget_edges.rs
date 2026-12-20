//! **卸盲折叠后的边界样本**（G3-2 ④ · 2026-12-15）。
//!
//! anaphase 不再按字符预算截断，也不再丢半句；`budget` 仅剩「0 = 不注入」开关。
//! 预算与取舍归 Mind 的 `AssembleContext`；这里保留"单条过大"和"多节点"两个反样本，
//! 防止有人把 anaphase 的盲折叠偷偷加回来。

use anaphase::adapters::MemoryNode;
use anaphase::run_cycle::fold_memory_nodes;

fn node(id: &str, body: &str) -> MemoryNode {
    MemoryNode { concentration: "Dissolved".into(),
        content: body.into(),  when: None, id: id.into(), tier: "L3".into(), activation: 1.0, phase: "liquid".into(), recessive: false, abstract_provenance: String::new() }
}

#[test]
fn a_single_oversized_memory_is_carried_whole() {
    let long = "甲".repeat(900);
    let folded = fold_memory_nodes(&[node("a", &long)], 200);
    assert_eq!(folded, long, "单条 900 字在 200 预算下也必须整条带出");
    assert!(!folded.contains("folded:"), "anaphase 不再写折叠标记");
}

#[test]
fn whole_memories_are_all_kept_when_the_old_budget_would_have_dropped_one() {
    // 每条 = "第i条" + 55 个乙 = 58 字；旧实现在 200 预算下只装 3 条（184）；现在 4 条全保留。
    let nodes: Vec<_> = (0..4).map(|i| node(&format!("n{i}"), &format!("第{i}条{}", "乙".repeat(55)))).collect();
    let folded = fold_memory_nodes(&nodes, 200);
    assert!(folded.chars().count() > 200, "旧预算 200 不再裁 anaphase 的折叠结果");
    assert!(folded.contains("第0条") && folded.contains("第3条"), "四条都必须整条保留");
    assert!(!folded.contains("folded:"), "anaphase 不再写折叠标记");
}
