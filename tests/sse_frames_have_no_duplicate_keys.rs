//! **SSE 帧不得有重复键**（2026-12-11）。
//!
//! 由来：`{"delta": …, "think": …, "think": …}` —— 脚本化编辑留下的重复键。
//! 解析器通常"后者生效"，所以它能跑；但脏数据会让人**读错**（这轮就骗过一次）。
//!
//! 判据打在**源码**上（结构约束）：发射 SSE 的行里，同一字面键不得出现两次。

#[test]
fn no_sse_frame_declares_the_same_key_twice() {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/main.rs"))
        .expect("read main.rs");
    let mut bad = Vec::new();
    for (i, line) in src.lines().enumerate() {
        if !line.contains("data:") || !line.contains("json!") {
            continue;
        }
        for key in ["\"delta\"", "\"think\"", "\"reply\"", "\"model\""] {
            if line.matches(key).count() > 1 {
                bad.push(format!("第 {} 行 重复键 {key}", i + 1));
            }
        }
    }
    assert!(bad.is_empty(), "SSE 帧出现重复键：{bad:?}");
}
