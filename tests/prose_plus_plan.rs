//! **散文 + 计划**（2026-12-06 实测常见）：整串不是 JSON，但里面真有 `{"calls":[…]}`。
//!
//! 旧行为：整串解析失败 ⇒ 判"无计划" ⇒ 不执行 ⇒ 工具标签条为空、用户只看到"我打算调用 calc"。
//! 现在：`contains_tool_request` 认出形态 + 末尾花括号里的对象重解析。
//!
//! 判据：这段文本必须被识别为**有工具请求**；纯散文必须**不被**识别（反样本）。

use anaphase::contract::{contains_tool_request, parse_reasoning_output};
use anaphase::run_cycle::plan_extract::plan_substring;

const PROSE_PLAN: &str = "计算 2 的 10 次方，使用 calc 工具。\n{\"calls\":[{\"tool\":\"calc\",\"args\":{\"expression\":\"2**10\"},\"expect\":\"ok\"}]}";

#[test]
fn a_plan_written_inside_a_sentence_is_still_a_plan() {
    assert!(contains_tool_request(PROSE_PLAN), "散文里的计划必须被认出");
    assert!(parse_reasoning_output(PROSE_PLAN).is_err(), "整串解析确实会失败（这正是要兜底的场合）");
    let sub = plan_substring(PROSE_PLAN).expect("必须能找到计划对象");
    let sig = parse_reasoning_output(sub).expect("抠出来的计划必须可解析");
    assert_eq!(sig.calls.len(), 1);
    assert_eq!(sig.calls[0].tool, "calc");

    let prose = "你好呀，今天天气不错。";
    assert!(!contains_tool_request(prose), "纯散文不得被当成计划");
}
