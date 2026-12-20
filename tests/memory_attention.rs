//! **记忆常驻上下文里不带时间戳**（2026-12-06 政策判据）。
//!
//! 起因：owner 判"日常对话每条都带时间戳会分散注意力"。事实层的 `created_at` 仍在 Mind；
//! 需要"何时"时**按需取**（工具调用，见 DEBT/todo），而不是常驻注入。
//!
//! 反样本：把时间前缀加回折叠 ⇒ 本文件必红。

use anaphase::adapters::MemoryNode;

fn node(text: &str) -> MemoryNode {
    MemoryNode {
        concentration: "Dissolved".into(),
        when: None,
        content: text.to_string(),
        id: "n-1".into(),
        tier: "L3".into(),
        activation: 1.0,
        phase: "liquid".into(),
        recessive: false,
        abstract_provenance: String::new(),
    }
}

#[test]
fn folded_memory_carries_no_timestamp() {
    let folded = anaphase::run_cycle::fold_memory_nodes(&[node("User said: 77")], 800);
    assert_eq!(folded, "User said: 77", "折叠必须原样，不带时间前缀");
    assert!(!folded.contains("T11:"), "不得出现 ISO 时间：{folded}");
    assert!(!folded.starts_with('['), "不得出现方括号时间前缀：{folded}");
}
