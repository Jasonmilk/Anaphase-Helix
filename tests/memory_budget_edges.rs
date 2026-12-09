//! **预算的边界样本**（2026-12-06，按 YB 的追问补）：多节点装包 ≠ 单条过大。
//!
//! 事实：多节点时"装不下就整条不装"（不扔半句）；**单条本身超预算时仍会截断**（截到 room）。
//! 所以正确表述是"多节点不扔半句；单条过大仍截断，且标记计入预算"，不是"都不扔半句"。

use anaphase::adapters::MemoryNode;
use anaphase::run_cycle::fold_memory_nodes;

fn node(id: &str, body: &str) -> MemoryNode {
    MemoryNode { concentration: "Dissolved".into(),
        content: body.into(),  when: None, id: id.into(), tier: "L3".into(), activation: 1.0, phase: "liquid".into(), recessive: false }
}

#[test]
fn a_single_oversized_memory_is_trimmed_not_dropped() {
    let long = "甲".repeat(900);
    let folded = fold_memory_nodes(&[node("a", &long)], 200);
    assert!(folded.chars().count() <= 200, "单条过大也必须 ≤ 预算（含标记）：{}", folded.chars().count());
    assert!(folded.contains("folded:"), "被裁剪必须出声");
    assert!(folded.starts_with('甲'), "必须给出前缀，不能一条都没有");
}

#[test]
fn whole_memories_are_kept_so_no_sentence_is_cut() {
    // 每条 = "第i条" + 55 个乙 = 58 字；4 条 + 3 个分隔(5) = 247 > 200 ⇒ 只能装 3 条（184）
    let nodes: Vec<_> = (0..4).map(|i| node(&format!("n{i}"), &format!("第{i}条{}", "乙".repeat(55)))).collect();
    let folded = fold_memory_nodes(&nodes, 200);
    assert!(folded.chars().count() <= 200, "多节点也必须 ≤ 预算");
    assert!(folded.contains("第2条"), "前三条必须都在（整条保留）");
    assert!(!folded.contains("第3条"), "装不下的一条**整条不装**，不出现半句");
    assert!(folded.contains("folded:"), "少装了必须出声");
}
