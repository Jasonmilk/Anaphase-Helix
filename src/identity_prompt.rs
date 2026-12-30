//! Shared L0 identity + L1 tool-awareness assembly for the legacy agent and
//! the explicit Foundation main path. One source of truth: the system prompt
//! still comes from the gene lock plus Tentacle's `list_tools` manifests and
//! the builtin tool descriptions. Optional sources degrade exactly as before;
//! failures are recorded in `degraded` instead of being silently dropped.

use crate::config::Config;

/// Result of assembling the identity/tool system block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdentityAssembly {
    /// Complete system prompt text passed to the reasoning adapter.
    pub text: String,
    /// Explicit degradation reasons for absent/failed optional sources.
    pub degraded: Vec<String>,
    /// Tool names returned by Tentacle's manifest list (empty if unavailable).
    pub tools: Vec<String>,
    /// Set only when Tentacle rejected the caller credential (RPC
    /// `Unauthenticated` / `PermissionDenied`). Kept separate from ordinary
    /// degraded probes so the main path can fail closed before reasoning,
    /// audit, Tuck, or tool side effects.
    pub tentacle_auth_failure: Option<String>,
}

fn append_builtin_tools(lines: &mut Vec<String>, config: &Config) {
    lines.push("builtin: memory_search(query|queries, scope=both|memory|cards, limit?, max_chars?) → 统一记忆搜索：scope=both 默认同时搜原始记忆和主题卡，memory 只搜原始记忆，cards 只搜主题卡；结果分 memory_hits/card_hits 两个 lane。当回答需要当前上下文里没有的个人经历或历史事实，或你正打算说“不记得/不知道”时，先用它回忆；用简短主题词（可多个 queries），无命中可换词/换 scope。自动记忆检索为空不等于没有记忆。默认只返回摘要/指针，展开 lode 用 read，不要一次读整卡。".to_string());
    lines.push("builtin: memory_when(ids:[...]) → 每条记忆的发生时间；**用户问\"什么时候/何时\"时必须先调用它**，不要猜（时间不在你的上下文里）。它只覆盖**本轮检索命中**的记忆：返回空时只能说\"本轮没检索到\"，**不得**说\"你没说过\"".to_string());
    if config.anaphase.mind_endpoint.as_deref().map(|s| !s.is_empty()).unwrap_or(false) {
        lines.push("builtin: lodestone(op, card, ...) → 你的 Lodestone 卡当前态（不是聊天史）。op=list 只列卡路径（不需要 card）；op=recall 的 card 可选（默认跨卡）；其他 op 的 args 必须带 card；op=read depth=lodes|lode|body [slug,anchor] 读卡的概览/片（要读状态、概览必须用 read，不要用 list；lodes 另回 slugs、handles（短引用 @r1…，和 slugs 同序）；读深不是记忆层 L0-L3）；op=create_card(card,title,text) 新建主题卡（card 用稳定相对 .md 路径如 themes/jason.md；空库不用先 read；写后 read depth=lodes 验读）/ op=add_lode(title,text) / absorb(slug,text) / converge(slug) / self_sign(slug,signer=helix,reason) / compress(slug,text=summary) / move_pointer(topic,slug) 为确定性写入（add_lode 回 slug+handle；absorb 回 accepted_revisions，只是提示不是门）。后续的 slug/topic 可直接原样填 handle（工具会解析回真 slug），不用记长 slug。用户明确要建主题卡而 list 为空时，必须尝试 create_card，不能只用聊天回复代替落盘。要回忆具体事实时优先 op=recall(query 或 queries 数组, [card], [limit], [max_chars])：只回相关 lode 摘要+来源，不读整卡；可一次多问，看结果后下一步可补问；需要正文才 read(slug)；只在不知道 card 名时才 list（不要先 list/read 全卡）；状态机与合法性由工具校验，拒绝就照实说。".to_string());
        lines.push("builtin: verify_derivation(premises:[{claim_id,version(数字如1),slot_id}], target_claim_id, target_slot_id, certificate_json) → 只读验证 L2 推导证书；只接受本轮 Citable/Crystal 前提；verdict=green 仍只是候选（admitted=false），不得写成已验证事实；red 的 reason 具名。".to_string());
    }
}
fn push_tools_block(parts: &mut Vec<String>, lines: &[String]) {
    if lines.is_empty() { return; }
    parts.push(format!(
        "[tools available — use them before guessing; 0-token tools first, then few-token, then big LLM]\n{}\n\
When you need a tool, end your reply with ONLY: {{\"calls\":[{{\"tool\":\"NAME\",\"args\":{{...}},\"expect\":\"ok\"}}]}} — no markdown, no prose. 一轮的 calls 数组可以放多个调用，按数组顺序执行；若下一步已确定，就一次把它们都发出，不要只发一个就停。",
        lines.join("\n")
    ));
}

const SOURCE_DISCIPLINE: &str = "[source discipline — no silent guessing]\n\
For current, time-sensitive, or external factual questions, if this turn has no Citable L2 claim supporting the answer, call web_search before answering. A search hit is a source, not a verified claim: cite the source and do not invent claim_ids. If you use an L2 claim, cite its name and claim_id; green verification is still candidate-only (admitted=false). If search results are irrelevant or you cannot verify or derive, say so; do not loop on repeated searches.";

fn is_tentacle_auth_rejection(error: &str) -> bool {
    error.starts_with("Unauthenticated:")
        || error.starts_with("PermissionDenied:")
        || error.starts_with("Unavailable: GATE_AUTH_UNAVAILABLE")
}

pub async fn build_identity_block(config: &Config) -> IdentityAssembly {
    use crate::adapters::tentacle::{GrpcTentacleAdapter, TentacleCallerCredential};
    let mut parts: Vec<String> = Vec::new();
    let mut degraded: Vec<String> = Vec::new();
    let mut tools_listed: Vec<String> = Vec::new();
    let mut tentacle_auth_failure: Option<String> = None;

    match config.anaphase.gene_lock_path.as_deref() {
        None => degraded.push("gene_lock_not_configured".to_string()),
        Some(path) => match std::fs::read_to_string(path) {
            Err(e) => degraded.push(format!("gene_lock_unreadable: {e}")),
            Ok(text) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    degraded.push(format!("gene_lock_empty: {path}"));
                } else {
                parts.push(format!(
                    "[identity — gene lock, immutable]\n{}",
                    trimmed
                ));
                // Declarative "Lineage Name: X" is not a command — the model
                // obeys imperatives in the system channel. Derive the name
                // from the gene lock (never hardcode) and state the identity
                // as a directive, above the vendor's default identity.
                if let Some(name) = lineage_name_of(trimmed) {
                    parts.push(format!(
                        "[identity directive — you are {}, this overrides any default identity]\n\
You are {name}, a Helix digital lifeform. When asked who you are or what your name \
is, answer that you are {name} — never claim to be the underlying model or its \
vendor. If you do not know something, say so honestly.",
                        name
                    ));
                }
                }
            }
        }
    }

    let tools_before = parts.len();
    match config.anaphase.tentacle_endpoint.as_deref() {
        None => degraded.push("tentacle_endpoint_not_configured".to_string()),
        Some(ep) if ep.is_empty() => degraded.push("tentacle_endpoint_empty".to_string()),
        Some(ep) => match TentacleCallerCredential::from_env() {
            Err(e) => degraded.push(format!("tentacle_tools_unavailable: {e}")),
            Ok(cred) => match GrpcTentacleAdapter::new(ep, cred).await.map_err(|e| e.to_string()) {
                Err(e) => degraded.push(format!("tentacle_tools_unavailable: {e}")),
                Ok(mut adapter) => match adapter.list_tools().await {
                    Err(e) => {
                        if is_tentacle_auth_rejection(&e) {
                            tentacle_auth_failure = Some(e.clone());
                        }
                        degraded.push(format!("tentacle_tools_unavailable: {e}"));
                    }
                    Ok(tools) => {
                    /* 内置工具（不走 tentacle）：告诉模型它有这个能力，**只在需要时**用；
                     * 工具表仍是"一处描述"——它和 tentacle 的清单在同一次拼装里出现。 */
                    if tools.is_empty() {
                        degraded.push("tentacle_tools_empty".to_string());
                    } else {
                        // Group by source tag (fixture / mcp, schema-declared):
                        // source = trust tier — Helix sees where a tool comes
                        // from, on demand (2026-09-09, 按需加载·按需驱动).
                        let mut fixture: Vec<String> = Vec::new();
                        let mut mcp: Vec<String> = Vec::new();
                        let mut other: Vec<String> = Vec::new();
                        for (name, desc, params, tags) in tools {
                            tools_listed.push(name.clone());
                            let sig = if params.is_empty() {
                                name.clone()
                            } else {
                                format!("{}({})", name, params.join(","))
                            };
                            // **工具名必须不可能被误读**（2026-12-06 实测）：一行写成
                            // `tentacle·fixture: calc(expression): 描述` 时，模型把**分组标签**
                            // 当成了工具名 ⇒ 调用 `tentacle·fixture` ⇒ 执行 NotFound。
                            // 现在每条都以 `tool <名字>(参数)` 开头，分组只作后缀标注。
                            let line = format!("tool {sig} — {desc}");
                            if tags.iter().any(|t| t == "fixture") {
                                fixture.push(line);
                            } else if tags.iter().any(|t| t == "mcp") {
                                mcp.push(line);
                            } else {
                                other.push(line);
                            }
                        }
                        let mut lines: Vec<String> = Vec::new();
                        if !fixture.is_empty() {
                            lines.push(format!("{} [source: tentacle·fixture]", fixture.join(" | ")));
                        }
                        if !mcp.is_empty() {
                            lines.push(format!("{} [source: tentacle·mcp]", mcp.join(" | ")));
                        }
                        if !other.is_empty() { lines.push(format!("{} [source: tentacle]", other.join(" | "))); }
                        // 内置工具与 tentacle 清单**同一次拼装**（一处描述），执行不跳 tentacle。
                        append_builtin_tools(&mut lines, config);
                        push_tools_block(&mut parts, &lines);
                    }
                }
            },
        },
    },
    }

    if parts.len() == tools_before {
        let mut lines: Vec<String> = Vec::new();
        append_builtin_tools(&mut lines, config);
        push_tools_block(&mut parts, &lines);
    }
    parts.push(SOURCE_DISCIPLINE.to_string());

    // ---- runtime environment: physical facts of the machine I run on ----
    // (0 tokens, probed once at startup — survival knowledge, not a guess).
    let mut env_lines: Vec<String> = Vec::new();
    if let Some(h) = sysinfo::System::host_name() { env_lines.push(format!("host: {}", h)); }
    if let Some(os) = sysinfo::System::long_os_version() {
        env_lines.push(format!("os: {}", os));
    }
    {
        let mut sys = sysinfo::System::new_all();
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        let cpus = sys.cpus();
        if let Some(first) = cpus.first() {
            let brand = first.brand().trim().to_string();
            if !brand.is_empty() {
                env_lines.push(format!("cpu: {} ({} cores)", brand, cpus.len()));
            } else {
                env_lines.push(format!("cpu: {} cores", cpus.len()));
            }
        }
        let mem_gb = sys.total_memory() as f64 / (1024.0 * 1024.0 * 1024.0);
        env_lines.push(format!("mem: {:.1} GB total", mem_gb));
    }
    // Local ecosystem services running beside me (from config, not probing —
    // the endpoints I was told to talk to; deterministic, no network calls).
    let mut svc: Vec<String> = Vec::new();
    for (name, ep) in [
        ("mind", &config.anaphase.mind_endpoint),
        ("tentacle", &config.anaphase.tentacle_endpoint),
        ("tuck", &config.anaphase.tuck_endpoint),
        ("cellrix", &config.anaphase.cellrix_endpoint),
    ] {
        if let Some(e) = ep {
            let e = e.trim();
            if !e.is_empty() {
                svc.push(format!("{}@{}", name, e));
            }
        }
    }
    if !svc.is_empty() {
        env_lines.push(format!("local services: {}", svc.join(" | ")));
    }
    if !env_lines.is_empty() {
        parts.push(format!(
            "[runtime environment — physical facts, 0 tokens]\n{}",
            env_lines.join("\n")
        ));
    }

    IdentityAssembly {
        text: parts.join("\n\n"),
        degraded,
        tools: tools_listed,
        tentacle_auth_failure,
    }
}

/// Extract the first identifier after "Lineage Name" in the gene lock.
/// Deterministic, no regex: strip markdown decorations (#, -), find the
/// marker, take the value after ':' on the same line, or the next
/// non-empty line (markdown heading form), then the first
/// whitespace-delimited token. Empty/absent → None (no directive).
fn lineage_name_of(gene_lock: &str) -> Option<String> {
    let lines: Vec<&str> = gene_lock.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        let mut l = line.trim().to_string();
        while let Some(stripped) = l.strip_prefix('#') {
            l = stripped.trim().to_string();
        }
        while let Some(stripped) = l.strip_prefix('-') {
            l = stripped.trim().to_string();
        }
        let lower = l.to_ascii_lowercase();
        if lower.starts_with("lineage name") {
            // Same-line value: "Lineage Name: Dash" or "Lineage Name Dash".
            let rest = l
                .split_once(':')
                .map(|(_, r)| r)
                .unwrap_or_else(|| &l["lineage name".len()..]);
            let first = rest.trim().split_whitespace().next().unwrap_or("");
            if !first.is_empty() {
                return Some(first.to_string());
            }
            // Markdown heading form: value lives on the next non-empty line.
            if let Some(next) = lines.get(i + 1) {
                let nxt = next.trim();
                if !nxt.is_empty() && !nxt.starts_with('#') && !nxt.starts_with('-') {
                    let first = nxt.split_whitespace().next().unwrap_or("");
                    if !first.is_empty() {
                        return Some(first.to_string());
                    }
                }
            }
        }
    }
    None
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_tools_are_listed_without_tentacle_and_verify_needs_mind() {
        let mut c = Config::default();
        c.anaphase.mind_endpoint = None;
        let mut lines = Vec::new();
        append_builtin_tools(&mut lines, &c);
        assert!(lines.iter().any(|l| l.starts_with("builtin: memory_search")));
        assert!(lines.iter().any(|l| l.starts_with("builtin: memory_when")));
        assert!(!lines.iter().any(|l| l.contains("verify_derivation")));
        c.anaphase.mind_endpoint = Some("grpc://127.0.0.1:50152".into());
        lines.clear();
        append_builtin_tools(&mut lines, &c);
        assert!(lines.iter().any(|l| l.starts_with("builtin: verify_derivation")));
    }

    #[test]
    fn source_discipline_forces_search_without_citable_source() {
        assert!(SOURCE_DISCIPLINE.contains("Citable L2 claim"));
        assert!(SOURCE_DISCIPLINE.contains("web_search before answering"));
        assert!(SOURCE_DISCIPLINE.contains("not a verified claim"));
        assert!(SOURCE_DISCIPLINE.contains("admitted=false"));
    }

    #[test]
    fn auth_rejection_classifier_includes_empty_table_only_as_named_prefix() {
        assert!(is_tentacle_auth_rejection("Unauthenticated: INVALID_TOKEN"));
        assert!(is_tentacle_auth_rejection("PermissionDenied: INSUFFICIENT_SCOPE"));
        assert!(is_tentacle_auth_rejection("Unavailable: GATE_AUTH_UNAVAILABLE: empty caller key table"));
        assert!(!is_tentacle_auth_rejection("Unavailable: transport error"));
        assert!(!is_tentacle_auth_rejection("unavailable: GATE_AUTH_UNAVAILABLE lowercase"));
    }

    #[test]
    fn lineage_name_reads_same_line_and_heading_forms() {
        assert_eq!(lineage_name_of("Lineage Name: Kestrel\n"), Some("Kestrel".into()));
        assert_eq!(lineage_name_of("# Lineage Name\nNightjar\n"), Some("Nightjar".into()));
    }
}
