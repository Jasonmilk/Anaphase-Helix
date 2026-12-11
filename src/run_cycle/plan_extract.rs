//! 从**散文**里把计划对象抠出来（2026-12-06）。
//!
//! 实测：模型常写成「计算 2 的 10 次方，使用 calc 工具。{"calls":[…]}」——整串不是 JSON，
//! 旧路径因此判"无计划"⇒不执行⇒工具标签条为空、用户只看到"我打算调用 calc"。
//!
//! 本模块只做**边界定位**（最外层成对对象，跳过字符串里的花括号与转义）；
//! "这是不是计划"仍由 `contract::contains_tool_request` 判——不造第二套判据。

/// 返回第一段"最外层成对且被判定为工具请求"的 JSON 文本。
pub fn plan_substring(text: &str) -> Option<&str> {
    let b = text.as_bytes();
    for i in 0..b.len() {
        if b[i] != b'{' {
            continue;
        }
        let (mut depth, mut in_str, mut esc, mut j) = (0i32, false, false, i);
        while j < b.len() {
            match b[j] {
                b'"' if !esc => in_str = !in_str,
                b'\\' if in_str => esc = !esc,
                b'{' if !in_str => depth += 1,
                b'}' if !in_str => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => esc = false,
            }
            j += 1;
        }
        if depth == 0 {
            if let Some(sub) = text.get(i..=j) {
                if crate::contract::contains_tool_request(sub) {
                    return Some(sub);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::plan_substring;

    /// 散文 + 计划 ⇒ 抠出计划；花括号出现在字符串里也不许截错；纯散文 ⇒ 无。
    #[test]
    fn it_finds_the_outer_object_and_ignores_braces_in_strings() {
        let t = "先说明 {\"note\":\"a } brace inside\"} 然后 {\"calls\":[{\"tool\":\"calc\",\"args\":{}}]}";
        let sub = plan_substring(t).expect("必须找到计划");
        assert!(sub.starts_with("{\"calls\"") && sub.ends_with("}"), "实得: {sub}");
        assert!(plan_substring("你好，今天不错").is_none());
    }
}

/// **可见回复里不得留计划 JSON**（2026-12-09，实盘：`…不能凭记忆瞎猜！{"calls":[…]}` 整串
/// 被当成回复发给用户）。
///
/// 返回 `(可读文本, 被抠掉的计划)`。三条规则：
/// ① 计划子串整段剥离（不是截断，前后文都保留）；
/// ② 剥离后只剩标点/空白 ⇒ 返回空串（由调用方决定怎么交代，**不在这里编话术**）；
/// ③ 没有计划 ⇒ 原样返回（零拷贝语义，不改任何字符）。
pub fn strip_plan(text: &str) -> (String, Option<String>) {
    match plan_substring(text) {
        None => (text.to_string(), None),
        Some(plan) => {
            let cleaned = text.replacen(plan, "", 1);
            let cleaned = cleaned.trim_end().to_string();
            let readable = cleaned
                .chars()
                .any(|c| c.is_alphanumeric() || !c.is_ascii_punctuation() && !c.is_whitespace());
            (if readable { cleaned } else { String::new() }, Some(plan.to_string()))
        }
    }
}

/// **回复的最后一道关**（K16-M11）：把"带计划"和"空回复"两种缺陷收在一处，
/// 调用方只留一句。返回被改动的原因，便于日志与判据共用同一份事实。
pub fn sanitize_reply(reply: &mut String) -> Option<&'static str> {
    let (clean, plan) = strip_plan(reply);
    if plan.is_some() {
        tracing::warn!(target: "anaphase::reply", "reply carried a tool plan — stripped");
        *reply = if clean.is_empty() {
            "（这轮我只发出了工具请求，没有实际执行；换个说法我再试。）".to_string()
        } else {
            clean
        };
        return Some("tool plan");
    }
    if reply.trim().is_empty() {
        tracing::warn!(target: "anaphase::reply", "reply was blank — made explicit");
        *reply = "✗ 本轮没有产出答案（模型可能把预算花在推理上）。可以再问一次，或把问题说得更具体。".to_string();
        return Some("empty");
    }
    None
}

#[cfg(test)]
mod strip_plan_tests {
    use super::*;

    /// 判据三向：带计划的散文 ⇒ 计划消失散文留下；纯计划 ⇒ 换成如实交代；空回复 ⇒ 不留空屏。
    #[test]
    fn the_visible_reply_never_carries_the_plan_json() {
        let live = r#"哈哈，你问"什么时候"，我得先查一下时间戳！{"calls":[{"tool":"memory_when","args":{"ids":["a"]},"expect":"ok"}]}"#;
        let (clean, plan) = strip_plan(live);
        assert!(plan.is_some(), "计划必须被识别出来");
        assert!(!clean.contains("calls"), "可见文本里不得出现 calls：{clean}");
        assert!(clean.contains("时间戳"), "散文必须留下：{clean}");

        let (empty, plan2) = strip_plan(r#"{"calls":[{"tool":"calc","args":{},"expect":"ok"}]}"#);
        assert!(plan2.is_some());
        assert_eq!(empty, "", "只有计划时给空串，让调用方决定怎么交代");

        let (same, none) = strip_plan("就是普通的回答。");
        assert!(none.is_none());
        assert_eq!(same, "就是普通的回答。", "没有计划 ⇒ 一个字符都不改");

        let mut blank = String::new();
        assert_eq!(sanitize_reply(&mut blank), Some("empty"), "空回复必须被认出");
        assert!(!blank.trim().is_empty(), "且不得留空屏");

        let mut ok = "回答。".to_string();
        assert_eq!(sanitize_reply(&mut ok), None, "正常回复不动它");
    }
}

/// **文字体系检查**（2026-12-09，DS 的第 4 条）：回复里出现**用户自己没用过**的文字体系
/// 就是缺陷——实测出现过「你最 좋아하는 숫자」这种韩语混入，用户输入是中文。
///
/// 这里只**检测并具名**，不改写正文：删掉一个词会改变句子意思，那是需要人裁的编辑，
/// 不是清洗。判据是纯函数（两向可证伪）。
pub fn foreign_script(reply: &str, user_input: &str) -> Option<&'static str> {
    fn has(s: &str, pred: fn(char) -> bool) -> bool {
        s.chars().any(pred)
    }
    fn hangul(c: char) -> bool { ('\u{AC00}'..='\u{D7A3}').contains(&c) || ('\u{1100}'..='\u{11FF}').contains(&c) }
    fn kana(c: char) -> bool { ('\u{3040}'..='\u{30FF}').contains(&c) }
    // 只查"用户完全没用过"的体系，用户用过的（哪怕混用）不算越界。
    for (name, pred) in [("hangul", hangul as fn(char) -> bool), ("kana", kana as fn(char) -> bool)] {
        if has(reply, pred) && !has(user_input, pred) {
            return Some(name);
        }
    }
    None
}

/// **① 层 · harness 自己的 bug**：剥计划 / 空回复交代。
/// 归属：**本进程**——用户拿到的回复是这个进程拼的，拼错了是这个进程的缺陷。
pub fn sanitize_harness_reply(reply: &mut String) {
    sanitize_reply(reply);
}

/// **韧性层 · 调用方的可观测性**：回复换了文字体系 ⇒ 记一笔。
/// 归属：**anaphase 作为 agnes 的调用方**，不是 Helix-Mind 的治理职责——
/// 这里只观测被调方的健康，不改它的输出（改写会改变语义，属另一层裁决）。
pub fn observe_llm_health(reply: &str, user_input: &str) -> Option<&'static str> {
    let script = foreign_script(reply, user_input)?;
    tracing::warn!(target: "anaphase::llm_health", "reply switched script: {script}");
    Some(script)
}

#[cfg(test)]
mod foreign_script_tests {
    use super::*;

    /// 判据两向：**用户没用过的体系出现在回复里 ⇒ 点名**；**用户自己用过 ⇒ 不算越界**。
    #[test]
    fn a_script_the_user_never_used_is_named() {
        assert_eq!(
            foreign_script("你最 좋아하는 숫자是 911", "我最喜欢的数字是911"),
            Some("hangul"),
            "实盘原句必须被点名"
        );
        assert_eq!(foreign_script("你最喜欢的数字是 911", "我最喜欢的数字是911"), None);
        assert_eq!(
            foreign_script("カナも使う", "カナも使う"),
            None,
            "用户自己用过的体系不算越界"
        );
    }
}
