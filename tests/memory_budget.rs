//! **记忆折叠不再在 anaphase 里按字符预算截断**（G3-2 ④ · 2026-12-15）。
//!
//! 预算与取舍归 Mind 的 `AssembleContext`（`budget_report` / `dropped[]`）。
//! 这里只保留「budget == 0 ⇒ 不注入」这条开关；非零 budget 不再裁字、不再写折叠标记。
//! 反样本：恢复旧的 `take(budget)` 截断 ⇒ 本条红。

use anaphase::adapters::MemoryNode;
use anaphase::run_cycle::fold_memory_nodes;

fn node(id: &str, body: &str) -> MemoryNode {
    MemoryNode { concentration: "Dissolved".into(),
        content: format!("node {id}: {body}"),  when: None, id: id.into(), tier: "L3".into(), activation: 1.0, phase: "liquid".into(), recessive: false, abstract_provenance: String::new() }
}

#[test]
fn a_nonzero_budget_no_longer_truncates_and_zero_still_switches_it_off() {
    let nodes = vec![node("a", &"甲".repeat(60)), node("b", &"乙".repeat(60)), node("c", &"丙".repeat(60))];
    let folded = fold_memory_nodes(&nodes, 200);
    assert!(folded.chars().count() > 200, "非零预算不再由 anaphase 截断：{}", folded.chars().count());
    assert!(folded.contains("node a") && folded.contains("node c"), "所有节点都应保留：{folded}");
    assert!(!folded.contains("folded:"), "anaphase 不再写折叠标记：{folded}");
    let ample = fold_memory_nodes(&nodes, 4000);
    assert_eq!(ample, folded, "非零预算不改变折叠结果（选择权在 Mind）");
    assert_eq!(fold_memory_nodes(&nodes, 0), "", "budget == 0 仍是不注入开关");
}
