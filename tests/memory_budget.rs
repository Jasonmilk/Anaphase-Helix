//! **记忆折叠必须守住预算**（2026-12-06 实测：旧实现先拼后截，845/800，最后一条被腰斩）。
//!
//! 判据：折叠结果**字符数 ≤ 预算**；且被截断时给出折叠标记。
//! 反样本：改回"先拼再 take(budget)" ⇒ 第一条断言红。

use anaphase::adapters::MemoryNode;
use anaphase::run_cycle::fold_memory_nodes;

fn node(id: &str, body: &str) -> MemoryNode {
    MemoryNode { concentration: "Dissolved".into(),
        content: format!("node {id}: {body}"),  when: None, id: id.into(), tier: "L3".into(), activation: 1.0, phase: "liquid".into(), recessive: false }
}

#[test]
fn the_fold_never_exceeds_its_budget_and_says_when_it_stopped() {
    let nodes = vec![node("a", &"甲".repeat(60)), node("b", &"乙".repeat(60)), node("c", &"丙".repeat(60))];
    let folded = fold_memory_nodes(&nodes, 200);
    assert!(folded.chars().count() <= 200, "折叠后必须 ≤ 预算，实得 {}", folded.chars().count());
    assert!(folded.contains("folded: more memory available"), "截断必须出声：{folded}");
    // 装得下就不加标记、不截断
    let small = fold_memory_nodes(&nodes, 4000);
    assert!(!small.contains("folded:"), "没截断就不要写标记");
    assert!(small.contains("node c"), "预算够时必须装到最后一条");
}
