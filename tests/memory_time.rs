//! **记忆要带时间**（2026-12-06）：折叠进 prompt 的每条记忆前缀 Mind 的 `created_at`。
//!
//! 起因是实测：用户追问"我最喜欢的数字是多少？如果知道，告诉我什么时候知道的，精确到秒"，
//! 模型答"我的记忆存的是内容不是时间戳" —— 而 Mind 的节点**本来就有** `created_at`。
//! 反样本：把前缀去掉 ⇒ 本文件必红。

use anaphase::adapters::MemoryNode;

fn node(when: Option<&str>, text: &str) -> MemoryNode {
    MemoryNode {
        content: text.to_string(),
        when: when.map(str::to_string),
        id: "n".into(),
        tier: "L3".into(),
        activation: 1.0,
        phase: "liquid".into(),
        recessive: false,
    }
}

#[test]
fn folded_memory_carries_the_time_it_happened() {
    let folded = anaphase::run_cycle::fold_memory_nodes(
        &[node(Some("2026-12-06T03:47:12+00:00"), "User said: 我最喜欢的数字是 77")],
        800,
    );
    assert!(folded.contains("[2026-12-06T03:47:12+00:00]"), "记忆必须带发生时间：{folded}");
    assert!(!folded.starts_with("[None]"), "没有时间就**不要编**：{folded}");
    let no_time = anaphase::run_cycle::fold_memory_nodes(&[node(None, "x")], 800);
    assert_eq!(no_time, "x");
}
