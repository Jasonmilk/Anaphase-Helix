//! 过程带的**规模策略**（2026-12-09，owner 的"克制"裁决）。
//!
//! 为什么削在生产端：过程带的项数由生产者决定；展示层折叠只是把已经发出去的行藏起来，
//! 而按需原则要削的是**发送量**。原文不进快照但**不消失**——会话事件按 `period_id` 可取，
//! 判据因此可以说"折叠前后数据等价"。

use super::{NodeType, SemanticNode};

/// 过程带**永远**收成一行标签条（2026-12-09）。
///
/// 原来有"超过 N 项才收"的阈值，实测是死路径：生态注册表的容量**结构上就是 4**
/// （cellrix / tentacle / mind / tuck；FlowModus 的转发面已于 M5 退役，配置里再无
/// 第 5 个端点字段）⇒ 阈值 4 永不触发。与其留一条到不了的分支，不如**去掉阈值**：
/// 一行标签比四行更省，且信息一项不少（"能靠结构消灭的不追判据"）。
pub fn collapse_band(nodes: Vec<SemanticNode>) -> Vec<SemanticNode> {
    if nodes.is_empty() {
        return nodes;
    }
    let tags: Vec<serde_json::Value> = nodes
        .iter()
        .map(|n| {
            let raw = n.content.get("status").and_then(|v| v.as_str()).unwrap_or("");
            let state = match raw {
                "Up" | "Available" => "ok",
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

/// 历史面板节点：`conversation` 槽承载对话历史（内容由 TUI 渲染），`chat` 槽只留输入。
pub fn history_panel() -> SemanticNode {
    SemanticNode { id: "history".into(), node_type: NodeType::TextPanel, label: "对话".into(),
        content: serde_json::json!({ "history": true }),
        slot_binding: Some("conversation".into()), focused: false }
}

/// 一个"满足条件才出现"的文本节点：条件写在 `content.when`（见 Cellrix 附录 D）。
pub fn gated_text(id: &str, label: &str, text: &str, field: &str) -> SemanticNode {
    SemanticNode { id: id.into(), node_type: NodeType::TextPanel, label: label.into(),
        content: serde_json::json!({ "text": text, "when": { "field": field, "op": ">", "value": 0 } }),
        slot_binding: Some("sidebar".into()), focused: false }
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

    /// 判据三向：**空 ⇒ 空**（不凭空造一个空条）；**有项 ⇒ 恰好一个标签条**；
    /// **名字与顺序逐项一致、状态不掉**（数量对 ≠ 同一份数据）。
    #[test]
    fn the_band_is_always_one_strip_that_keeps_every_item_in_order() {
        assert!(collapse_band(Vec::new()).is_empty(), "空输入不得造出空条");

        let four: Vec<SemanticNode> = ["cellrix", "tentacle", "mind", "tuck"]
            .iter()
            .map(|n| node(n, if *n == "tuck" { "Unavailable" } else { "Available" }))
            .collect();
        let out = collapse_band(four);
        assert_eq!(out.len(), 1, "无论几项 ⇒ 一个标签条");
        assert_eq!(out[0].label, "4 项");
        let tags = out[0].content.get("tags").and_then(|v| v.as_array()).expect("标签必须存在");
        let names: Vec<&str> = tags.iter().map(|t| t["label"].as_str().unwrap_or("")).collect();
        assert_eq!(names, vec!["cellrix", "tentacle", "mind", "tuck"], "不得改序、不得漏项");
        assert_eq!(tags[0]["state"], "ok");
        assert_eq!(tags[3]["state"], "fail", "Unavailable 必须画成失败色");
    }

    /// **"扩展走预留区"必须可证**：消费者遇到不认识的类型 ⇒ `Unknown`，不报错、不崩。
    #[test]
    fn an_unknown_node_type_degrades_instead_of_failing() {
        let parsed: NodeType = serde_json::from_str("\"holographic_cube\"").expect("未知类型不得导致解析失败");
        assert_eq!(parsed, NodeType::Unknown);
    }
}
