//! `memory_when_answer`：**有时间给真时间，没有写 null，不编**（纯函数，离线）。
//! 反样本：把 `when` 换成占位符或当前时间 ⇒ 本文件红。

use anaphase::pipeline::memory_when_answer;
use serde_json::json;

#[test]
fn times_come_from_the_index_and_missing_ones_stay_null() {
    let index = vec![("a".to_string(), Some("2026-12-06T03:00:00+00:00".to_string()), "数字 77".to_string()), ("b".to_string(), None, "x".to_string())];
    let all = memory_when_answer(&index, &json!({}));
    assert_eq!(all["nodes"][0]["when"], json!("2026-12-06T03:00:00+00:00"), "真时间必须原样返回");
    assert_eq!(all["nodes"][1]["when"], serde_json::Value::Null, "没有时间必须 null");
    assert_eq!(all["available_ids"], json!(["a", "b"]));
    let one = memory_when_answer(&index, &json!({"ids": ["a"]}));
    assert_eq!(one["nodes"].as_array().map(|a| a.len()), Some(1), "ids 过滤生效");
}

/// **作用域必须自报**（2026-12-06 实测）：本工具只覆盖"本轮检索命中"的记忆。
/// 缺了 `scope` 模型会把"没检索到"说成"没记过"（假结论）。
#[test]
fn the_answer_declares_that_it_only_covers_this_round() {
    let a = memory_when_answer(&[], &json!({"ids":["x"]}));
    assert_eq!(a["scope"], json!("this_round_retrieval"));
    assert!(a["note"].as_str().unwrap_or("").contains("不等于没记过"), "必须写明未命中≠不存在");
    assert_eq!(a["nodes"].as_array().map(|v| v.len()), Some(0), "空就是空，不编");
}
