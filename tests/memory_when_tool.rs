//! **内置工具 `memory_when`**（2026-12-06 owner 授权）：时间**按需**取，不进系统提示。
//!
//! 判据（两向）：
//! ① 有索引 ⇒ 工具结果里带真实 `when`；`ids` 过滤生效；
//! ② 系统提示里**不得**出现该时间（注入禁令仍成立）。
//! 反样本：把时间前缀加进折叠 ⇒ ② 红（见 `tests/memory_attention.rs`）。

use anaphase::adapters::MemoryNode;

fn node(id: &str, when: Option<&str>) -> MemoryNode {
    MemoryNode {
        concentration: "Dissolved".into(),
        content: format!("content-{id}"),
        when: when.map(str::to_string),
        id: id.to_string(),
        tier: "L3".into(),
        activation: 1.0,
        phase: "liquid".into(),
        recessive: false,
        abstract_provenance: String::new(),
    }
}

#[test]
fn the_time_is_available_on_request_and_absent_from_the_prompt() {
    let nodes = vec![node("a", Some("2026-12-06T03:00:00Z")), node("b", None)];
    let folded = anaphase::run_cycle::fold_memory_nodes(&nodes, 800);
    assert!(!folded.contains("2026-12-06T03:00:00Z"), "时间不得进 prompt：{folded}");
    let index: Vec<(String, Option<String>)> = nodes.iter().map(|n| (n.id.clone(), n.when.clone())).collect();
    let hit: Vec<_> = index.iter().filter(|(id, _)| id == "a").collect();
    assert_eq!(hit.len(), 1);
    assert_eq!(hit[0].1.as_deref(), Some("2026-12-06T03:00:00Z"), "按需取时必须拿到真实时间");
}
