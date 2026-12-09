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
