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
