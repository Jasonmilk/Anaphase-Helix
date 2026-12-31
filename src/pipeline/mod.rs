//! M1 deterministic pipeline (ADR-0003).
//!
//! Single-pass, replayable pipeline with six independent stages — no giant
//! `run()` blob (ADR-0003 decision 11 / v2.3 Δ17):
//!
//! | stage | fn | kind |
//! |---|---|---|
//! | 1. parse LLM calls | `contract::parse_llm_calls` | pure |
//! | 2. assemble tt_job | `Pipeline::assemble_tt_job` | pure |
//! | 3. gRPC execute | `Pipeline::execute_calls` | IO (Tentacle) |
//! | 4. evidence record | `Pipeline::record_evidence` | in-memory (serialized by caller) |
//! | 5. criteria check | `Pipeline::check_results` | pure |
//! | 6. verdict ledger | `Pipeline::build_verdict` | in-memory (serialized by caller) |
//!
//! File IO (writing evidence.jsonl / ledger.jsonl) is the caller's job — the
//! pipeline owns the state machine + serialization, keeping it replayable.

use crate::adapters::tentacle::{GrpcTentacleAdapter, TentacleCallerCredential};
use crate::contract::{derive_seen_bloom, parse_llm_calls, Call, TtJob};
use crate::criteria::{run_for_expect, CheckReport, RuleParams};
use crate::evidence::{EvidenceRecord, EvidenceStore};
use crate::ledger::{Clock, Ledger, LedgerRecord, SystemClock, VerdictStatus};
use crate::security::{GateCheck, GateVerdict, SecurityGate};
use serde::Deserialize;
use std::sync::Arc;

/// Retry scheduling policy (from fixture-codex.json).
#[derive(Debug, Clone, Deserialize)]
pub struct RetryPolicy {
    pub base_delay_secs: u64,
}

/// Pipeline configuration, loaded from `knowledge_base/fixture-codex.json`.
#[derive(Debug, Clone)]
pub struct PipelineConfig {
    pub rules: RuleParams,
    pub retry_policy: RetryPolicy,
    /// Event-ring capacity (stage events, ADR-0019). Loaded from the codex
    /// contract — conservative in-memory budget, not a literal.
    pub events_cap: usize,
    /// 送给安全门的调用方 scope（2026-12-03）。缺省 = 本 crate 名（一个可核的事实，
    /// 不是猜的部署名）；配置可覆盖。**空串 ⇒ 不声明**，门按 `default_action` 判。
    pub caller_scope: String,
}

#[derive(Debug, Deserialize)]
struct Codex {
    rules: RuleParams,
    retry_policy: RetryPolicy,
    #[serde(default = "default_events_cap")]
    events_cap: usize,
    /// 可选：覆盖送给安全门的 scope（缺省 = crate 名）。
    #[serde(default)]
    caller_scope: Option<String>,
}

fn default_events_cap() -> usize {
    1024
}

impl PipelineConfig {
    /// Load rules + retry policy from the codex contract file (zero hardcoding).
    pub fn from_codex(path: &str) -> Result<Self, String> {
        let content = std::fs::read_to_string(path).map_err(|e| format!("read codex {path}: {e}"))?;
        let codex: Codex = serde_json::from_str(&content).map_err(|e| format!("parse codex {path}: {e}"))?;
        Ok(Self {
            rules: codex.rules,
            retry_policy: codex.retry_policy,
            events_cap: codex.events_cap,
            /* 缺省取 crate 名（"anaphase"）：这是**可核的事实**，不是猜的部署名；
             * 部署方可用 codex 的 `caller_scope` 覆盖（见 `Codex`）。 */
            caller_scope: codex.caller_scope.unwrap_or_else(|| env!("CARGO_PKG_NAME").to_string()),
        })
    }
}

/// Input to one pipeline run. `job_id` / `created_at` are caller-supplied
/// (envelope assembled by the pipeline, ADR-0003 decision 5). `identity_labels`
/// are caller-identity labels forwarded to Tentacle for audit / disclosure
/// (ADR-0004); BTreeMap keeps the input deterministic.
pub struct PipelineInput {
    pub job_id: String,
    pub created_at: String,
    pub llm_content: String,
    pub identity_labels: std::collections::BTreeMap<String, String>,
}

/// Result of one pipeline run.
#[derive(Debug, Clone)]
pub struct PipelineOutcome {
    pub job_id: String,
    pub evidence_ids: Vec<String>,
    pub check_reports: Vec<CheckReport>,
    pub verdict: VerdictStatus,
    pub retry_due: Option<u64>,
}

pub struct Pipeline {
    pub tentacle: GrpcTentacleAdapter,
    pub config: PipelineConfig,
    pub evidence: EvidenceStore,
    pub ledger: Ledger,
    /// Optional security gate (ADR-0008 D'-2). `None` = legacy behavior.
    pub security_gate: Option<Arc<dyn SecurityGate>>,
    /// Stage event ring (ADR-0019): append-only process record. Shared with
    /// the HTTP projection so consumers can pull incrementally (`after(seq)`).
    pub events: std::sync::Arc<std::sync::Mutex<crate::events::EventRing>>,
    /// 本轮检索索引 `(id, when)`：只给内置工具 `memory_when`，不进 prompt。
    pub memory_index: Vec<(String, Option<String>, String)>,
    /// Injected MemoryAdapter for the `lodestone` builtin tool (2026-12-17).
    /// The Mind store owns the card, validation and sign journal; this is only
    /// the transport. None = legacy pipeline/tests: the tool returns unavailable.
    pub lodestone: Option<Arc<dyn crate::adapters::MemoryAdapter>>,
}

/// 内置工具 `memory_when` 的答案（纯函数）：有时间给真时间，没有写 null，不编。
pub fn memory_when_answer(index: &[(String, Option<String>, String)], args: &serde_json::Value) -> serde_json::Value {
    let asked = args.get("ids").and_then(|v| v.as_array());
    let row = |(id, when, snip): &(String, Option<String>, String)| serde_json::json!({ "id": id, "when": when, "snippet": snip });
    let mut rows: Vec<serde_json::Value> =
        index.iter().filter(|(id, _, _)| asked.map_or(true, |a| a.iter().any(|x| x.as_str() == Some(id.as_str())))).map(row).collect();
    if rows.is_empty() && asked.is_some() {
        rows = index.iter().take(20).map(row).collect();
    }
    serde_json::json!({ "nodes": rows, "available_ids": index.iter().take(20).map(|(id, _, _)| id.as_str()).collect::<Vec<_>>(), "scope": "this_round_retrieval", "note": "只覆盖本轮检索命中；未命中不等于没记过" })
}

/// Named `blocked` reason for a non-permitting gate verdict (SD-01 contract §2.2).
///
/// `HitlRequired` keeps its own name: "ask a human" is only ever an explicit
/// `hitl_required` decision, never a 401/403/5xx fallback.
fn blocked_reason(verdict: &GateVerdict) -> String {
    verdict.blocked_reason()
}

impl Pipeline {
    pub fn new(tentacle: GrpcTentacleAdapter, clock: Box<dyn Clock>, config: PipelineConfig) -> Self {
        // The clock lives in the ledger; the pipeline reads it via the ledger
        // so a single injectable time source drives the whole run.
        let ledger = Ledger::new(clock);
        let events_cap = config.events_cap;
        Self {
            tentacle,
            config,
            evidence: EvidenceStore::new(),
            ledger,
            security_gate: None,
            events: std::sync::Arc::new(std::sync::Mutex::new(crate::events::EventRing::new(events_cap))),
            memory_index: Vec::new(), // 由 run_cycle 在执行前填入（id → when）
            lodestone: None,
        }
    }

    /// 把本轮记忆索引交给内置工具（`memory_when`）。**只存索引**，不存正文。
    pub fn with_memory_index(mut self, index: Vec<(String, Option<String>, String)>) -> Self {
        self.memory_index = index;
        self
    }

    /// Inject a security gate (ADR-0008). `None` restores legacy behavior.
    pub fn with_security_gate(mut self, gate: Option<Arc<dyn SecurityGate>>) -> Self {
        self.security_gate = gate;
        self
    }

    /// Emit one stage event (ADR-0019). Timestamp comes from the ledger's
    /// injected clock — the same deterministic time source drives the whole run.
    pub fn emit_event(&self, trace_id: &str, stage: u8, phase: &str, detail: &str) {
        let ts = crate::ledger::unix_secs_to_rfc3339(self.ledger.clock_now());
        self.events.lock().unwrap().emit(&ts, trace_id, stage, phase, detail);
    }

    // ---- stage 2: pure ----

    /// Assemble the tt_job envelope around the LLM-produced calls.
    pub fn assemble_tt_job(job_id: &str, created_at: &str, calls: Vec<Call>) -> TtJob {
        TtJob { job_id: job_id.to_string(), created_at: created_at.to_string(), calls }
    }

    /// I7 (§13.3): record whether a gate exists at all — "none" is a fact, not silence.
    /// Presence only; no verdict is produced here and no decision changes.
    pub fn gate_presence(&self) -> String {
        // I7 ("no gate installed must not look like a gate that passed") is a claim about
        // honesty, and on 2026-11-01 the fact underneath it moved: the irreversible
        // families got a real gate at the execution point. A two-valued record would now
        // lie in the OPPOSITE direction -- `gate=none` while a partial door stands -- and
        // a reader who believes it installs a second door. So: none / partial / full.
        match (&self.security_gate, crate::irreversible::GATE_WIRED) {
            (Some(g), _) => format!("gate=full({})", std::any::type_name_of_val(g.as_ref())),
            (None, true) => "gate=partial(irreversible-only)".to_string(),
            (None, false) => "gate=none".to_string(),
        }
    }

    // ---- stage 3: IO (gRPC) ----

    /// Execute every call against Tentacle, returning one evidence record each.
    /// trace_id is derived as `{job_id}#{index}` (deterministic, ADR-0003).
    /// identity_labels are forwarded per job (ADR-0004).
    pub async fn execute_calls(
        &mut self,
        job: &TtJob,
        identity_labels: &std::collections::BTreeMap<String, String>,
    ) -> Result<Vec<EvidenceRecord>, String> {
        let mut records = Vec::with_capacity(job.calls.len());
        self.emit_event(&job.job_id, 3, "begin", &format!("calls={}", job.calls.len())); // 一阶段一行
        for (i, call) in job.calls.iter().enumerate() {
            let (params, trace_id) =
                (serde_json::to_string(&call.args).map_err(|e| format!("serialize args: {e}"))?, format!("{}#{i}", job.job_id));

            // I7 (§13.3): "no gate installed" must not look like a gate that passed.
            self.emit_event(&job.job_id, 3, "gate", &self.gate_presence());
            if call.tool == "memory_when" {
                records.push(EvidenceRecord::new(
                    &job.job_id,
                    i as u32,
                    "memory_when",
                    crate::contract::Expect::Ok,
                    true,
                    &memory_when_answer(&self.memory_index, &serde_json::json!(call.args)).to_string(),
                    0,
                ));
                continue;
            }
            /* Lodestone builtin (2026-12-17): the model chooses the semantic
             * move; the Mind store validates and executes the deterministic op
             * (add_lode/absorb/converge/self_sign/compress/move_pointer).
             * The transport is the MemoryAdapter; no new port or tool registry
             * entry is needed. Errors are normal evidence (ok=false), so the
             * model can see and correct a refused transition. */
            if call.tool == "memory_search" {
                let started = std::time::Instant::now();
                let outcome = match self.lodestone.clone() {
                    Some(m) => m.memory_search(&serde_json::json!(call.args)).await,
                    None => Err("memory_search unavailable: no memory adapter on this pipeline".to_string()),
                };
                let (ok, data) = match outcome {
                    Ok(v) => (true, v.to_string()),
                    Err(e) => (false, serde_json::json!({ "error": e }).to_string()),
                };
                records.push(EvidenceRecord::new(
                    &job.job_id,
                    i as u32,
                    "memory_search",
                    call.expect.clone().unwrap_or(crate::contract::Expect::Ok),
                    ok,
                    &data,
                    started.elapsed().as_millis() as u64,
                ));
                self.emit_event(&job.job_id, 3, "end", &format!("memory_search {}", if ok { "ok" } else { "err" }));
                continue;
            }
            if call.tool == "lodestone" {
                let started = std::time::Instant::now();
                let outcome = match self.lodestone.clone() {
                    Some(m) => m.lodestone(&serde_json::json!(call.args)).await,
                    None => Err("lodestone unavailable: no memory adapter on this pipeline".to_string()),
                };
                let (ok, data) = match outcome {
                    Ok(v) => (true, v.to_string()),
                    Err(e) => (false, serde_json::json!({ "error": e }).to_string()),
                };
                records.push(EvidenceRecord::new(
                    &job.job_id,
                    i as u32,
                    "lodestone",
                    call.expect.clone().unwrap_or(crate::contract::Expect::Ok),
                    ok,
                    &data,
                    started.elapsed().as_millis() as u64,
                ));
                self.emit_event(&job.job_id, 3, "end", &format!("lodestone {}", if ok { "ok" } else { "err" }));
                continue;
            }
            if call.tool == "verify_derivation" {
                let started = std::time::Instant::now();
                let outcome = match self.lodestone.clone() {
                    Some(m) => m.verify_derivation(&serde_json::json!(call.args)).await,
                    None => Err("verify_derivation unavailable: no memory adapter on this pipeline".to_string()),
                };
                let (ok, data) = match outcome {
                    Ok(v) => (true, v.to_string()),
                    Err(e) => (false, serde_json::json!({ "error": e }).to_string()),
                };
                records.push(EvidenceRecord::new(
                    &job.job_id,
                    i as u32,
                    "verify_derivation",
                    call.expect.clone().unwrap_or(crate::contract::Expect::Ok),
                    ok,
                    &data,
                    started.elapsed().as_millis() as u64,
                ));
                self.emit_event(&job.job_id, 3, "end", &format!("verify_derivation {}", if ok { "ok" } else { "err" }));
                continue;
            }

            // Security gate before execution (ADR-0008 D'-2). Every non-permitting
            // verdict blocks the call and writes a `blocked` ledger record with a
            // named reason — the action never reaches Tentacle.
            let block_reason = match &self.security_gate {
                Some(gate) => {
                    let verdict = gate
                        .check(&GateCheck {
                            job_id: job.job_id.clone(),
                            index: i as u32,
                            tool: call.tool.clone(),
                            args_json: params.clone(),
                            scope: self.config.caller_scope.clone(),
                            identity_labels: identity_labels.clone(),
                        })
                        .await;
                    if verdict.permits() {
                        None
                    } else {
                        Some(blocked_reason(&verdict))
                    }
                }
                // B7: **no gate is not permission.** A call that would have been gated
                // must not proceed merely because nobody configured a door-keeper — that
                // is exactly how the production path ran ungated (K-044: `None` read as
                // "legacy behaviour" while meaning "no door"). The escape hatch is
                // explicit: install `PermissiveGate`.
                //
                // High-risk is decided by the local classifier, and that choice is
                // deliberate: it is the *weakest* judgement available to us (B4 records
                // how weak), so it under-blocks rather than over-blocks. Low-risk calls
                // keep the legacy behaviour this ADR promised.
                //
                // THE SURFACE IS THE CALL, NOT THE NAME (Cellrix:ADR-0048 §213): measured, a name-only
                // judgement intervenes on 0/12 realistic dangerous calls, because the danger is in
                // `args` while the name is neutral — and the name is chosen by the LLM. `params` is
                // already serialized above for this very call, so this costs nothing new.
                None => crate::hitl::HITLApprover::is_high_risk_call(&call.tool, &params).then(|| {
                    /* THE REASON DOES NOT NAME ITS TRIGGER (§216 ⑤): printing the tool or the field
                     * that fired tells an adaptive adversary which name to change next. It states
                     * the capability position instead. */
                    crate::hitl::HITLApprover::capability_undeclared_reason().to_string()
                }),
            };
            if let Some(reason) = block_reason {
                self.ledger.append(LedgerRecord::blocked(
                    &job.job_id,
                    &call.tool,
                    i as u32,
                    &reason,
                    identity_labels.get("identity").map(|s| s.as_str()),
                ));
                return Err(format!("blocked by security gate: {reason}"));
            }

            let started = std::time::Instant::now();
            let labels: std::collections::HashMap<String, String> = identity_labels.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            let resp = self
                .tentacle
                .execute_tool_with_labels(
                    &call.tool,
                    &params,
                    &trace_id,
                    labels,
                    derive_seen_bloom(&call.tool, &params), // ADR-0007 D'-1: real entropy fingerprint, not the "" placeholder
                )
                .await
                /* ★ 722 的 DECLARED ROW（2026-10-09）：这一跳失败时此前【只】返回 Err ⇒
                 * run_cycle 把它降级成 warn!，而测试二进制里没有订阅者 ⇒ 完全静音 ⇒
                 * 看起来像"这个调用从未存在"（missing node）。失败必须留下【具名的行】。
                 * 闸门拦截在更早处就已 return（并写过 blocked 行）⇒ 此处只处理真正的调用失败，
                 * 故**不需要任何 skip 条件**（少一个静默假设）。 */
                .map_err(|e| {
                    self.ledger.append(LedgerRecord::execution_failed(
                        &job.job_id,
                        &call.tool,
                        i as u32,
                        "transport",
                        &e.to_string(),
                        identity_labels.get("identity").map(|s| s.as_str()),
                    ));
                    e
                })?;
            let duration_ms = started.elapsed().as_millis() as u64; // 真耗时，不估
                                                                    // P0-G (2026-09-16): an undeclared `expect` is resolved to `ok`
                                                                    // at dispatch — the historical distribution is 30/30 `ok`, and a
                                                                    // missing field must never kill the plan. The default is *traced*,
                                                                    // never silent: a diagnostic event marks the reuse of the fence
                                                                    // fallback convention (contract/mod.rs), so an intent invented by
                                                                    // the service cannot pass unnoticed.
            let expect = match &call.expect {
                Some(e) => e.clone(),
                None => {
                    self.emit_event(&job.job_id, 3, "diag", "expect=undeclared, defaulted=ok (P0-G)");
                    crate::contract::Expect::Ok
                }
            };
            let record = if resp.ok {
                EvidenceRecord::new(&job.job_id, i as u32, &call.tool, expect, true, &resp.data, duration_ms)
            } else {
                EvidenceRecord::new(&job.job_id, i as u32, &call.tool, expect, false, &resp.error, duration_ms)
            };
            records.push(record);
            self.emit_event(&job.job_id, 3, "end", &format!("{} {}", call.tool, if resp.ok { "ok" } else { "err" }));
        }
        Ok(records)
    }

    // ---- stage 4: record evidence (in-memory) ----

    /// Append executed records into the evidence store.
    pub fn record_evidence(&mut self, records: Vec<EvidenceRecord>) {
        let trace = records.first().map(|r| r.job_id.clone()).unwrap_or_default();
        self.emit_event(&trace, 4, "begin", &format!("records={}", records.len()));
        for r in records {
            self.evidence.append(r);
        }
        self.emit_event(&trace, 4, "end", &format!("records={}", self.evidence.records().len()));
    }

    // ---- stage 5: pure ----

    /// Check all evidence records against the criteria set mapped by `expect`.
    /// Failed executions (ok=false) yield a failed report (fail-closed).
    pub fn check_results(records: &[EvidenceRecord], rules: &RuleParams) -> Vec<CheckReport> {
        let mut reports = Vec::new();
        for r in records {
            let data: serde_json::Value =
                if r.ok { serde_json::from_str(&r.data).unwrap_or(serde_json::Value::Null) } else { serde_json::Value::Null };
            let mut rs = run_for_expect(&r.expect, &data, rules);
            for rep in rs.iter_mut() {
                // Provenance (ADR-0029): each check names the evidence row
                // it read — the audit trail is self-joining.
                rep.evidence_id = r.evidence_id.clone();
            }
            if !r.ok {
                // The execution itself failed: fail every mapped check.
                for rep in rs.iter_mut() {
                    rep.passed = false;
                    rep.detail = format!("{} (execution failed: {})", rep.detail, r.data);
                }
            }
            reports.append(&mut rs);
        }
        reports
    }

    // ---- stage 6: build verdict (in-memory) ----

    /// Build the ledger verdict: MET when every check passes, otherwise UNMET
    /// with `retry_due = now + base_delay` and `parent_id` lineage (M1 writes,
    /// M1.5 consumes).
    pub fn build_verdict(
        &self,
        job_id: &str,
        evidence_ids: Vec<String>,
        reports: &[CheckReport],
        parent_id: Option<String>,
    ) -> LedgerRecord {
        let all_passed = reports.iter().all(|r| r.passed);
        if all_passed {
            LedgerRecord::met(job_id, evidence_ids, reports.to_vec())
        } else {
            let retry_due = self.ledger.clock_now() + self.config.retry_policy.base_delay_secs;
            LedgerRecord::unmet(job_id, evidence_ids, reports.to_vec(), retry_due, parent_id)
        }
    }

    // ---- orchestration: composes the six stages (not a giant blob) ----

    /* ⚠️ 读这个函数之前先知道一件事（2026-10-09 实测教训）：**活路径不走这里。**
     *
     * `run()` 把六阶段串在一起（`execute_calls` → `record_evidence` → `check_results` →
     * `build_verdict` → `ledger.append`），**但活路径不用它**：
     * 活路径 = `run_cycle::AgentLoop::execute_structured`（stage 3-4：调 `execute_calls` + `record_evidence`）
     * → `run_cycle::AgentLoop::arm_reflection`（stage 5-6：判据 + 账本裁定）。
     * ★ 本注释只写**符号名**、不写行号 —— 行号会随重构腐掉，而符号名可以用编辑器直接跳
     *   （K20 的教训：这条注释存在的理由就是"读者会读错文件"，那就更不能让它自己先腐）。
     *
     * ⇒ 后果：**找"裁定为什么没写"时读这里会读错文件**。本仓实测：因为读了这里，
     *   连续四次把根因猜错（真正的原因在 reflection 的守卫与调用时机上）。
     * ⇒ 想查活路径，请从 `run_cycle` 的 `HelixState::Reflection => self.arm_reflection()` 开始。
     *   （`run()` 仍被测试与其它调用方使用，故保留；此处只做路标，不改行为。） */
    pub async fn run(&mut self, input: PipelineInput) -> Result<PipelineOutcome, String> {
        // stage 1 (pure)
        let calls = parse_llm_calls(&input.llm_content)?;
        // stage 2 (pure)
        let job = Self::assemble_tt_job(&input.job_id, &input.created_at, calls);
        // stage 3 (IO)
        let records = self.execute_calls(&job, &input.identity_labels).await?;
        // stage 4 (in-memory)
        let evidence_ids: Vec<String> = records.iter().map(|r| r.evidence_id.clone()).collect();
        self.record_evidence(records);
        // stage 5 (pure)
        let reports = Self::check_results(self.evidence.records(), &self.config.rules);
        // stage 6 (in-memory)
        // A repeat of the same job names the chain it belongs to. Passing `None`
        // unconditionally made every attempt look like a first attempt, so the
        // lineage "count attempts by chain length" relies on had nothing to count
        // (ADR-0003 decision 10). Derived from the ledger, not from a counter
        // carried in memory, so a restarted process names the same root.
        let (parent, _attempt) = self.ledger.next_attempt(&job.job_id);
        let verdict = self.build_verdict(&job.job_id, evidence_ids.clone(), &reports, parent);
        let (verdict_status, retry_due) = match &verdict {
            LedgerRecord::Verdict { status, retry_due, .. } => (status.clone(), *retry_due),
            // Blocked records are appended inside execute_calls and short-circuit
            // with an Err before stage 6 — unreachable here by construction.
            LedgerRecord::Blocked { .. } => {
                unreachable!("blocked records only arise from the security gate path")
            }
            // Same shape as Blocked: execution-failure records are appended inside
            // execute_calls and short-circuit with an Err before stage 6.
            LedgerRecord::ExecutionFailed { .. } => {
                unreachable!("execution-failure records short-circuit with an Err before stage 6")
            }
            LedgerRecord::ApprovalPending { .. } | LedgerRecord::ApprovalResumed { .. } => {
                unreachable!("approval records only arise from the foundation runtime")
            }
        };
        self.ledger.append(verdict);

        Ok(PipelineOutcome {
            job_id: job.job_id,
            evidence_ids: evidence_ids.clone(),
            check_reports: reports,
            verdict: verdict_status,
            retry_due,
        })
    }
}

/// 执行通道的**装配结果**（ADR-0007 D'-3，2026-10-29 拆三态）。
///
/// 拆的理由：`Option<Pipeline>` 的 `None` 同时承载两个语义 —— **出厂态（没配）**
/// 与 **环境故障（配了连不上）**。两者对调用方的后果不同：前者是“这台机器上本来就没有
/// 执行通道”，后者是“本该有、现在坏了”。而两者的共同后果才是致命的那条 ——
/// 都掉进 legacy 直连（旁路所有内容安全能力，默认只 `echo`）。
///
/// **本枚举不改装配层的 fail-open**：`Unbound` / `Unreachable` 仍不炸启动（ADR-0007 D2、
/// `tests/replay_guard.rs` 原样保留）。三态只是让**上层能把两个语义分开说**，
/// 并给执行点一个可判的形状（见 `PipelineBinding::refusal`）。
pub enum PipelineBinding {
    /// 没有配执行通道（端点缺席或空串）—— 出厂态，不是故障。
    Unbound,
    /// 配了但连不上 —— 环境故障。`reason` 是带端点的原名错误，不许吞。
    Unreachable { endpoint: String, reason: String },
    /// 已绑定。
    Bound(Box<Pipeline>),
}

/// 三态里**可搬运的那部分**（不带 `Pipeline` 载荷）。
///
/// 存在理由：`AgentLoop` 是测试与生产共用的执行体，它只需要知道“绑没绑、为什么没绑”，
/// 不需要（也不该）持有 `Pipeline` 的所有权。把状态与载荷分开，
/// 执行点才有可能在**没绑**的时候说清楚它是哪一态 —— 这正是本轮翻转要用的东西。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingState {
    /// 没有绑定执行通道，**并写明是哪一种"没有"**。
    ///
    /// 为什么带原因：此前只有 `Unbound` 一个名字，于是"没配 endpoint"和"codex 契约缺失"
    /// 在拒绝文案里被压成同一句「no tentacle endpoint configured」——两处不同原因说成一句，
    /// 读者无法据此判断该修哪里（与 I7「没有装门必须明说」同源）。
    Unbound { why: String },
    /// 配了但连不上 —— 环境故障。
    Unreachable { endpoint: String, reason: String },
    /// 已绑定。
    Bound,
}

impl BindingState {
    /// 机器可读的态名（与 `PipelineBinding::state` 同一套词汇）。
    pub fn state(&self) -> &'static str {
        match self {
            BindingState::Unbound { .. } => "unbound",
            BindingState::Unreachable { .. } => "unreachable",
            BindingState::Bound => "bound",
        }
    }

    pub fn is_bound(&self) -> bool {
        matches!(self, BindingState::Bound)
    }

    /// 没有绑定时的**具名**拒绝理由；绑定时 `None`。
    ///
    /// 三个字段（state / endpoint / reason）拼错一个就变成“另一个原因”，
    /// 所以拒绝文案只许从这里出，调用方不得自己拼。
    pub fn refusal(&self) -> Option<String> {
        match self {
            BindingState::Bound => None,
            BindingState::Unbound { why } => Some(format!(
                "execution pipeline unbound: {why} \
                 (this build runs read-only: think/record/report keep working, tool calls do not)"
            )),
            BindingState::Unreachable { endpoint, reason } => Some(format!(
                "execution pipeline unreachable: tentacle at {endpoint}: {reason} \
                 (this build runs read-only: think/record/report keep working, tool calls do not)"
            )),
        }
    }
}

impl PipelineBinding {
    /// 取出可搬运的状态（供 `AgentLoop` 之类只关心“绑没绑”的消费方使用）。
    pub fn state_of(&self) -> BindingState {
        match self {
            PipelineBinding::Unbound => BindingState::Unbound { why: "no tentacle endpoint configured".to_string() },
            PipelineBinding::Unreachable { endpoint, reason } => {
                BindingState::Unreachable { endpoint: endpoint.clone(), reason: reason.clone() }
            }
            PipelineBinding::Bound(_) => BindingState::Bound,
        }
    }

    /// 机器可读的三态名。落账/判据只许用它，不要用自然语言复述。
    pub fn state(&self) -> &'static str {
        match self {
            PipelineBinding::Unbound => "unbound",
            PipelineBinding::Unreachable { .. } => "unreachable",
            PipelineBinding::Bound(_) => "bound",
        }
    }

    pub fn is_bound(&self) -> bool {
        matches!(self, PipelineBinding::Bound(_))
    }

    /// 没有绑定时的**具名**拒绝理由；绑定时 `None`。
    ///
    /// 为什么不让调用方自己拼字符串：执行点的拒绝事件必须能互相比较（判据要数它），
    /// 而三个字段（state / endpoint / reason）拼错一个就变成“另一个原因”。
    pub fn refusal(&self) -> Option<String> {
        self.state_of().refusal()
    }

    pub fn into_bound(self) -> Option<Pipeline> {
        match self {
            PipelineBinding::Bound(p) => Some(*p),
            _ => None,
        }
    }
}

/// Bootstrap assembly of the deterministic execution channel (ADR-0007 D'-3,
/// 补注 2026-10-28 + `ADR-0054` §一)。
///
/// `fail-open` 在这里**只说一件事**：装配层不炸启动 —— 端点为空、连不上，都不构成启动错误。
/// 它**不**说明执行层会放行：没有绑定（或运行期变暗）时执行点拒绝并具名记账。
/// 旧注释写 `yields None`，把「出厂态」与「环境故障」两个语义压进一个 `None`；
/// 现在返回的是 `PipelineBinding`（三态），`resolve_pipeline` 只是它的薄包装。
///
/// 需要区分“没配”与“配了连不上”的调用方用 `resolve_binding`（本函数是它的薄包装）。
pub async fn resolve_binding(endpoint: Option<String>, config: PipelineConfig) -> PipelineBinding {
    match endpoint {
        Some(e) if !e.is_empty() => resolve_binding_with_credential(Some(e), config, TentacleCallerCredential::from_env()).await,
        _ => PipelineBinding::Unbound,
    }
}

/// Credential-injected variant for tests/embedding; never connects without a credential.
pub async fn resolve_binding_with_credential(
    endpoint: Option<String>,
    config: PipelineConfig,
    credential: Result<TentacleCallerCredential, String>,
) -> PipelineBinding {
    let endpoint = match endpoint {
        Some(e) if !e.is_empty() => e,
        _ => return PipelineBinding::Unbound,
    };
    let credential = match credential {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Warning: Tentacle caller key unavailable for {endpoint}: {e}. Tool execution will be refused.");
            return PipelineBinding::Unreachable { endpoint, reason: e };
        }
    };
    match GrpcTentacleAdapter::new(&endpoint, credential).await {
        Ok(tentacle) => PipelineBinding::Bound(Box::new(Pipeline::new(tentacle, Box::new(SystemClock), config))),
        Err(e) => {
            // 出声保留（原行为）：配了却连不上是环境故障，不是出厂态，不许静默。
            eprintln!("Warning: failed to connect to Tentacle at {endpoint}: {e}. Tool execution will be refused.");
            PipelineBinding::Unreachable { endpoint, reason: e.to_string() }
        }
    }
}

pub async fn resolve_pipeline(endpoint: Option<String>, config: PipelineConfig) -> Option<Pipeline> {
    resolve_binding(endpoint, config).await.into_bound()
}
