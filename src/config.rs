//! DATA-ONLY — 字段声明 / 默认值 / 常量表，无分支逻辑（7 条 `if`）。
//!
//! 按 `CI-144_形状类CI检查规格.md` §3 的分类：本文件属 DATA-ONLY 档，
//! 不适用 NCLOC 阈值。理由：拆一个 7 条分支的字段表只会制造
//! "配置在东、默认值在西"的漂移面（K-002 同族）。

use serde::{Deserialize, Serialize};

/// Interaction mode of the cognitive loop (ADR-0006): the same Helix with
/// different Mind participation — not three separate minds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
/// ONE VOCABULARY FOR THE CONFIG AND THE WIRE (Cellrix:ADR-0048 §349). The variant names and the wire values had
/// DRIFTED: `rename_all = "snake_case"` gave `drive`/`partner`/`survive` while `mode_wire` gives
/// `driving`/`partner`/`survival` — two of three disagreed, and a config written one way would be read the
/// other. The renames are therefore EXPLICIT, so the config vocabulary and the protocol vocabulary are the
/// same three words by construction. MEASURED SAFE: no shipped config declares a mode today.
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Human drives Anaphase directly; Mind absent (Noop assembly, no
    /// experience written). Harness-style usage.
    #[serde(rename = "driving")]
    Drive,
    /// Helix works with the human as a memory-bearing partner; every turn is
    /// written as an L3 experience (default — Helix's native state).
    #[serde(rename = "partner")]
    Partner,
    /// Mind lives autonomously (sleep/metabolism/recap); Anaphase is its
    /// executor. Reverse drive lands with Mind P10a; enum reserved here.
    #[serde(rename = "survival")]
    Survive,
}

/// THE ONE WIRE VOCABULARY FOR MODES (Cellrix:ADR-0048 §340). It used to exist twice: `ci144` mapped the enum to
/// `driving`/`partner`/`survival` while the panel's `MODES` table keyed on the ENUM NAMES. A payload written
/// with one vocabulary and read with the other reports "mode undeclared" for a mode that IS declared — the
/// exact shape of the wall the reviewer named. One mapping, both ends, and a criterion that compares them.
pub fn mode_wire(mode: Mode) -> &'static str {
    match mode {
        Mode::Drive => "driving",
        Mode::Partner => "partner",
        Mode::Survive => "survival",
    }
}


/// The inverse, so a reader can name a value it did not write (`None` = an unknown value, NAMED as unknown).
pub fn mode_from_wire(value: &str) -> Option<Mode> {
    match value {
        "driving" => Some(Mode::Drive),
        "partner" => Some(Mode::Partner),
        "survival" => Some(Mode::Survive),
        _ => None,
    }
}

impl Default for Mode {
    fn default() -> Self {
        Self::Partner // Helix's native state: a memory-bearing partner
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub anaphase: AnaphaseConfig,
}

/// O-5 (ADR-0023): cognitive-injection budget protocol default — single
/// source for both `Default` and serde-deserialization paths.
pub const DEFAULT_MEMORY_INJECT_CHARS: usize = 800;
pub const DEFAULT_L2_INJECT_CHARS: usize = 1600;
fn default_memory_inject_chars() -> usize { DEFAULT_MEMORY_INJECT_CHARS } pub const DEFAULT_CONTEXT_ENVELOPE_TOKENS: usize = 32000; pub const DEFAULT_CONTEXT_WARN_PERCENT: u8 = 80; fn default_context_envelope_tokens() -> usize { DEFAULT_CONTEXT_ENVELOPE_TOKENS } fn default_context_warn_percent() -> u8 { DEFAULT_CONTEXT_WARN_PERCENT }

/// ADR-0049 D6: session-convergence defaults. `7 天归档隐性 / 半年压缩留存` are the
/// user's stated defaults (intent, not a guess); `enabled` is the OFF SWITCH —
/// turning it off restores the pre-ADR-0049 "last round only" injection.
pub const DEFAULT_CONVERGE_ENABLED: bool = true;
pub const DEFAULT_CONVERGE_HIDE_AFTER_DAYS: u64 = 7;
pub const DEFAULT_CONVERGE_COMPRESS_AFTER_DAYS: u64 = 180;
/// 12, not 24. Measured on the acceptance chain (21 rounds): a cap ABOVE the chain
/// length never elides, so every round added a line and the prompt grew 287 -> 1504
/// chars — heavier, not lighter, i.e. the criterion "not linear in chain length"
/// FAILED at the exact scale it is checked at. A cap that never binds is not a bound.
pub const DEFAULT_CONVERGE_SKELETON_MAX_LINES: usize = 12;
pub const DEFAULT_CONVERGE_SKELETON_LINE_CHARS: usize = 96;
/// D5 的另一半：沉底区的**原位摘要**（gist）字符上限。它是一块**有界**的文本，
/// 覆盖全部沉底轮次；原文仍在沉淀区（事件流），gist 永不替代它。
pub const DEFAULT_CONVERGE_GIST_MAX_CHARS: usize = 400;
fn default_converge_enabled() -> bool { DEFAULT_CONVERGE_ENABLED }
fn default_converge_hide_after_days() -> u64 { DEFAULT_CONVERGE_HIDE_AFTER_DAYS }
fn default_converge_compress_after_days() -> u64 { DEFAULT_CONVERGE_COMPRESS_AFTER_DAYS }
fn default_converge_skeleton_max_lines() -> usize { DEFAULT_CONVERGE_SKELETON_MAX_LINES }
fn default_converge_skeleton_line_chars() -> usize { DEFAULT_CONVERGE_SKELETON_LINE_CHARS }
fn default_converge_gist_max_chars() -> usize { DEFAULT_CONVERGE_GIST_MAX_CHARS }

#[derive(Debug, Clone, Deserialize)]
pub struct AnaphaseConfig {
    pub mind_endpoint: Option<String>,
    pub tentacle_endpoint: Option<String>,
    pub tuck_endpoint: Option<String>,
    /// Path to the Tuck config TOML that is the single source for Tuck's
    /// `audit_path` (non-secret pointer; B17 governance reads it directly).
    pub tuck_config_path: Option<String>,
    pub cellrix_endpoint: Option<String>,
    /// Enable HTTP CAP server for remote debugging
    pub cap_http_enabled: bool,
    /// Listening port for HTTP CAP server
    pub cap_http_port: u16,
    /// Explicit CAP HTTP bind IP literal; `None` = loopback default (ADR-0059).
    #[serde(default)]
    pub cap_http_bind: Option<String>,
    /// Explicit loopback-only local-dev unauthenticated mode; default off (ADR-0059).
    #[serde(default)]
    pub cap_http_allow_unauthenticated: bool,

    // New: LLM HTTP reasoning fields
    pub reasoning_endpoint: Option<String>, pub flowmodus_contract_endpoint: Option<String>,
    pub reasoning_model: Option<String>,
    /// Supplier id that owns `reasoning_api_key` (single-credential boundary).
    /// Optional: when absent, Anaphase resolves it only if exactly one supplier
    /// in the FlowModus contract declares the configured `reasoning_endpoint`.
    #[serde(default)]
    pub reasoning_supplier_id: Option<String>,
    pub reasoning_api_key: Option<String>,
    /// Tuck multi-upstream route tier (`X-Route-Tier` header). Empty = default
    /// upstream (paid/单上游兼容). e.g. "free" for the free API pool.
    pub reasoning_route_tier: Option<String>,
    /// R3 (ADR-0061): `direct` (default, ADR-0056 unchanged) or `tuck`
    /// (per-turn FlowModus routing + strict Tuck endpoint binding).
    #[serde(default)]
    pub reasoning_route_binding: Option<String>,
    /// R3 (ADR-0061): declared allowlist of FlowModus supplier_ids for the
    /// tuck binding. Omitted/empty = `[reasoning_route_tier]`. This is the
    /// ONE allowlist — never synthesized or merged from another source.
    #[serde(default)]
    pub reasoning_allowed_supplier_ids: Option<Vec<String>>,
    pub reasoning_max_tokens: Option<u32>,

    /// 纪元会话笔记路径（P10c T1 强制苏醒/认知脱水）：默认 "session_notes.json"
    pub session_notes_path: Option<String>,

    /// O-3: stage-event trail log path. `None` = default "events.jsonl"
    /// (trail persistence on, cross-restart replay; same pattern as
    /// session_notes_path). Set an explicit path to relocate.
    pub events_log_path: Option<String>,
    /// Reasoning body trace path (ProveTrack join). `None` = trace off (opt-in).
    /// When set, every reasoning round trip (prompt + response) is appended
    /// redacted + truncated to this JSONL file, keyed by the derived job id.
    pub reasoning_trace_path: Option<String>,
    /// Redaction/truncation budget for body records: entries are truncated
    /// to this many chars after redaction. `None` = protocol default 4096.
    pub reasoning_trace_max_chars: Option<usize>,
    /// Extra credential literals to redact (project-specific secrets),
    /// in addition to the built-in shapes (sk- / Bearer / api_key= / ...).
    pub reasoning_redact_patterns: Option<Vec<String>>,
    /// Session event stream directory (ProveTrack turn timeline, ADR-0023).
    /// `None` = stream off (opt-in). When set, every cognitive period
    /// appends its structured events (turn/start, user/message,
    /// context/inject, attempt, tool/call, tool/result, verdict,
    /// turn/end) as one JSONL keyed by the derived job id — the same join
    /// key the body trace and the Tuck audit chain carry.
    #[serde(default)]
    pub session_events_path: Option<String>,
    /// L0 identity source: path to gene_lock.md (Lineage + immutable
    /// principles). None = no identity injection (honest degraded state).
    #[serde(default)]
    pub gene_lock_path: Option<String>,

    /// O-5 (ADR-0023): cognitive-injection budget — memory nodes folded into
    /// the Reasoning prompt, capped at this many chars. 0 = no injection
    /// (pure stateless). Protocol default 800 (ADR-0023).
    #[serde(default = "default_memory_inject_chars")]
    pub memory_inject_chars: usize, #[serde(default = "default_context_envelope_tokens")] pub context_envelope_tokens: usize, #[serde(default = "default_context_warn_percent")] pub context_warn_percent: u8,
    /// ADR-0049 D6: 会话收敛开关。false = 回到"只注入上一轮"（旧行为）。
    #[serde(default = "default_converge_enabled")]
    pub converge_enabled: bool,
    /// 超过这个天数 ⇒ 默认视图隐性（`draft` → `converged`）。存储值优先。
    #[serde(default = "default_converge_hide_after_days")]
    pub converge_hide_after_days: u64,
    /// 冷区留存阈值（本版只登记，不改字节 —— 隐性化≠删除）。
    #[serde(default = "default_converge_compress_after_days")]
    pub converge_compress_after_days: u64,
    /// 骨架行上限：有界性的**旋钮**（注入不随链长增长的唯一保证）。
    #[serde(default = "default_converge_skeleton_max_lines")]
    pub converge_skeleton_max_lines: usize,
    /// 骨架每行字符上限。
    #[serde(default = "default_converge_skeleton_line_chars")]
    pub converge_skeleton_line_chars: usize,
    /// 沉底区 gist 的字符上限（有界为**一块**，不是每轮一行）。
    #[serde(default = "default_converge_gist_max_chars")]
    pub converge_gist_max_chars: usize,
    /// Demo/smoke input for the local run loop (O-5, ADR-0023): CLI `--input`
    /// wins, then this config, then the protocol-default demo task. This is
    /// the demo task source — no literal in main.rs.
    #[serde(default)]
    pub smoke_input: Option<String>,
    /// O-6 (ADR-0024): judge-point backend — `rules` (default, zero tokens)
    /// or `small_llm` (3B-class classifier). Explicit selection, never an
    /// auto router (M3 boundary).
    #[serde(default)]
    pub judge_backend: crate::judge::JudgeBackend,
    /// Judge 3B endpoint (OpenAI-compatible, e.g. Tuck's local llama base
    /// URL). Required only when judge_backend = small_llm.
    #[serde(default)]
    pub judge_endpoint: Option<String>,
    /// Judge 3B model name at the endpoint.
    #[serde(default)]
    pub judge_model: Option<String>,

    /// One-to-one binding state path (2026-09-07). `None` = per-user
    /// convention `$HOME/.cellrix/anaphase-identity.json` (same directory
    /// as the `up` launcher config). 0600; device_id + secret.
    #[serde(default)]
    pub bind_state_path: Option<String>,

    /// run_cycle state-machine constants (candidate E, ADR-0005).
    /// DNA principle 11 (ADR-0002): the five historical literals in
    /// run_cycle.rs now have a config source. Overridable via
    /// config.toml `[anaphase.run_cycle]`.
    #[serde(default)]
    pub run_cycle: RunCycleConfig,
    /// Partner-mode mind-craft parameters (ADR-0022 O-4).
    /// DNA principle 11 (ADR-0002): the adapter literals in
    /// src/adapters/mind.rs now have a config source. Overridable via
    /// config.toml `[anaphase.mind]`.
    #[serde(default)]
    pub mind: MindConfig,

    /// External human-authored knowledge rails (ADR-0018): read-only,
    /// version-frozen citation rails. Overridable via
    /// config.toml `[anaphase.rails]`.
    #[serde(default)]
    pub rails: RailsConfig,
}

/// Rails: external human knowledge rails (心智外铁轨, ADR-0018).
/// Read-only citation asset — Helix may only select an existing edge,
/// never synthesize one. All literals below carry documented defaults
/// (DNA principle 11 / ADR-0002): conservative local budgets, tunable
/// per deployment, never protocol values.
#[derive(Debug, Clone, Deserialize)]
pub struct RailsConfig {
    /// Master switch. When no kb directory exists the index is empty and
    /// the loop is unaffected (fail-open, zero cost).
    #[serde(default = "default_rails_enabled")]
    pub enabled: bool,
    /// Rail root directory (relative to the project root) — points at one
    /// concrete kb (`rails/<kb>/`, e.g. a statutes rail). Point it at a real
    /// kb to replace the bundled demo. Convention: one kb per directory.
    #[serde(default = "default_rails_kb_dir")]
    pub kb_dir: String,
    /// Entry-hit cap for one navigation (retrieval budget; default:
    /// conservative local-LLM context budget, same policy family as
    /// RunCycleConfig.cycle_cap).
    #[serde(default = "default_rails_max_hits")]
    pub max_hits: usize,
    /// Total verbatim bytes injected per cycle (context budget; default:
    /// conservative local-LLM window slice, tunable per model).
    #[serde(default = "default_rails_max_inject")]
    pub max_inject_bytes: usize,
}

fn default_rails_enabled() -> bool {
    true
}

fn default_rails_kb_dir() -> String {
    "knowledge_base/rails/demo".to_string()
}

fn default_rails_max_hits() -> usize {
    3
}

fn default_rails_max_inject() -> usize {
    4096
}

impl Default for RailsConfig {
    fn default() -> Self {
        Self {
            enabled: default_rails_enabled(),
            kb_dir: default_rails_kb_dir(),
            max_hits: default_rails_max_hits(),
            max_inject_bytes: default_rails_max_inject(),
        }
    }
}

/// run_cycle state-machine constants (candidate E, ADR-0005).
///
/// Previously hardcoded in `src/run_cycle.rs` (`0.7/0.3/0.2`,
/// `"left_brain"`, `p_death > 0.7`, `"echo"`, `0..7`) — this struct is now
/// their single source (DNA principle 11 / ADR-0002). Defaults are the
/// documented protocol values; `config.toml` may override each one.
#[derive(Debug, Clone, Deserialize)]
pub struct RunCycleConfig {
    /// PreAssessment default amygdala vector (heliotropism, pulse, vigilance).
    pub amygdala_default_vector: (f64, f64, f64),
    /// Reasoning mode label passed to the ReasoningAdapter.
    pub reasoning_mode: String,
    /// ReflexCheck soft-reflex block threshold (p_death above -> blocked).
    pub soft_reflex_threshold: f64,
    /// Legacy Execution placeholder command when no real tool is resolved.
    pub execution_placeholder: String,
    /// run_cycle loop cap (prevents infinite cognitive cycles).
    /// Max periods a caller loop may run per interaction (ADR-0016 D1:
    /// run_cycle is a single-period primitive; this bounds the caller's loop).
    /// Source: conservative local-LLM context-budget default — the original
    /// design feared infinite loops and context growth (local endpoints are
    /// resource-constrained); tune per model window, never a protocol value.
    pub cycle_cap: usize,
    /// Interaction mode (ADR-0006): Drive (no Mind) / Partner (default,
    /// with Mind + episode lifecycle) / Survive (Mind autonomous, reserved).
    #[serde(default)]
    /// `None` = the run DECLARED no mode. It must stay `None` all the way into the payload: substituting
    /// `Mode::default()` here is the defect the reviewer named (a default claiming to be declared), and the
    /// panel's `undeclared` state exists for this value (Cellrix:ADR-0048 §345/§343).
    pub mode: Option<Mode>,
    /// P10d (helix-mind:ADR-0032): wake-up check on each interaction cycle. Mind never
    /// self-wakes; Anaphase looks at the agenda per cycle (elastic window
    /// limits frequency — no daemon yet, honest).
    #[serde(default = "default_wakeup_enabled")]
    pub wakeup_enabled: bool,
    /// P10d (helix-mind:ADR-0032): peak-congestion window width for jittered alarms
    /// (minutes). 0 = off (strict due for all). Human config default 60.
    #[serde(default = "default_wakeup_jitter")]
    pub wakeup_jitter_minutes: u32,
    /// P10d (helix-mind:ADR-0032): alarm actions Anaphase knows how to execute — each
    /// value maps 1:1 to a helix_consolidate kind. Protocol default:
    /// "hibernate" (sleep review chain, P10c). Unknown actions are acked
    /// done with a warning (released, never deadlocked).
    #[serde(default = "default_wakeup_actions")]
    pub wakeup_actions: Vec<String>,
    /// Reasoning empty-reply retry (ADR-0034): thinking shares the output
    /// token budget with the answer; when the budget starves the reply to
    /// empty (thinking ate max_tokens), retry with a direct-answer directive
    /// that frees the budget from thinking. 0 = never retry. Protocol
    /// default 1 — bounded and conservative, never a retry storm.
    #[serde(default = "default_empty_reply_retries")]
    pub empty_reply_retries: u32,
    /// **发送失败的重试次数**（2026-12-11 实测）：本机走代理（`198.18.x.x` fake-IP），
    /// TLS 握手偶发 `SSL_ERROR_SYSCALL` ⇒ 请求根本没出去。这类失败**重试一次通常就好**，
    /// 且与"空回复"是**两种原因**，不能共用预算。默认 1（有界，不起风暴）。
    #[serde(default = "default_send_error_retries")]
    pub send_error_retries: u32,
    /// Tool follow-up rounds (2026-09-17): after a tool runs, Reflection asks
    /// the model to answer from the evidence. The model sometimes answers with
    /// ANOTHER tool plan instead (usually a refined query). That plan used to be
    /// accepted as the reply verbatim, so the user saw raw `{"calls":[...]}`
    /// JSON while the verdict still read Met (the `answer.delivered` criterion
    /// checks the TOOL's return, not the user's answer). When the follow-up
    /// plan asks for calls that have not run yet, execute them and finalize
    /// again — up to this many extra rounds. 0 = never follow up (a follow-up
    /// plan then degrades to the honest evidence echo). Protocol default 1:
    /// bounded and conservative, the same shape as `empty_reply_retries`.
    #[serde(default = "default_tool_followup_rounds")]
    pub tool_followup_rounds: u32,
}

fn default_tool_followup_rounds() -> u32 {
    1
}

fn default_wakeup_enabled() -> bool {
    true
}

fn default_wakeup_jitter() -> u32 {
    60
}

fn default_wakeup_actions() -> Vec<String> {
    vec!["hibernate".into()]
}

fn default_send_error_retries() -> u32 {
    1
}

fn default_empty_reply_retries() -> u32 {
    /* **2 次**（2026-12-11）：实测推理模型会把输出预算花在思考上、正文为空；
     * 1 次重试仍偶发空答（真链复现过）。ADR-0034 的"有界重试"允许适度放宽，
     * 上限由该配置控制，仍是有界的。 */
    2
}

impl Default for RunCycleConfig {
    fn default() -> Self {
        Self {
            amygdala_default_vector: (0.7, 0.3, 0.2), // positive, calm, relaxed
            reasoning_mode: "left_brain".to_string(),
            soft_reflex_threshold: 0.7,
            execution_placeholder: "echo".to_string(),
            cycle_cap: 7,
            mode: None, // undeclared until a config says otherwise: no default may pose as a choice
            wakeup_enabled: true,
            wakeup_jitter_minutes: 60,
            wakeup_actions: vec!["hibernate".into()],
            empty_reply_retries: 1,
            send_error_retries: 1,
            tool_followup_rounds: 1,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            anaphase: AnaphaseConfig::default(),
        }
    }
}

impl Default for AnaphaseConfig {
    fn default() -> Self {
        Self {
            mind_endpoint: None,
            tentacle_endpoint: None,
            tuck_endpoint: None,
            tuck_config_path: None,
            bind_state_path: None,
            cellrix_endpoint: None,
            cap_http_enabled: false,
            cap_http_port: 50061,
            cap_http_bind: None,
            cap_http_allow_unauthenticated: false,

            reasoning_endpoint: None, flowmodus_contract_endpoint: None,
            reasoning_model: None,
            reasoning_supplier_id: None,
            reasoning_api_key: None,
            reasoning_route_tier: None,
            reasoning_route_binding: None,
            reasoning_allowed_supplier_ids: None,
            reasoning_max_tokens: None,

            session_notes_path: None,
            events_log_path: None,
            reasoning_trace_path: None,
            reasoning_trace_max_chars: None,
            reasoning_redact_patterns: None,
            session_events_path: None,
            gene_lock_path: None,
            memory_inject_chars: DEFAULT_MEMORY_INJECT_CHARS, context_envelope_tokens: DEFAULT_CONTEXT_ENVELOPE_TOKENS, context_warn_percent: DEFAULT_CONTEXT_WARN_PERCENT,
            converge_enabled: DEFAULT_CONVERGE_ENABLED,
            converge_hide_after_days: DEFAULT_CONVERGE_HIDE_AFTER_DAYS,
            converge_compress_after_days: DEFAULT_CONVERGE_COMPRESS_AFTER_DAYS,
            converge_skeleton_max_lines: DEFAULT_CONVERGE_SKELETON_MAX_LINES,
            converge_skeleton_line_chars: DEFAULT_CONVERGE_SKELETON_LINE_CHARS,
            converge_gist_max_chars: DEFAULT_CONVERGE_GIST_MAX_CHARS,
            smoke_input: None,
            judge_backend: crate::judge::JudgeBackend::default(),
            judge_endpoint: None,
            judge_model: None,
            run_cycle: RunCycleConfig::default(),
            rails: RailsConfig::default(),
            mind: MindConfig::default(),
        }
    }
}

/// Load configuration from config.toml or return defaults (Noop mode)
pub fn load_config() -> Result<Config, Box<dyn std::error::Error>> {
    // Config path: env override (12-factor) > repo-relative default (cwd =
    // anaphase-helix). `up` injects the absolute path so child processes
    // (cockpit stdio agent) load the same config from any working dir.
    let path = std::env::var("ANAPHASE_CONFIG")
        .unwrap_or_else(|_| "config.toml".to_string());
    match std::fs::read_to_string(&path) {
        Ok(content) => {
            // 退役键的**具名提示**（不静默）：M5 移除了 FlowModus 转发面，
            // 旧配置里若仍写 `flowmodus_endpoint`，这里说清楚它不会生效。
            if content.contains("flowmodus_endpoint") {
                eprintln!(
                    "⛔ 配置里有 `flowmodus_endpoint`，但该转发面已于 M5 退役 ⇒ 该键被忽略；\
                     需要上游请配 reasoning_endpoint"
                );
            }
            let config: Config = toml::from_str(&content)?;
            Ok(apply_env_overrides(config))
        }
        Err(_) => {
            // config.toml not found, use Noop mode
            Ok(Config::default())
        }
    }
}

/// Environment overrides on top of config.toml (12-factor, candidate G-4
/// bootstrap: `up` spawns Anaphase with `ANAPHASE_TENTACLE_ENDPOINT` so the
/// deterministic execution channel is injected without touching config.toml
/// — no concurrent file writes, reversible, explicit).
///
/// Env vars win over the file: the launcher is the caller, the file is the
/// base state. Unknown/empty env values are ignored (fail-open).
fn apply_env_overrides(mut config: Config) -> Config {
    // Endpoint overrides, table-driven (ADR-0045).
    //
    // `config.rs` is declared DATA-ONLY and ratcheted, so the override surface
    // must grow as **rows, not as branches**: completing it (tuck / flowmodus /
    // cellrix were missing) used to cost one `if let` pair per field, which both
    // blew the branch budget and re-wrote the same three lines six times.
    // One closure, two branches, however many endpoints follow.
    //
    // A launcher can only be the chain's single source of truth if EVERY
    // endpoint is declarable from outside `config.toml` — which is gitignored,
    // so a rebuilt config silently lost `tuck_endpoint` (audit leg + fail-closed
    // gate) with no channel to supply it.
    let cfg = &mut config.anaphase;
    let mut take = |field: &mut Option<String>, var: &str| {
        if let Some(v) = std::env::var(var).ok().filter(|v| !v.is_empty()) {
            *field = Some(v);
        }
    };
    take(&mut cfg.tentacle_endpoint, "ANAPHASE_TENTACLE_ENDPOINT");
    take(&mut cfg.reasoning_endpoint, "ANAPHASE_REASONING_ENDPOINT");
    take(&mut cfg.mind_endpoint, "ANAPHASE_MIND_ENDPOINT");
    take(&mut cfg.tuck_endpoint, "ANAPHASE_TUCK_ENDPOINT");
    take(&mut cfg.tuck_config_path, "ANAPHASE_TUCK_CONFIG");
    take(&mut cfg.cellrix_endpoint, "ANAPHASE_CELLRIX_ENDPOINT");
    // The white-box trail (ADR-0023 ProveTrack timeline). Without it every
    // period produces no event stream, so the panel's trajectory has nothing to
    // show and the two event-replay suites have no fixtures to read.
    take(&mut cfg.session_events_path, "ANAPHASE_SESSION_EVENTS_PATH");
    // d-machine-absolute-paths：`gene_lock_path` 是最后一条**活配置里的绝对路径**。
    // 给它一个 env 通道，换机时不必改提交进仓的 config.toml（12-factor 的做法：
    // 环境相关的值从环境来，仓里的值只是本机默认）。
    take(&mut cfg.gene_lock_path, "ANAPHASE_GENE_LOCK_PATH");
    // The model is a CONFIG field, not a request field — measured 2026-09-24: a
    // turn driven with `{"model":"mock-chat-1"}` ignored it and ran with
    // `model: null`, which impasses BEFORE any upstream call. So the model needs
    // a declarable surface for the same reason every endpoint does: config.toml
    // is gitignored, and a rebuilt machine silently loses the field.
    take(&mut cfg.reasoning_model, "ANAPHASE_REASONING_MODEL");
    take(&mut cfg.reasoning_supplier_id, "ANAPHASE_REASONING_SUPPLIER_ID");
    take(&mut cfg.reasoning_api_key, "ANAPHASE_REASONING_API_KEY");
    take(&mut cfg.flowmodus_contract_endpoint, "ANAPHASE_FLOWMODUS_CONTRACT_ENDPOINT");
    config
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_config() -> Config {
        Config {
            anaphase: AnaphaseConfig {
                mind_endpoint: None,
                    tentacle_endpoint: None,
                tuck_endpoint: None,
                tuck_config_path: None,
                bind_state_path: None,
                cellrix_endpoint: None,
                cap_http_enabled: true,
                cap_http_port: 50061,
                cap_http_bind: None,
                cap_http_allow_unauthenticated: false,
                reasoning_endpoint: None, flowmodus_contract_endpoint: None,
                reasoning_model: None,
                reasoning_supplier_id: None,
                reasoning_api_key: None,
                reasoning_route_tier: None,
                reasoning_route_binding: None,
                reasoning_allowed_supplier_ids: None,
                reasoning_max_tokens: None,
                session_notes_path: None,
                events_log_path: None,
                reasoning_trace_path: None,
                reasoning_trace_max_chars: None,
                reasoning_redact_patterns: None,
                session_events_path: None,
                gene_lock_path: None,
                memory_inject_chars: DEFAULT_MEMORY_INJECT_CHARS, context_envelope_tokens: DEFAULT_CONTEXT_ENVELOPE_TOKENS, context_warn_percent: DEFAULT_CONTEXT_WARN_PERCENT,
            converge_enabled: DEFAULT_CONVERGE_ENABLED,
            converge_hide_after_days: DEFAULT_CONVERGE_HIDE_AFTER_DAYS,
            converge_compress_after_days: DEFAULT_CONVERGE_COMPRESS_AFTER_DAYS,
            converge_skeleton_max_lines: DEFAULT_CONVERGE_SKELETON_MAX_LINES,
            converge_skeleton_line_chars: DEFAULT_CONVERGE_SKELETON_LINE_CHARS,
            converge_gist_max_chars: DEFAULT_CONVERGE_GIST_MAX_CHARS,
                smoke_input: None,
                judge_backend: crate::judge::JudgeBackend::default(),
                judge_endpoint: None,
                judge_model: None,
                run_cycle: RunCycleConfig {
                    amygdala_default_vector: (0.7, 0.3, 0.2),
                    reasoning_mode: "left_brain".into(),
                    soft_reflex_threshold: 0.7,
                    execution_placeholder: "echo".into(),
                    cycle_cap: 7,
                    mode: None,
                    wakeup_enabled: true,
                    wakeup_jitter_minutes: 60,
                    empty_reply_retries: 1,
                    send_error_retries: 1,
                    tool_followup_rounds: 1,
                    wakeup_actions: vec!["hibernate".into()],
                },
                rails: RailsConfig::default(),
                mind: MindConfig::default(),
            },
        }
    }

    // Env vars are process-global: tests that touch them must be serialized
    // (Rust runs tests in parallel threads by default; a shared env would
    // race). One lock guards all env-mutating tests.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn env_override_wins_over_base() {
        let _g = ENV_LOCK.lock().unwrap();
        unsafe { std::env::set_var("ANAPHASE_TENTACLE_ENDPOINT", "http://127.0.0.1:50051"); }
        let c = apply_env_overrides(base_config());
        assert_eq!(c.anaphase.tentacle_endpoint.as_deref(), Some("http://127.0.0.1:50051"));
    }

    #[test]
    fn empty_env_value_is_ignored_fail_open() {
        let _g = ENV_LOCK.lock().unwrap();
        unsafe { std::env::set_var("ANAPHASE_TENTACLE_ENDPOINT", ""); }
        let c = apply_env_overrides(base_config());
        assert_eq!(c.anaphase.tentacle_endpoint, None);
    }

    #[test]
    fn mind_env_override_applies() {
        let _g = ENV_LOCK.lock().unwrap();
        unsafe { std::env::set_var("ANAPHASE_MIND_ENDPOINT", "http://127.0.0.1:50052"); }
        let c = apply_env_overrides(base_config());
        assert_eq!(c.anaphase.mind_endpoint.as_deref(), Some("http://127.0.0.1:50052"));
    }

    #[test]
    fn reasoning_env_override_applies() {
        let _g = ENV_LOCK.lock().unwrap();
        unsafe { std::env::set_var("ANAPHASE_REASONING_ENDPOINT", "http://127.0.0.1:19999"); }
        let c = apply_env_overrides(base_config());
        assert_eq!(c.anaphase.reasoning_endpoint.as_deref(), Some("http://127.0.0.1:19999"));
    }

}

/// Partner-mode mind-craft adapter parameters (ADR-0022 O-4).
///
/// DNA principle 11 (ADR-0002): every adapter literal now has a single
/// source — this config. Defaults are the protocol defaults defined in
/// ADR-0022 (was inline literals in `src/adapters/mind.rs`); overridable
/// via config.toml `[anaphase.mind]`.
///
/// Deliberately excluded (derived / protocol state, not tunable):
/// - heliotropism = 0.0 — P10a unimplemented neutral value (ADR-0022)
/// - impasse_depth = 0 — cycle-start impasse (derived from "cycle begins")
/// - complexity clamp 0..=3 — cognitive-mode state range (proto contract)
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct MindConfig {
    /// EnergyContext token budget for the cognitive cycle.
    pub token_budget: u64,
    /// EnergyContext latency budget (ms) for the retrieval.
    pub latency_limit_ms: u64,
    /// EnergyContext pulse (arousal, 0..1).
    pub pulse: f64,
    /// EnergyContext vigilance (0..1).
    pub vigilance: f64,
    /// EnergyContext familiarity (0..1).
    pub familiarity: f64,
    /// System load above which expensive exogenous search is suppressed.
    pub high_load: f64,
    /// Query char-count at or below which budget tier is Endogenous.
    pub short_query: usize,
    /// Query char-count at or above which budget tier is ExogenousRequired.
    pub long_query: usize,
    /// Query char-count at or below which mode falls back to Skilled.
    pub skilled_len: usize,
    /// Query char-count below which mode falls back to Anchor (>= skilled_len).
    pub anchor_len: usize,
    /// System-probe failure fallback (neutral load, 0..1).
    pub probe_fallback: f64,
    /// Explore-semantics keywords (hit -> exploratory query).
    pub explore_keywords: Vec<String>,
    /// P10a (helix-mind:ADR-0031): cognitive craft process+mode pairs (protocol
    /// default — deterministic zero-token thinking before the LLM). Source
    /// for the craft trigger literal (DNA principle 11). Consumed INSIDE
    /// GrpcMindAdapter — the loop only asks "should I think", the Mind side
    /// decides "how to think" (按需驱动, helix-mind:ADR-0031).
    pub craft_steps: Vec<(String, String)>,
    /// Craft global constraints (MSC schema), protocol default.
    pub craft_constraints: String,
    /// P4 L2 claims: max citable claim briefs requested for prompt injection.
    pub l2_claim_limit: u32,
    /// Separate prompt budget for the deterministic L2 claim block.
    pub l2_inject_chars: usize,
}

impl Default for MindConfig {
    fn default() -> Self {
        Self {
            token_budget: 1000,
            latency_limit_ms: 500,
            pulse: 0.3,
            vigilance: 0.2,
            familiarity: 0.5,
            high_load: 0.8,
            short_query: 4,
            long_query: 60,
            skilled_len: 10,
            anchor_len: 40,
            probe_fallback: 0.5,
            craft_steps: vec![
                ("structural".into(), "skilled".into()),
                ("critical".into(), "anchored".into()),
            ],
            craft_constraints: "deterministic only, no speculation".into(),
            l2_claim_limit: 3,
            l2_inject_chars: DEFAULT_L2_INJECT_CHARS,
            explore_keywords: vec![
                "探索".into(),
                "研究".into(),
                "发现".into(),
                "创意".into(),
                "头脑风暴".into(),
                "未知".into(),
                "可能性".into(),
                "explore".into(),
                "research".into(),
                "brainstorm".into(),
                "imagine".into(),
            ],
        }
    }
}

/// codex 契约的默认位置（K16-M13）：显式 env 之外，依次试 CWD 与可执行文件附近。
pub fn default_codex_path() -> String {
    const REL: &str = "knowledge_base/fixture-codex.json";
    let near = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf()));
    let mut c = vec![std::path::PathBuf::from(REL)];
    if let Some(d) = near { c.push(d.join(REL)); c.push(d.join("../../").join(REL)); }
    c.iter().find(|p| p.exists()).map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| REL.to_string())
}
