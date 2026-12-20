//! **并列可预测**（2026-12-06 实测：top1−top3 差距最小 0.0 ⇒ 谁进榜等于任意）。
//!
//! 判据：同一批节点、同样激活 ⇒ **两次排序结果逐字相同**；激活不同 ⇒ 激活高的在前。
//! 反样本：去掉 tie-break（只按激活不稳排序）⇒ 第一条断言在并列样本上红。

use anaphase::adapters::MemoryNode;
use anaphase::run_cycle::AgentLoop;

fn n(id: &str, tier: &str, a: f64) -> MemoryNode {
    MemoryNode { concentration: "Dissolved".into(),
        content: String::new(),  when: None, id: id.into(), tier: tier.into(), activation: a, phase: "liquid".into(), recessive: false, abstract_provenance: String::new() }
}

#[test]
fn equal_activations_produce_a_stable_order() {
    // id 序与层级序**故意相反**（z 在 L1、a 在 L3）：这才分得清是哪条规则在起作用
    let nodes = vec![n("a", "L3", 0.5), n("z", "L1", 0.5), n("m", "L1", 0.5)];
    let one = AgentLoop::choice_detail(&nodes).to_string();
    let two = AgentLoop::choice_detail(&nodes).to_string();
    assert_eq!(one, two, "同输入两次必须同一榜（并列也要有确定的先后）");
    let top = AgentLoop::choice_detail(&nodes)["top"].clone();
    let ids: Vec<&str> = top.as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["m", "z", "a"], "并列时先层级（L1 前于 L3），同层再 id 字典序");

    let hi = vec![n("z", "L9", 0.9), n("y", "L1", 0.1)];
    let ids2: Vec<String> = AgentLoop::choice_detail(&hi)["top"].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(ids2[0], "z", "激活高的必须先出现");
}

/// **未知 tier 与四路并列**（YB 的两个开放位）：
/// ① tier 不是 `L<数字>` ⇒ 兜底成 9（排在已知层级之后），**不 panic**；
/// ② 并列超过 3 条 ⇒ `truncate(3)` 按 (层级, id) 取前三，**同一批输入结果稳定**。
#[test]
fn unknown_tiers_and_more_than_three_ties_are_both_defined() {
    let odd = vec![n("q", "ancient", 0.5), n("a", "L2", 0.5), n("b", "L0", 0.5), n("c", "L1", 0.5)];
    let ids: Vec<String> = AgentLoop::choice_detail(&odd)["top"]
        .as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(ids, vec!["b", "c", "a"], "L0<L1<L2 在前；未知 tier(q) 兜底排最后且被截掉");
    let again: Vec<String> = AgentLoop::choice_detail(&odd)["top"]
        .as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(ids, again, "四路并列被截到三条后，结果仍须稳定");
}
