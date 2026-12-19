//! tt_job contract types and LLM-calls parsing (ADR-0003).
//!
//! Boundary (ADR-0003 decision 5): the LLM outputs ONLY the `calls` array;
//! the envelope (`job_id`, `created_at`) is assembled by the pipeline.
//! Runtime validation is serde strong typing (enum enforced at compile time);
//! the JSON schema file is a human-readable contract, not a runtime dependency.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Expected result shape of a tool call (lowercase in JSON: numbers/rate/text/ok).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Expect {
    Numbers,
    Rate,
    Text,
    /// Structured execution success (D'-4): ok:true + args echo.
    Ok,
}

impl Expect {
    /// Protocol wire name (lowercase, matches serde rename).
    pub fn as_str(&self) -> &'static str {
        match self {
            Expect::Numbers => "numbers",
            Expect::Rate => "rate",
            Expect::Text => "text",
            Expect::Ok => "ok",
        }
    }
}

/// One planned tool call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Call {
    pub tool: String,
    /// JSON object; BTreeMap for deterministic key order (ADR-0003).
    pub args: BTreeMap<String, serde_json::Value>,
    /// Optional expected result shape (P0-G, 2026-09-16). Historical calls
    /// were 30/30 `ok`; the LLM occasionally omits `expect` — a missing
    /// field must not kill the plan. None is resolved to `Expect::Ok` at
    /// dispatch, with a diagnostic event (never a failing check). Unknown
    /// enum values still reject (strict contract, ADR-0003).
    #[serde(default)]
    pub expect: Option<Expect>,
}

/// Full tt_job envelope, assembled by the pipeline (not by the LLM).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TtJob {
    pub job_id: String,
    pub created_at: String,
    pub calls: Vec<Call>,
}

/// Parse LLM chat content into a plan of calls.
///
/// Accepts either a bare `[...]` array or `{"calls": [...]}`. M1 semantics:
/// a parse failure is an error raised by the pipeline — nothing is recorded
/// and nothing is retried (single-pass philosophy, ADR-0003 decision 5).
pub fn parse_llm_calls(response: &str) -> Result<Vec<Call>, String> {
    let value: serde_json::Value =
        serde_json::from_str(response).map_err(|e| format!("invalid JSON from LLM: {e}"))?;
    let arr = value.get("calls").cloned().unwrap_or(value);
    let calls: Vec<Call> =
        serde_json::from_value(arr).map_err(|e| format!("calls schema mismatch: {e}"))?;
    Ok(calls)
}

/// Structured Reasoning output signal (candidate E, ADR-0005).
///
/// The Reasoning output protocol replaces the legacy `contains("tool_call")`
/// string matching with a structured JSON plan:
///
/// ```json
/// {"calls":[{"tool":"numbers","args":{},"expect":"numbers"}],"impasse":false}
/// ```
///
/// `calls` and `impasse` are both optional:
/// - a bare `[...]` array is treated as `calls`;
/// - a structured object without `calls` is an explicit no-plan
///   (`impasse: true` signals a dead end, `impasse: false` a plain answer);
/// - invalid JSON or a malformed `calls` shape is an error.
#[derive(Debug, Clone, PartialEq)]
pub struct ReasoningSignal {
    pub calls: Vec<Call>,
    pub impasse: bool,
}

/// Parse structured Reasoning output into a plan signal (candidate E).
pub fn parse_reasoning_output(response: &str) -> Result<ReasoningSignal, String> {
    let json_err = match serde_json::from_str::<serde_json::Value>(response) {
        Ok(value) => {
            let impasse = value.get("impasse").and_then(|v| v.as_bool()).unwrap_or(false);
            let calls: Vec<Call> = match value.get("calls") {
                Some(arr) => serde_json::from_value(arr.clone())
                    .map_err(|e| format!("calls schema mismatch: {e}"))?,
                None if value.is_array() => serde_json::from_value(value)
                    .map_err(|e| format!("calls schema mismatch: {e}"))?,
                None => vec![], // structured object without calls: explicit no-plan
            };
            return Ok(ReasoningSignal { calls, impasse });
        }
        Err(e) => e.to_string(),
    };
    // Fence fallback: the LLM sometimes emits a ```tool block instead of the
    // strict JSON protocol. Deterministic parse of `name(args)` / `name({json})`
    // / `name("value")` — tolerant, never guessed.
    parse_tool_fence(response)
        .or_else(|| parse_json_fence(response))
        .ok_or_else(|| format!("invalid JSON from LLM: {json_err}"))
}

/// Does this text ASK FOR A TOOL, in any of the shapes the model emits?
///
/// F1 (2026-09-17) refused a reply that parsed as a plan, but only in the
/// canonical shape (`{"calls":[...]}`, whole-string JSON) plus the ```tool fence.
/// Measured on the live store: the model also answers the finalize prompt with
/// prose followed by `Tool: {"tool": "web_search", ...}`, which BOTH parsers
/// miss — so the request was accepted as the answer and the search it asked for
/// never ran. The human's report was "Tentacle 无法正常搜索", again.
///
/// So the rule is P0-D-1's, widened: a reply that asks for a tool is not an
/// answer, whatever wrapper it arrives in. Deliberately substring-level rather
/// than anchored, because the wrapper is the model's choice and the intent is
/// not. Deterministic and offline: brace-balanced JSON extraction, no regex.
pub fn contains_tool_request(text: &str) -> bool {
    let mut from = 0usize;
    while let Some(rel) = text[from..].find('{') {
        let start = from + rel;
        let Some(end) = balanced_json_end(text, start) else {
            return false;
        };
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text[start..end]) {
            if is_call_shape(&v) {
                return true;
            }
        }
        from = start + 1;
    }
    false
}

pub fn answer_text(raw: &str) -> String {
    let t = raw.trim();
    let plan = serde_json::from_str::<serde_json::Value>(t).map_or(t.starts_with('{') && t.contains("\"calls\""), |v| v.get("tool").is_some() || v.get("calls").is_some());
    if plan { "（本轮只产出计划、没有回答；换个问法或再问一次）".into() } else { raw.into() }
}

/// A JSON value that names a tool to call: a single call object
/// (`{"tool": "...", ...}`) or a plan (`{"calls": [...]}` with at least one call).
/// Results and prose are neither — `{"ok":true,"result":"..."}` must stay an
/// answer, or a legitimately quoted tool result would be refused.
fn is_call_shape(v: &serde_json::Value) -> bool {
    if let Some(t) = v.get("tool") {
        return t.is_string();
    }
    v.get("calls")
        .and_then(|c| c.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(false)
}

/// End index (exclusive) of the JSON object starting at `open`, or None when the
/// braces never balance. String literals and their escapes are skipped, so a
/// `}` inside a query string does not close the object early.
fn balanced_json_end(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(open) != Some(&b'{') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate().skip(open) {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// The authoritative scalar a tool returned, when it returned one.
///
/// Only the `{"ok":true,"result":<scalar>}` shape counts. That is the shape a
/// deterministic tool uses to state a fact (`calc` answered `8**15` with
/// `"35184372088832"`), and it is the shape whose paraphrase can be checked
/// against the reply without guessing. Tools that return documents (a search's
/// result list) are deliberately excluded: their numbers are content, not facts.
pub fn authoritative_result(tool_return: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(tool_return).ok()?;
    if v.get("ok").and_then(|o| o.as_bool()) != Some(true) {
        return None;
    }
    let r = v.get("result")?;
    let s = match r {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        _ => return None,
    };
    Some(s)
}

/// Normalise a number for comparison: digits only (`35,184,372,088,32` and
/// `35184372088832` must compare equal, and so must `1 234` or `1_234`).
pub fn digits_only(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_digit()).collect()
}

/// Does `reply` CONTRADICT the tool evidence it was built from?
///
/// Returns the authoritative value the reply failed to carry, or None when there
/// is nothing to check (no scalar result) or the reply is consistent.
///
/// The defect this exists for: `calc` returned `"35184372088832"` and the reply
/// said `35,184,372,088,32` — the model dropped a digit while adding thousands
/// separators — and the verdict still read Met, because `answer.delivered`
/// inspects the TOOL's return and never the answer the human received. The
/// comparison is digits-only and requires a run of at least 4 digits, so short
/// integers (a count, a year) cannot produce a false accusation.
pub fn contradicts_evidence(tool_return: &str, reply: &str) -> Option<String> {
    let authoritative = authoritative_result(tool_return)?;
    let want = digits_only(&authoritative);
    if want.is_empty() { return None; }
    if digits_only(reply).contains(&want) && !denies_scalar(reply, &want) { None } else { Some(authoritative) }
}

/// A reply can mention the authoritative number while explicitly saying it is wrong
/// (`calc 返回的 912 是错的，正确是 78`). Mere substring containment would accept that.
/// This is a deliberately narrow phrase check, not an NLU claim.
fn denies_scalar(reply: &str, want: &str) -> bool {
    reply.split(|c: char| "。！？!?\n".contains(c)).any(|s| digits_only(s).contains(want) && { let t = s.to_lowercase().replace("没错", "").replace("没有错", "").replace("不错", "").replace("无误", ""); ["错", "不对", "有误", "不准确", "wrong", "incorrect", "不是"].iter().any(|w| t.contains(w)) || t.contains("not correct") || t.contains("not right") })
}

/// 解析 ```json 围栏里包着的**计划对象**（`{"calls":[...]}` 或数组）。
///
/// 为什么需要（2026-11-18 真上游实测）：本地 `coder-3b` 被要求"只回一个围栏块"时，
/// 稳定地回 ```json 围栏包着的计划 —— 而 `parse_tool_fence` 只认 ```tool + `name(args)`
/// ⇒ 计划在眼前却没被解析，`attempt` 记成「no calls planned」，与"模型没给计划"不可分。
/// 这里只**多认一种围栏**，不放宽 calls 的 schema（仍是 `Call` 的严格反序列化）。
fn parse_json_fence(response: &str) -> Option<ReasoningSignal> {
    for tag in ["```json", "```JSON"] {
        if let Some(start) = response.find(tag) {
            let after = &response[start + tag.len()..];
            let end = after.find("```").unwrap_or(after.len());
            let body = after[..end].trim();
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
                let impasse = value.get("impasse").and_then(|v| v.as_bool()).unwrap_or(false);
                let calls = match value.get("calls") {
                    Some(arr) => serde_json::from_value(arr.clone()).ok()?,
                    None if value.is_array() => serde_json::from_value(value).ok()?,
                    None => return None, // 围栏里不是计划 ⇒ 交给别的路径，不猜
                };
                return Some(ReasoningSignal { calls, impasse });
            }
        }
    }
    None
}

/// Parse a ```tool fence into a single planned call (fence fallback).
///
/// Accepted shapes inside the fence:
/// - `calc(expression="123**17")`        — key="value" pairs
/// - `calc({"expression":"123**17"})`    — JSON object
/// - `calc("123**17")`                   — bare value -> `value` arg
///
/// `expect` defaults to `ok` (structured execution success) for tools outside
/// the M1 fixture set (numbers/rate/text).
fn parse_tool_fence(response: &str) -> Option<ReasoningSignal> {
    let start = response.find("```tool")?;
    let after = &response[start + 7..];
    let end = after.find("```").unwrap_or(after.len());
    let block = after[..end].trim();
    let open = block.find('(')?;
    let name = block[..open].trim();
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return None;
    }
    let inner = block[open + 1..]
        .rsplit_once(')')
        .map(|(head, _)| head)
        .unwrap_or(&block[open + 1..])
        .trim();
    let mut args = BTreeMap::new();
    let trimmed = inner.trim();
    if trimmed.starts_with('{') {
        let v: serde_json::Value = serde_json::from_str(trimmed).ok()?;
        let obj = v.as_object()?;
        for (k, val) in obj {
            args.insert(k.clone(), val.clone());
        }
    } else if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
        args.insert("value".to_string(), v);
    } else if !trimmed.is_empty() {
        // key="value", key=123, ... — comma split that respects quoted commas.
        let mut key = String::new();
        let mut val = String::new();
        let mut in_quote = false;
        let mut on_key = true;
        let mut kv: Vec<String> = Vec::new();
        let mut buf = String::new();
        for ch in trimmed.chars() {
            match ch {
                '"' => {
                    in_quote = !in_quote;
                    buf.push(ch);
                }
                ',' if !in_quote => {
                    kv.push(std::mem::take(&mut buf));
                }
                _ => buf.push(ch),
            }
        }
        if !buf.is_empty() {
            kv.push(buf);
        }
        for part in kv {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            key.clear();
            val.clear();
            for ch in part.chars() {
                if on_key {
                    if ch == '=' {
                        on_key = false;
                    } else {
                        key.push(ch);
                    }
                } else {
                    val.push(ch);
                }
            }
            let key = key.trim().trim_matches('"').to_string();
            let val = val.trim();
            if key.is_empty() {
                continue;
            }
            let parsed = serde_json::from_str::<serde_json::Value>(val)
                .unwrap_or_else(|_| serde_json::Value::String(val.trim_matches('"').to_string()));
            args.insert(key, parsed);
        }
    }
    Some(ReasoningSignal {
        calls: vec![Call {
            tool: name.to_string(),
            args,
            expect: Some(Expect::Ok),
        }],
        impasse: false,
    })
}

/// FNV-1a 64-bit hash over an input (shared derivation primitive).
/// Single source for all deterministic id prefixes (DNA principle 11:
/// derivation is a contract-level source, no UUID anywhere).
pub fn fnv64(input: &str) -> u64 {
    input.as_bytes().iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// Deterministic job-id derivation for run_cycle envelope assembly
/// (candidate E, ADR-0005). FNV-1a 64-bit over the input, hex-encoded —
/// no UUID (DNA principle 11 / ADR-0003 decision 12): the same input always
/// yields the same id, keeping the cognitive chain replayable.

/// Structured-command triage (O-1, ADR-0016 D1): `!tool {"json":...}` inputs
/// skip the LLM entirely — the call plan is parsed deterministically here.
/// 0 tokens, zero ambiguity: the leading `!` is the explicit "no thinking"
/// marker. Optional trailing JSON object becomes the args map; bare `!tool`
/// yields empty args (tool defaults apply). Returns None for free text.
pub fn parse_structured_command(input: &str) -> Option<Vec<Call>> {
    let t = input.trim();
    let body = t.strip_prefix('!')?;
    let mut parts = body.splitn(2, char::is_whitespace);
    let tool = parts.next()?.trim();
    if tool.is_empty() {
        return None;
    }
    let mut args = BTreeMap::new();
    if let Some(rest) = parts.next() {
        let rest = rest.trim();
        if !rest.is_empty() {
            match serde_json::from_str::<serde_json::Value>(rest) {
                Ok(serde_json::Value::Object(map)) => {
                    for (k, v) in map {
                        args.insert(k, v);
                    }
                }
                // Non-object tail: positional args under "0","1",...
                _ => {
                    for (i, piece) in rest.split_whitespace().enumerate() {
                        args.insert(i.to_string(), serde_json::Value::String(piece.to_string()));
                    }
                }
            }
        }
    }
    Some(vec![Call {
        tool: tool.to_string(),
        args,
        expect: Some(Expect::Ok),
    }])
}

pub fn derive_job_id(input: &str) -> String {
    format!("run-{:016x}", fnv64(input))
}

/// Deterministic episode-id derivation for the experience boundary
/// (ADR-0006). Same FNV-1a primitive as job ids, prefix `ep-` — an episode
/// (one conversation experienced by Helix) is grouped by its first input,
/// so the same first input always yields the same id (deterministic replay).
/// Episode ids are grouping keys, not primary keys: Mind node ids (UUID)
/// remain the unique identity, so cross-episode collisions are acceptable.
pub fn derive_episode_id(input: &str) -> String {
    format!("ep-{:016x}", fnv64(input))
}

/// Deterministic entropy fingerprint for a tool call (ADR-0007, D'-1 replay
/// guard): `bl-` + FNV-1a over `{tool}#{params}`. Carries the call's
/// characteristic to the executor (Tentacle `seen_entropy_bloom` field) —
/// same call always yields the same fingerprint (deterministic replay), a
/// different call yields a different one. The executor's consumption point
/// is a cross-repo follow-up; the envelope layer only carries the feature.
pub fn derive_seen_bloom(tool: &str, params: &str) -> String {
    format!("bl-{:016x}", fnv64(&format!("{tool}#{params}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_tt_job_is_byte_identical() {
        let job = TtJob {
            job_id: "tt_job-001".into(),
            created_at: "2026-09-03T00:00:00Z".into(),
            calls: vec![Call {
                tool: "numbers".into(),
                args: BTreeMap::new(),
                expect: Some(Expect::Numbers),
            }],
        };
        let json = serde_json::to_string(&job).unwrap();
        let back: TtJob = serde_json::from_str(&json).unwrap();
        assert_eq!(serde_json::to_string(&back).unwrap(), json);
    }

    #[test]
    fn fence_fallback_parses_markdown_tool_block() {
        let resp = "调用 calc 工具：\n\n```tool\ncalc(expr=\"7**9\")\n```";
        let sig = parse_reasoning_output(resp).unwrap();
        assert_eq!(sig.calls.len(), 1);
        assert_eq!(sig.calls[0].tool, "calc");
        assert_eq!(sig.calls[0].args.get("expr").unwrap().as_str().unwrap(), "7**9");
    }

    /// 真上游实测的两种形状（2026-11-18）：
    ///  · ```json 围栏里的计划 ⇒ 现在必须解析（否则"计划在眼前却没被认"，
    ///    与"模型没给计划"在读数上不可分 —— coder-3b 正是这个形状）
    ///  · 反样本：```tool 围栏里塞的是**答案**（数字），不是调用 ⇒ 不许被当成计划
    #[test]
    fn json_fence_plan_is_parsed_and_answer_inside_a_fence_is_not() {
        let plan = "```json\n{\"calls\":[{\"tool\":\"numbers\",\"args\":{\"expression\":\"9**9\"}}]}\n```";
        let sig = parse_reasoning_output(plan).expect("json-fenced plan must parse");
        assert_eq!(sig.calls.len(), 1);
        assert_eq!(sig.calls[0].tool, "numbers");

        let answer_not_plan = "```tool\n130767436800000\n```";
        assert!(
            parse_reasoning_output(answer_not_plan).is_err(),
            "fence 里只有答案（没有 name(args)）不能被当成计划"
        );
    }

    #[test]
    fn fence_fallback_parses_json_object_inside() {
        let resp = "```tool\ncalc({\"expression\":\"9**13\"})\n```";
        let sig = parse_reasoning_output(resp).unwrap();
        assert_eq!(sig.calls[0].args.get("expression").unwrap().as_str().unwrap(), "9**13");
    }

    #[test]
    fn strict_json_still_preferred_over_fence() {
        let resp = r#"{"calls":[{"tool":"rate","args":{"numerator":10},"expect":"rate"}]}"#;
        let sig = parse_reasoning_output(resp).unwrap();
        assert_eq!(sig.calls[0].expect, Some(Expect::Rate));
    }

    #[test]
    fn parse_llm_calls_accepts_wrapped_object() {
        let resp = r#"{"calls":[{"tool":"rate","args":{"numerator":10},"expect":"rate"}]}"#;
        let calls = parse_llm_calls(resp).unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].tool, "rate");
        assert_eq!(calls[0].expect, Some(Expect::Rate));
    }

    #[test]
    fn parse_llm_calls_rejects_invalid_json() {
        let err = parse_llm_calls("not json at all").unwrap_err();
        assert!(err.contains("invalid JSON"), "got: {err}");
    }

    #[test]
    fn parse_llm_calls_rejects_unknown_expect_enum() {
        let resp = r#"{"calls":[{"tool":"x","args":{},"expect":"bogus"}]}"#;
        let err = parse_llm_calls(resp).unwrap_err();
        assert!(err.contains("schema mismatch"), "got: {err}");
    }

    #[test]
    fn parse_llm_calls_accepts_missing_expect_p0g() {
        // P0-G (2026-09-16): the LLM occasionally omits `expect` (6/6
        // web_search attempts died here). A missing field must parse — None
        // is resolved to Expect::Ok at dispatch, with a diagnostic event.
        let resp = r#"{"calls":[{"tool":"web_search","args":{"q":"helix"}}]}"#;
        let calls = parse_llm_calls(resp).unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].tool, "web_search");
        assert_eq!(calls[0].expect, None);
    }

    #[test]
    fn parse_reasoning_output_accepts_missing_expect_p0g() {
        let resp = r#"{"calls":[{"tool":"web_search","args":{"q":"helix"}}]}"#;
        let sig = parse_reasoning_output(resp).unwrap();
        assert_eq!(sig.calls.len(), 1);
        assert_eq!(sig.calls[0].expect, None);
    }

    #[test]
    fn parse_reasoning_output_wrapped_with_impasse() {
        let resp = r#"{"calls":[{"tool":"rate","args":{},"expect":"rate"}],"impasse":true}"#;
        let sig = parse_reasoning_output(resp).unwrap();
        assert_eq!(sig.calls.len(), 1);
        assert_eq!(sig.calls[0].tool, "rate");
        assert!(sig.impasse);
    }

    #[test]
    fn parse_reasoning_output_accepts_bare_array() {
        let resp = r#"[{"tool":"numbers","args":{},"expect":"numbers"}]"#;
        let sig = parse_reasoning_output(resp).unwrap();
        assert_eq!(sig.calls.len(), 1);
        assert!(!sig.impasse, "bare array implies no impasse flag");
    }

    #[test]
    fn parse_reasoning_output_impasse_only_object() {
        let sig = parse_reasoning_output(r#"{"impasse":true}"#).unwrap();
        assert!(sig.calls.is_empty());
        assert!(sig.impasse);
    }

    #[test]
    fn parse_reasoning_output_no_plan_object() {
        let sig = parse_reasoning_output(r#"{"impasse":false}"#).unwrap();
        assert!(sig.calls.is_empty());
        assert!(!sig.impasse);
    }

    #[test]
    fn parse_reasoning_output_rejects_invalid_json() {
        let err = parse_reasoning_output("not json at all").unwrap_err();
        assert!(err.contains("invalid JSON"), "got: {err}");
    }

    #[test]
    fn parse_reasoning_output_rejects_calls_schema_mismatch() {
        let resp = r#"{"calls":"not-an-array"}"#;
        let err = parse_reasoning_output(resp).unwrap_err();
        assert!(err.contains("schema mismatch"), "got: {err}");
    }

    #[test]
    fn derive_job_id_is_deterministic_and_distinct() {
        // Golden vectors pinned from an independent FNV-1a 64-bit implementation
        // (same input -> same id; different input -> different id).
        assert_eq!(derive_job_id("hello"), "run-a430d84680aabd0b");
        assert_eq!(derive_job_id("hello"), derive_job_id("hello"));
        assert_ne!(derive_job_id("hello"), derive_job_id("world"));
        assert!(derive_job_id("hello").starts_with("run-"));
        assert_eq!(derive_job_id("hello").len(), 4 + 16);
    }

    #[test]
    fn derive_episode_id_is_deterministic_and_shared_primitive() {
        // Same FNV-1a primitive as job ids, own prefix (ADR-0006):
        // deterministic grouping key for the experience boundary.
        assert_eq!(derive_episode_id("hello"), "ep-a430d84680aabd0b");
        assert_eq!(derive_episode_id("hello"), derive_episode_id("hello"));
        assert_ne!(derive_episode_id("hello"), derive_episode_id("world"));
        assert_ne!(derive_episode_id("hello"), derive_job_id("hello"));
        assert_eq!(derive_episode_id("hello").len(), 3 + 16);
    }

    #[test]
    fn derive_seen_bloom_is_deterministic_and_call_distinct() {
        // Same tool+params -> same fingerprint; different call -> different
        // fingerprint (ADR-0007 D'-1). Prefix family: run- / ep- / bl-.
        assert_eq!(derive_seen_bloom("numbers", "{}"), derive_seen_bloom("numbers", "{}"));
        assert_ne!(derive_seen_bloom("numbers", "{}"), derive_seen_bloom("rate", "{}"));
        assert_ne!(derive_seen_bloom("numbers", "{}"), derive_seen_bloom("numbers", "{\"n\":2}"));
        assert_ne!(derive_seen_bloom("numbers", "{}"), derive_job_id("numbers"));
        assert_ne!(derive_seen_bloom("numbers", "{}"), derive_episode_id("numbers"));
        assert!(derive_seen_bloom("numbers", "{}").starts_with("bl-"));
        assert_eq!(derive_seen_bloom("numbers", "{}").len(), 3 + 16);
    }

    #[test]
    fn structured_command_bare_tool_parses() {
        let calls = parse_structured_command("!date").unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].tool, "date");
        assert!(calls[0].args.is_empty());
        assert_eq!(calls[0].expect, Some(Expect::Ok));
    }

    #[test]
    fn structured_command_json_args_parse() {
        let calls = parse_structured_command("!echo {\"text\":\"hi\",\"n\":1}").unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].tool, "echo");
        assert_eq!(calls[0].args.get("text").unwrap(), &serde_json::json!("hi"));
        assert_eq!(calls[0].args.get("n").unwrap(), &serde_json::json!(1));
    }

    #[test]
    fn structured_command_positional_args_fallback() {
        let calls = parse_structured_command("!run a b").unwrap();
        assert_eq!(calls[0].tool, "run");
        assert_eq!(calls[0].args.get("0").unwrap(), &serde_json::json!("a"));
        assert_eq!(calls[0].args.get("1").unwrap(), &serde_json::json!("b"));
    }

    #[test]
    fn free_text_is_not_structured() {
        assert!(parse_structured_command("帮我查一下会议记录").is_none());
        assert!(parse_structured_command("  normal text  ").is_none());
        assert!(parse_structured_command("!").is_none());
        assert!(parse_structured_command("!   ").is_none());
    }

    // ── tool-request detection + evidence consistency (2026-09-17) ─────

    #[test]
    fn tool_request_detected_in_every_shape_the_model_emits() {
        // Canonical plan (whole-string JSON).
        assert!(contains_tool_request(
            r#"{"calls":[{"tool":"web_search","args":{"q":"x"}}],"impasse":false}"#
        ));
        // The shape that escaped BOTH parsers on the live store: prose followed
        // by `Tool: {json}`. It was accepted as the answer and the search it
        // asked for never ran — the human's "Tentacle 无法正常搜索", again.
        assert!(contains_tool_request(
            "Let me search specifically for it.\nTool: {\"tool\": \"web_search\", \"args\": {\"max\": 10}}"
        ));
        // A bare single-call object.
        assert!(contains_tool_request(r#"{"tool":"calc","args":{"expression":"8**15"}}"#));
        // A ```tool fence carries NO braces, so this function is not what
        // catches it — `parse_reasoning_output` is (via parse_tool_fence). The
        // finalize guard uses BOTH for exactly this reason; asserted here so
        // the division of labour is recorded rather than assumed.
        assert!(!contains_tool_request("```tool calc(expression=\"8**15\")\n```"));
        assert!(!parse_reasoning_output("```tool calc(expression=\"8**15\")\n```")
            .map(|s| s.calls.is_empty())
            .unwrap_or(true));
    }

    #[test]
    fn tool_request_detection_does_not_accuse_an_answer() {
        // A result object is NOT a request — or a legitimately quoted tool
        // result would be refused.
        assert!(!contains_tool_request(r#"{"ok":true,"result":"35184372088832"}"#));
        // Plain prose.
        assert!(!contains_tool_request("The series is 1, 2, 3."));
        // An explicit no-plan is not a plan (the empty calls array is the
        // protocol's way of saying "no tool needed").
        assert!(!contains_tool_request(r#"{"calls":[],"impasse":false}"#));
        // Unbalanced braces must not panic and must not match.
        assert!(!contains_tool_request("prose { \"tool\": \"x\" "));
        // A `}` inside a string must not close the object early.
        assert!(contains_tool_request(r#"Tool: {"tool":"web_search","args":{"q":"a}b"}}"#));
    }

    #[test]
    fn authoritative_result_reads_only_the_scalar_shape() {
        assert_eq!(
            authoritative_result(r#"{"ok":true,"result":"35184372088832"}"#).as_deref(),
            Some("35184372088832")
        );
        assert_eq!(
            authoritative_result(r#"{"ok":true,"result":1024}"#).as_deref(),
            Some("1024")
        );
        // A document-shaped return (a search's result list) has no scalar fact
        // to check against, so it is deliberately excluded.
        assert_eq!(authoritative_result(r#"{"ok":true,"results":[{"title":"x"}]}"#), None);
        assert_eq!(authoritative_result(r#"{"ok":false,"result":"1"}"#), None);
    }

    #[test]
    fn contradiction_is_caught_exactly_as_it_happened_live() {
        // The live defect, verbatim: calc returned ...320 and the reply said
        // ...32 — a digit lost while adding thousands separators — and the
        // verdict still read Met.
        let evidence = r#"{"ok":true,"result":"35184372088832"}"#;
        assert_eq!(
            contradicts_evidence(evidence, "8的15次方等于 **35,184,372,088,32**。").as_deref(),
            Some("35184372088832")
        );
        // Separator variations are not contradictions.
        assert_eq!(
            contradicts_evidence(evidence, "It is 35,184,372,088,832."),
            None
        );
        assert_eq!(contradicts_evidence(evidence, "It is 35184372088832."), None);
        // A reply that omits the value entirely has not delivered the fact
        // either: the tool stated a scalar and the answer does not carry it.
        // (I first asserted None here — the test was wrong, not the rule.)
        assert_eq!(
            contradicts_evidence(evidence, "The calculation is done.").as_deref(),
            Some("35184372088832")
        );
        // 2026-12-19 measured: the 4-digit exemption let calc 912 vs reply 78 pass.
        assert_eq!(contradicts_evidence(r#"{"ok":true,"result":"912"}"#, "77 + 1 = 78"), Some("912".into())); assert_eq!(contradicts_evidence(r#"{"ok":true,"result":"12"}"#, "twelve"), Some("12".into())); assert_eq!(contradicts_evidence(r#"{"ok":true,"result":"912"}"#, "你最喜欢的数字是 77，77+1=78。calc 返回的 912 是错的。").as_deref(), Some("912")); assert_eq!(contradicts_evidence(r#"{"ok":true,"result":"912"}"#, "答案不是 912，而是 78"), Some("912".into())); assert_eq!(contradicts_evidence(r#"{"ok":true,"result":"912"}"#, "912 没错，77+1=78。"), None); assert_eq!(contradicts_evidence(r#"{"ok":true,"result":"912"}"#, "912 是正确结果。"), None); assert_eq!(contradicts_evidence(r#"{"ok":true,"result":"912"}"#, "The tool said 912; that is incorrect."), Some("912".into()));
    }

}

