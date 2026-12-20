//! **胶体必须可见**（2026-12-06，F2 = B+）：Mind 的浓度标记 `Colloidal` 要如实到达身体侧，
//! 并在状态行里**报数**；没标记的节点不得被算成胶体。
//!
//! 反样本：把 `colloid=` 计数去掉 / 精确串比改成 `contains("Colloid")`（会误吃 Dissolved）⇒ 红。

use anaphase::adapters::MemoryNode;
use anaphase::run_cycle::memory_status_line_with_time;

fn n(id: &str, c: &str) -> MemoryNode {
    MemoryNode { content: String::new(), concentration: c.into(), when: None, id: id.into(), tier: "L3".into(), activation: 1.0, phase: "liquid".into(), recessive: false, abstract_provenance: String::new() }
}

#[test]
fn the_status_line_counts_colloidal_memories() {
    let nodes = vec![n("a", "Colloidal"), n("b", "Dissolved"), n("c", "Colloidal")];
    let line = memory_status_line_with_time(&nodes, None);
    assert!(line.contains("colloid=2"), "必须报胶体条数：{line}");
    assert!(line.contains("nodes=3"), "总条数仍需在：{line}");
    let none = memory_status_line_with_time(&[n("d", "Dissolved")], None);
    assert!(none.contains("colloid=0"), "没有胶体就报 0，不省略：{none}");
}
