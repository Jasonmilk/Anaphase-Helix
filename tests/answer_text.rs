//! 「计划不是回答」的判据（2026-12-06，从 `contract/mod.rs` 搬出：文件行预算只减不增）。
//!
//! 起因是实测：模型对不需要工具的问题回了 `{"calls":[]}`，chat 把计划当答案上屏。
//! 反样本：让 `answer_text` 原样返回 ⇒ 本文件必红。

use anaphase::contract::answer_text;

#[test]
fn a_plan_is_never_the_answer() {
    assert!(answer_text("{\"calls\":[]}").starts_with("（本轮只产出计划"));
    assert!(answer_text(r#"{"calls":[{"tool":"calc","args":{}}]}"#).starts_with("（本轮只产出计划"));
    assert!(answer_text("{\"calls\":[").starts_with("（本轮只产出计划"), "被截断的计划也是计划");
    assert_eq!(answer_text("18的101次方是 6060…"), "18的101次方是 6060…");
    assert_eq!(answer_text(""), "");
}
