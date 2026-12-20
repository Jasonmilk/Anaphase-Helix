//! 收尾帧摘要：**工具结果必须带上（名称/成败/耗时），且不带参数与正文**。
//! 反样本：把 `tools` 去掉 / 塞进 `outcome` 全文 ⇒ 红。

use anaphase::adapters::MemoryNode;
use anaphase::contract::Expect;
use anaphase::evidence::EvidenceRecord;
use anaphase::run_cycle::memory_summary;

fn ev(tool: &str, ok: bool, ms: u64, data: &str) -> EvidenceRecord {
    EvidenceRecord::new("job#0", 0, tool, Expect::Ok, ok, data, ms)
}

fn node(c: &str) -> MemoryNode {
    MemoryNode { content: "x".into(), concentration: c.into(), when: Some("2026-12-06T03:00:00Z".into()), id: "n1".into(), tier: "L3".into(), activation: 1.0, phase: "liquid".into(), recessive: false, abstract_provenance: String::new() }
}

#[test]
fn the_summary_carries_tool_outcomes_but_not_their_bodies() {
    let s = memory_summary(&[node("Colloidal")], &[ev("calc", true, 12, "SECRET-OUTPUT")]);
    let v: serde_json::Value = serde_json::from_str(&s).unwrap();
    assert_eq!(v["tools"][0]["tool"], serde_json::json!("calc"));
    assert_eq!(v["tools"][0]["ok"], serde_json::json!(true));
    assert_eq!(v["tools"][0]["ms"], serde_json::json!(12));
    assert_eq!(v["tools"][0]["source"], serde_json::json!("tentacle"), "外部工具标 tentacle");
    let b = memory_summary(&[], &[ev("memory_when", true, 0, "{}")]);
    let bv: serde_json::Value = serde_json::from_str(&b).unwrap();
    assert_eq!(bv["tools"][0]["source"], serde_json::json!("builtin"), "内置工具标 builtin");
    assert_eq!(v["colloid"], serde_json::json!(1), "胶体条数要报");
    assert!(!s.contains("SECRET-OUTPUT"), "工具输出正文**不得**进摘要：{s}");

    let empty = memory_summary(&[], &[]);
    let e: serde_json::Value = serde_json::from_str(&empty).unwrap();
    assert_eq!(e["tools"].as_array().map(|a| a.len()), Some(0), "没有调用就给空数组，不省略");
}
