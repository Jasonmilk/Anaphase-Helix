//! 过程带的**规模策略**（2026-12-09，owner 的"克制"裁决）。
//!
//! 为什么削在生产端：过程带的项数由生产者决定；展示层折叠只是把已经发出去的行藏起来，
//! 而按需原则要削的是**发送量**。原文不进快照但**不消失**——会话事件按 `period_id` 可取，
//! 判据因此可以说"折叠前后数据等价"。

use super::{NodeType, SemanticNode};

/// 默认最多显示几项。
pub const TRAJECTORY_MAX_NODES: usize = 4;

/// 超上限就收成**一个** TagStrip：标签即项，`state` 沿用原始状态串。
/// "收起"因此不是隐藏——全部项都在一行里，**不需要展开动作、不需要 UI 状态**。
pub fn collapse_band(nodes: Vec<SemanticNode>, max: usize) -> Vec<SemanticNode> {
    if nodes.len() <= max {
        return nodes;
    }
    let tags: Vec<serde_json::Value> = nodes
        .iter()
        .map(|n| {
            let raw = n.content.get("status").and_then(|v| v.as_str()).unwrap_or("");
            let state = match raw {
                "Up" => "ok",
                "Unavailable" => "fail",
                "" => "unknown",
                _ => "running",
            };
            serde_json::json!({ "label": n.label, "state": state, "meta": raw, "source": "band" })
        })
        .collect();
    vec![SemanticNode {
        id: "band-summary".to_string(),
        node_type: NodeType::TagStrip,
        label: format!("{} 项", nodes.len()),
        content: serde_json::json!({ "tags": tags }),
        slot_binding: Some("trajectory".into()),
        focused: false,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, status: &str) -> SemanticNode {
        SemanticNode {
            id: format!("ecosystem-{name}"),
            node_type: NodeType::Metrics,
            label: name.to_string(),
            content: serde_json::json!({ "status": status }),
            slot_binding: Some("trajectory".into()),
            focused: false,
        }
    }

    /// 判据两向：**未超上限 ⇒ 原样**；**超上限 ⇒ 一个标签条，每项都在且状态不掉**。
    #[test]
    fn the_band_collapses_past_the_limit_and_every_item_stays_visible() {
        let three = vec![node("a", "Up"), node("b", "Up"), node("c", "Up")];
        assert_eq!(collapse_band(three, 4).len(), 3, "未超上限 ⇒ 什么都不做");

        let six: Vec<SemanticNode> = ["a", "b", "c", "d", "e", "f"]
            .iter()
            .map(|n| node(n, if *n == "f" { "Unavailable" } else { "Up" }))
            .collect();
        let out = collapse_band(six, 4);
        assert_eq!(out.len(), 1, "超上限 ⇒ 收成一个节点");
        assert_eq!(out[0].label, "6 项", "条数必须可见");
        let tags = out[0].content.get("tags").and_then(|v| v.as_array()).expect("标签必须存在");
        assert_eq!(tags.len(), 6, "隐性化 ≠ 删除：6 项一个不少");
        assert_eq!(tags[5]["state"], "fail", "状态不得在收起时丢失");
        assert_eq!(tags[0]["state"], "ok");
        // **数据等价**：名字与顺序逐项一致（不是"数量对就行"）。
        let names: Vec<&str> = tags.iter().map(|t| t["label"].as_str().unwrap_or("")).collect();
        assert_eq!(names, vec!["a", "b", "c", "d", "e", "f"], "收起不得改序、不得漏项");
    }

    /// **"扩展走预留区"必须可证**：消费者遇到不认识的类型 ⇒ `Unknown`，不报错、不崩。
    #[test]
    fn an_unknown_node_type_degrades_instead_of_failing() {
        let parsed: NodeType = serde_json::from_str("\"holographic_cube\"").expect("未知类型不得导致解析失败");
        assert_eq!(parsed, NodeType::Unknown);
    }
}
