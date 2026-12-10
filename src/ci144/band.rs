//! 过程带的**规模策略**（2026-12-09，owner 的"克制"裁决）。
//!
//! 为什么削在生产端：过程带的项数由生产者决定；展示层折叠只是把已经发出去的行藏起来，
//! 而按需原则要削的是**发送量**。原文不进快照但**不消失**——会话事件按 `period_id` 可取，
//! 判据因此可以说"折叠前后数据等价"。

use super::{NodeType, SemanticNode};

/// 默认最多显示几项。
pub const TRAJECTORY_MAX_NODES: usize = 4;

/// 超上限就收成**一个**节点：`label` 带条数，`content` 带**全部**名字
/// —— 隐性化不等于删除，被藏起来的项仍在同一份数据里。
pub fn collapse_band(nodes: Vec<SemanticNode>, max: usize) -> Vec<SemanticNode> {
    if nodes.len() <= max {
        return nodes;
    }
    let items: Vec<String> = nodes.iter().map(|n| n.label.clone()).collect();
    let label = format!("{} 项 · 收 {} 项", items.len(), items.len() - max);
    vec![SemanticNode {
        id: "band-summary".to_string(),
        node_type: NodeType::TextPanel,
        label,
        content: serde_json::json!({ "items": items, "shown": max }),
        slot_binding: Some("trajectory".into()),
        focused: false,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str) -> SemanticNode {
        SemanticNode {
            id: format!("ecosystem-{name}"),
            node_type: NodeType::Metrics,
            label: name.to_string(),
            content: serde_json::json!({}),
            slot_binding: Some("trajectory".into()),
            focused: false,
        }
    }

    /// 判据两向：**未超上限 ⇒ 原样**（不多此一举）；**超上限 ⇒ 一个节点，条数与名字都在**。
    #[test]
    fn the_band_collapses_only_past_the_limit_and_keeps_every_name() {
        let three = vec![node("a"), node("b"), node("c")];
        assert_eq!(collapse_band(three.clone(), 4).len(), 3, "未超上限 ⇒ 什么都不做");

        let six: Vec<SemanticNode> = ["a", "b", "c", "d", "e", "f"].iter().map(|n| node(n)).collect();
        let out = collapse_band(six, 4);
        assert_eq!(out.len(), 1, "超上限 ⇒ 收成一个节点");
        assert!(out[0].label.contains("6 项") && out[0].label.contains("收 2 项"), "条数必须可见");
        let items = out[0].content.get("items").and_then(|v| v.as_array()).expect("全部名字必须留在数据里");
        assert_eq!(items.len(), 6, "隐性化 ≠ 删除：6 个名字一个不少");
    }
}
