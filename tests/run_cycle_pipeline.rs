// Candidate E (ADR-0005): run_cycle <-> deterministic pipeline full merge.
//
// The cognitive states now consume the six pipeline stages:
//   Reasoning  -> stage 1 (parse structured calls) + stage 2 (tt_job envelope)
//   Execution  -> stage 3 (gRPC execute) + stage 4 (evidence record)
//   Reflection -> stage 5 (criteria check) + stage 6 (verdict ledger)
//
// All tests run against the shared MockTentacle (deterministic; no real binary
// or node required). Backwards compatibility (legacy echo path without a
// pipeline) stays covered by integration_test.rs.
//
// Acceptance criteria (task book section 4.4):
//   1. one run_cycle loop walks the whole pipeline chain (verified here)
//   2. no contains("tool_call") string matching remains (see src/)
//   3. the five historical hardcodings are all config-sourced (run_config tests)
//   4. existing 78 tests stay green + these new tests are green

mod common;

use anaphase::adapters::*;
use anaphase::run_cycle::AgentLoop;
use anaphase::config::RunCycleConfig;
use anaphase::ledger::{FakeClock, LedgerRecord, VerdictStatus};
use anaphase::pipeline::{Pipeline, PipelineConfig};
use anaphase::reflex::ReflexArc;
use anaphase::states::HelixState;
use common::{spawn_mock_tentacle, MockTentacle, StructuredReasoning};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Build a pipeline wired to a fresh MockTentacle with an injected clock.
async fn build_pipeline(mock: MockTentacle, clock_now: u64) -> Pipeline {
    common::init_logs();   // ★ K25：让 warn!/info! 在测试里出声（幂等）
    let (endpoint, _captured, tx, _handle) = spawn_mock_tentacle(mock).await;
    common::keep_mock_alive(tx);
    let tentacle = anaphase::adapters::tentacle::GrpcTentacleAdapter::new(&endpoint, common::tentacle_credential())
        .await
        .unwrap();
    let config = PipelineConfig::from_codex("knowledge_base/fixture-codex.json").unwrap();
    Pipeline::new(tentacle, Box::new(FakeClock(clock_now)), config)
}


/// K25 取证仪器（**常驻**：就绪时零成本；不修任何东西，只让红的那一刻有话说）。
/// 上限 5s（上一版 2s 太短 —— 我用一个有上限的仪器去断言"永不到"，那是无效推理）。
async fn wait_for_evidence(a: &anaphase::run_cycle::AgentLoop, cap: &common::CapturedTraceIds, ring: &std::sync::Arc<std::sync::Mutex<anaphase::events::EventRing>>, what: &str) -> Option<u128> {
    let t0 = std::time::Instant::now();
    loop {
        if !a.context.evidence.is_empty() { return Some(t0.elapsed().as_millis()); }
        if t0.elapsed().as_millis() >= 30000 {
            // ★ A/B 判别：mock 那一侧收到了几次调用？
            //   cap=0 ⇒ 调用【从未离开】(A) · cap>0 ⇒ 到了工具层却没产 evidence ⇒ 要看向应与记账(B)
            eprintln!(
                "[K25] {what}: evidence 30s 未就绪 ⇒ mock_captured={} calls={} verdict={:?} state={:?} reasoning[:60]={:?}",
                cap.all().len(),
                a.context.calls.len(), a.context.last_verdict, a.current_state,
                a.context.reasoning_output.chars().take(60).collect::<String>());
            // ★ 第三件探针：pipeline 自己发的事件。`begin calls=N` 与 `gate <presence>` 由
            //   execute_calls 在【进入派发循环时】写出 ⇒ 读它就能分辨
            //   "没进循环" / "进了但被门拦" / "进了但执行器静默失败"。
            {
                let ev = ring.lock().unwrap();
                let rows: Vec<String> = ev.events().iter().map(|e| format!("s{}:{}={}", e.stage, e.phase, e.detail)).collect();
                eprintln!("[K25] {what}: pipeline 事件环 {} 条 ⇒ {}", rows.len(), rows.join(" | "));
            }
            return None;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}



/// Agent with default adapters + a structured reasoning stub.
fn base_agent(reason: Arc<dyn ReasoningAdapter>) -> AgentLoop {
    AgentLoop::new(
        Arc::new(NoopMemoryAdapter),
        reason,
        Arc::new(NoopToolAdapter),
        Arc::new(NoopSafetyAdapter),
        Arc::new(NoopUiAdapter),
        Arc::new(NoopFearAdapter),
        ReflexArc { safety_rules: vec![] },
    )
}

/// First Reasoning step returns the plan, the next (no-tool) Step closes the
/// ReAct loop, and the finalize prompt gets the natural answer. The full-chain
/// acceptance tests must exercise the healthy finalize path, not the old evidence echo.
struct WithFinalAnswer { output: String, calls: AtomicUsize }
#[async_trait::async_trait]
impl ReasoningAdapter for WithFinalAnswer {
    async fn reason(&self, prompt: &str, _model: &str, _trace_id: &str) -> Result<String, String> {
        if prompt.contains("Original question:") {
            Ok("final answer".into())
        } else if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(self.output.clone())
        } else {
            Ok("The tool result is in hand; preparing the final answer.".into())
        }
    }
}

// ── full six-stage chain ───────────────────────────────────────────

#[tokio::test]
async fn run_cycle_full_chain_met() {
    let output = r#"{"calls":[{"tool":"numbers","args":{},"expect":"numbers"}],"impasse":false}"#;
    let mock = MockTentacle::new().with_tool("numbers", r#"{"series":[1.0,2.0,3.0,4.0]}"#);
    // ★ K25 仪器：把 mock 侧的观测点留下来（Arc ⇒ 与交给 pipeline 的是同一个观测点）
    let cap = mock.captured_trace_ids.clone();
    let pl = build_pipeline(mock, 1000).await;
    let ring = pl.events.clone();   // ★ 与 cap 同一技巧：交给 agent 之前先留下观测点
    let mut agent = base_agent(Arc::new(WithFinalAnswer { output: output.into(), calls: AtomicUsize::new(0) }))
        .with_pipeline(pl);

    let out = agent.run_cycle("calculate").await.unwrap();

    // stage 1-2: structured plan parsed, deterministic envelope assembled. Under
    // ReAct the successful tool round returns to Reasoning; the following no-tool
    // Step clears context.calls, so the plan is pinned in the assembled job.
    let job = agent.context.job.as_ref().expect("envelope assembled");
    assert_eq!(job.calls.len(), 1);
    assert_eq!(job.calls[0].tool, "numbers");
    assert!(agent.context.calls.is_empty(), "the final no-tool Step consumes the pending calls");
    assert!(job.job_id.starts_with("run-"), "derived job id: {}", job.job_id);
    assert_eq!(job.created_at, "1970-01-01T00:16:40Z", "clock 1000 -> RFC3339");

    // stage 3-4: executed via the pipeline, evidence recorded.
    if let Some(ms) = wait_for_evidence(&agent, &cap, &ring, "full_chain").await {
        eprintln!("[K25] full_chain: 就绪 {ms}ms");
    }
    assert_eq!(agent.context.evidence.len(), 1);
    assert!(agent.context.evidence[0].ok);

    // stage 5-6: criteria MET verdict written to the ledger.
    let records = &out.ledger;   /* the completion snapshot, not the live object */
    assert_eq!(records.len(), 1);
    match &records[0] {
        LedgerRecord::Verdict { status: VerdictStatus::Met, job_id, .. } => {
            assert_eq!(job_id, &job.job_id);
        }
        other => panic!("unexpected record: {other:?}"),
    }
    assert_eq!(agent.current_state, HelixState::Perception, "cycle returns home");
}

#[tokio::test]
async fn run_cycle_full_chain_unmet() {
    let output = r#"{"calls":[{"tool":"numbers","args":{},"expect":"numbers"}]}"#;
    let mock = MockTentacle::new().with_tool("numbers", r#"{"series":[1.0]}"#);
    let mut agent = base_agent(Arc::new(WithFinalAnswer { output: output.into(), calls: AtomicUsize::new(0) }))
        .with_pipeline(build_pipeline(mock, 1000).await);

    let out = agent.run_cycle("calculate").await.unwrap();

    let records = &out.ledger;   /* the completion snapshot */
    assert_eq!(records.len(), 1);
    match &records[0] {
        LedgerRecord::Verdict { status: VerdictStatus::Unmet, retry_due: Some(due), .. } => {
            assert_eq!(*due, 4600, "clock 1000 + base_delay 3600 from codex");
        }
        other => panic!("unexpected record: {other:?}"),
    }
    assert!(agent.context.evidence[0].ok, "execution itself succeeded");
}

#[tokio::test]
async fn run_cycle_unstructured_output_skips_pipeline() {
    let mut agent = base_agent(Arc::new(StructuredReasoning { output: "no plan here".into() }))
        .with_pipeline(build_pipeline(MockTentacle::new(), 1000).await);

    let out = agent.run_cycle("hi").await.unwrap();

    assert!(agent.context.calls.is_empty());
    assert!(agent.context.evidence.is_empty());
    assert!(agent.context.job.is_none());
    assert!(
        out.ledger.is_empty(),
        "no plan -> no ledger record"
    );
}

#[tokio::test]
async fn run_cycle_deterministic_replay() {
    // Same input + same clock + same mock -> byte-identical ledger output.
    let output = r#"{"calls":[{"tool":"rate","args":{},"expect":"rate"}]}"#;
    let mk_tentacle =
        || MockTentacle::new().with_tool("rate", r#"{"numerator":10.0,"denominator":10.0}"#);

    let mut a = base_agent(Arc::new(StructuredReasoning { output: output.into() }))
        .with_pipeline(build_pipeline(mk_tentacle(), 777).await);
    let a_out = a.run_cycle("compute ratio").await.unwrap();

    let mut b = base_agent(Arc::new(StructuredReasoning { output: output.into() }))
        .with_pipeline(build_pipeline(mk_tentacle(), 777).await);
    let b_out = b.run_cycle("compute ratio").await.unwrap();

    /* ADR-0048 D1 / ADR-0041 §7.5: the join key is now a PER-RUN identity, so the replay
     * comparison compares the BODY and normalises the identity out — and then asserts the two
     * identities DIFFER. Only the second assertion is B18's contract; normalising without it
     * would make this test decoration (measurement rule ⑨: prove it can go red). */
    assert_eq!(
        common::normalise_period_ids(&anaphase::ledger::Ledger::to_jsonl_of(&a_out.ledger)),
        common::normalise_period_ids(&anaphase::ledger::Ledger::to_jsonl_of(&b_out.ledger)),
        "same input + same clock + same mock -> byte-identical ledger, identity normalised out"
    );
    assert_ne!(
        a.context.period_id, b.context.period_id,
        "one input, two runs -> two identities (B18); equal ids here means the digest came back"
    );
}

// ── E-T6: the five historical hardcodings are config-sourced ────────

#[tokio::test]
async fn run_config_cycle_cap_limits_caller_loops() {
    // ADR-0016 D1: run_cycle is a single-period primitive — the caller owns
    // the looping policy. cycle_cap from config bounds how many periods the
    // caller may run (the anti-infinite-loop fuse; the DAG is acyclic, so one
    // period always finishes at Perception — the cap guards future cycles).
    let mut agent = base_agent(Arc::new(NoopReasoningAdapter))
        .with_run_config(RunCycleConfig { cycle_cap: 3, ..RunCycleConfig::default() });
    let mut periods = 0;
    for _ in 0..agent.run_config.cycle_cap {
        periods += 1;
        let out = agent.run_cycle("hello").await.unwrap();
        if out.done {
            break;
        }
    }
    assert!(periods <= 3, "caller loop respects the config cap");
    assert_eq!(agent.current_state, HelixState::Perception, "one period finishes at Perception");
}

struct StubFear(pub f64);

#[async_trait::async_trait]
impl FearAdapter for StubFear {
    async fn predict_death(&self, _context: &str) -> Result<f64, String> {
        Ok(self.0)
    }
}

#[tokio::test]
async fn run_config_soft_reflex_threshold_blocks() {
    let output = r#"{"calls":[{"tool":"numbers","args":{},"expect":"numbers"}]}"#;

    // Default threshold 0.7: p_death 0.8 blocks before execution.
    let mut blocked = AgentLoop::new(
        Arc::new(NoopMemoryAdapter),
        Arc::new(StructuredReasoning { output: output.into() }),
        Arc::new(NoopToolAdapter),
        Arc::new(NoopSafetyAdapter),
        Arc::new(NoopUiAdapter),
        Arc::new(StubFear(0.8)),
        ReflexArc { safety_rules: vec![] },
    )
    .with_pipeline(build_pipeline(MockTentacle::new(), 1000).await);
    let blocked_out = blocked.run_cycle("do it").await.unwrap();
    assert!(blocked.context.evidence.is_empty(), "blocked before execution");
    assert!(blocked_out.ledger.is_empty());

    // Raised threshold 0.9: the same p_death passes and executes.
    // ★ K25 仪器：同受害点一，留下 mock 侧观测点
    let m = MockTentacle::new().with_tool("numbers", r#"{"series":[1.0,2.0,3.0]}"#);
    let cap = m.captured_trace_ids.clone();
    let pl = build_pipeline(m, 1000).await;
    let ring = pl.events.clone();
    let mut passed = AgentLoop::new(
        Arc::new(NoopMemoryAdapter),
        Arc::new(StructuredReasoning { output: output.into() }),
        Arc::new(NoopToolAdapter),
        Arc::new(NoopSafetyAdapter),
        Arc::new(NoopUiAdapter),
        Arc::new(StubFear(0.8)),
        ReflexArc { safety_rules: vec![] },
    )
    .with_run_config(RunCycleConfig { soft_reflex_threshold: 0.9, ..RunCycleConfig::default() })
    .with_pipeline(pl);
    passed.run_cycle("do it").await.unwrap();
    if let Some(ms) = wait_for_evidence(&passed, &cap, &ring, "threshold-raised").await {
        eprintln!("[K25] threshold-raised: 就绪 {ms}ms");
    }
    assert_eq!(passed.context.evidence.len(), 1, "threshold raised -> executes");
}

/// Reasoning stub that records the mode label it was called with.
struct ModeRecordingReasoning {
    pub seen_mode: Arc<Mutex<Option<String>>>,
}

#[async_trait::async_trait]
impl ReasoningAdapter for ModeRecordingReasoning {
    async fn reason(&self, _prompt: &str, mode: &str, _trace_id: &str) -> Result<String, String> {
        *self.seen_mode.lock().unwrap() = Some(mode.to_string());
        Ok("no plan".to_string())
    }
}

#[tokio::test]
async fn run_config_amygdala_and_reasoning_mode() {
    let seen = Arc::new(Mutex::new(None));
    let mut agent = AgentLoop::new(
        Arc::new(NoopMemoryAdapter),
        Arc::new(ModeRecordingReasoning { seen_mode: seen.clone() }),
        Arc::new(NoopToolAdapter),
        Arc::new(NoopSafetyAdapter),
        Arc::new(NoopUiAdapter),
        Arc::new(NoopFearAdapter),
        ReflexArc { safety_rules: vec![] },
    )
    .with_run_config(RunCycleConfig {
        amygdala_default_vector: (0.5, 0.4, 0.3),
        reasoning_mode: "test_mode".into(),
        ..RunCycleConfig::default()
    });

    agent.run_cycle("hello").await.unwrap();
    assert_eq!(agent.context.amygdala_vector, (0.5, 0.4, 0.3), "vector from config");
    assert_eq!(
        *seen.lock().unwrap(),
        Some("test_mode".to_string()),
        "mode from config"
    );
}

/// Tool stub that records the command it was dispatched.
struct RecordingTool {
    pub last_command: Arc<Mutex<Option<String>>>,
}

#[async_trait::async_trait]
impl ToolAdapter for RecordingTool {
    async fn execute(&self, command: &str, _args: &[String]) -> Result<String, String> {
        *self.last_command.lock().unwrap() = Some(command.to_string());
        Ok(format!("executed: {command}"))
    }
    async fn perceive(&self, _query: &str) -> Result<String, String> {
        Ok("perceived".to_string())
    }
}

#[tokio::test]
async fn run_config_execution_placeholder() {
    // No pipeline, no tool_command: the placeholder comes from config.
    let recorded = Arc::new(Mutex::new(None));
    let mut agent = AgentLoop::new(
        Arc::new(NoopMemoryAdapter),
        Arc::new(StructuredReasoning {
            output: r#"{"calls":[{"tool":"numbers","args":{},"expect":"numbers"}]}"#.into(),
        }),
        Arc::new(RecordingTool { last_command: recorded.clone() }),
        Arc::new(NoopSafetyAdapter),
        Arc::new(NoopUiAdapter),
        Arc::new(NoopFearAdapter),
        ReflexArc { safety_rules: vec![] },
    )
    .with_run_config(RunCycleConfig {
        execution_placeholder: "custom".into(),
        ..RunCycleConfig::default()
    });

    agent.run_cycle("hello").await.unwrap();
    // 2026-10-28「停 = 执行点」：请求了「做」而没有执行通道 ⇒ 拒绝，且**不执行**。
    // 本条原断言 `Some("custom")`（占位符被执行）—— 那正是本轮关掉的行为。
    assert!(
        recorded.lock().unwrap().is_none(),
        "未绑定执行通道时不得执行占位符 command"
    );
    assert!(
        agent
            .context
            .last_execution_refusal
            .as_deref()
            .is_some_and(|r| r.contains("unbound")),
        "拒绝理由要指名 unbound：{:?}",
        agent.context.last_execution_refusal
    );
}

/// Time-anchor injection (2026-09-09): the physical clock must reach the
/// prompt with a full date — user-message arrival + current period — at
/// zero tokens, from the single injected clock (ADR-0021).
struct PromptRecordingReasoning {
    pub seen_prompt: Arc<Mutex<Option<String>>>,
}

#[async_trait::async_trait]
impl ReasoningAdapter for PromptRecordingReasoning {
    async fn reason(&self, prompt: &str, _mode: &str, _trace_id: &str) -> Result<String, String> {
        *self.seen_prompt.lock().unwrap() = Some(prompt.to_string());
        Ok("no plan".to_string())
    }
}

#[tokio::test]
async fn time_anchor_injected_with_full_date() {
    let seen = Arc::new(Mutex::new(None));
    let mut agent = AgentLoop::new(
        Arc::new(NoopMemoryAdapter),
        Arc::new(PromptRecordingReasoning { seen_prompt: seen.clone() }),
        Arc::new(NoopToolAdapter),
        Arc::new(NoopSafetyAdapter),
        Arc::new(NoopUiAdapter),
        Arc::new(NoopFearAdapter),
        ReflexArc { safety_rules: vec![] },
    )
    .with_clock(std::sync::Arc::new(FakeClock(1788393600))); // 2026-09-03T00:00:00Z
    agent.run_cycle("hello").await.unwrap();
    let prompt = seen.lock().unwrap().clone().expect("prompt captured");
    assert!(
        prompt.contains("[time anchor — physical clock, 0 tokens]"),
        "anchor section present: {prompt}"
    );
    assert!(
        prompt.contains("user message at 2026-09-03 "),
        "arrival anchor carries full date (host-local): {prompt}"
    );
    assert!(
        prompt.contains("now: 2026-09-03 "),
        "now anchor carries full date (host-local): {prompt}"
    );
    assert!(
        prompt.contains("2026-09-03"),
        "year/month/day must never collapse: {prompt}"
    );
}


// ── tool-followup guard (2026-09-17): a plan is not an answer ───────
//
// Lived defect this covers: on the real store, 9 of 50 periods shipped the
// raw `{"calls":[...]}` plan as the user-visible reply, every one of them a
// tool turn — the finalize call was accepted on "non-empty" alone, and the
// `answer.delivered` criterion passed because it inspects the TOOL's return
// ("delivery confirmed at tool edge"), never the answer the human received.

/// Reasoning stub scripted per call: index 0 is the Reasoning plan, later
/// indices are what the finalize rounds return.
struct ScriptedReasoning {
    prompts: Arc<Mutex<Vec<String>>>,
    script: Vec<&'static str>,
}

#[async_trait::async_trait]
impl ReasoningAdapter for ScriptedReasoning {
    async fn reason(&self, input: &str, _mode: &str, _trace_id: &str) -> Result<String, String> {
        let mut g = self.prompts.lock().unwrap();
        g.push(input.to_string());
        let n = g.len();
        drop(g);
        let last = self.script.len() - 1;
        Ok(self.script.get(n - 1).copied().unwrap_or(self.script[last]).to_string())
    }
}

const PLAN_A: &str = r#"{"calls":[{"tool":"numbers","args":{},"expect":"numbers"}],"impasse":false}"#;
const PLAN_B: &str = r#"{"calls":[{"tool":"numbers","args":{"n":2},"expect":"numbers"}],"impasse":false}"#;

fn scripted(script: Vec<&'static str>, prompts: Arc<Mutex<Vec<String>>>) -> Arc<dyn ReasoningAdapter> {
    Arc::new(ScriptedReasoning { prompts, script })
}

#[tokio::test]
async fn finalize_never_leaks_a_tool_plan_as_the_reply() {
    // tool_followup_rounds = 0: no re-ask is allowed, so a follow-up plan must
    // degrade to the honest evidence echo — never become the reply (P0-D-1's
    // rule, which until now only held in Reasoning).
    let prompts = Arc::new(Mutex::new(vec![]));
    let mock = MockTentacle::new().with_tool("numbers", r#"{"series":[1.0,2.0,3.0]}"#);
    let mut agent = base_agent(scripted(
        vec![PLAN_A, "The tool result is in hand; preparing the final answer.", PLAN_B],
        prompts.clone(),
    ))
        .with_pipeline(build_pipeline(mock, 1000).await)
        .with_run_config(RunCycleConfig { tool_followup_rounds: 0, ..RunCycleConfig::default() });

    let out = agent.run_cycle("calculate").await.unwrap();
    assert!(!out.success, "a fallback evidence echo is not a delivered answer");
    assert!(matches!(out.ledger.last(), Some(LedgerRecord::Verdict { status: VerdictStatus::Unmet, .. })), "the last ledger verdict must be Unmet after finalize failure");
    let reply = &agent.context.reasoning_output;
    assert!(
        !reply.contains("\"calls\""),
        "a tool plan must never be the reply; got: {reply}"
    );
    assert!(
        reply.contains("series"),
        "must degrade to the evidence echo (the real tool result); got: {reply}"
    );
    assert_eq!(
        prompts.lock().unwrap().len(),
        3,
        "one plan call + one no-tool Step + one finalize call (ReAct)"
    );
}

#[tokio::test]
async fn finalize_reasks_once_then_accepts_the_answer() {
    // tool_followup_rounds = 1: the model answers the first finalize with
    // another plan; the re-ask forbids further tools and carries the real
    // results already in hand, so the prose is accepted.
    let prompts = Arc::new(Mutex::new(vec![]));
    let mock = MockTentacle::new().with_tool("numbers", r#"{"series":[1.0,2.0,3.0]}"#);
    let mut agent = base_agent(scripted(
        vec![
            PLAN_A,
            "The tool result is in hand; preparing the final answer.",
            PLAN_B,
            "The series is 1, 2, 3.",
        ],
        prompts.clone(),
    ))
    .with_pipeline(build_pipeline(mock, 1000).await)
    .with_run_config(RunCycleConfig { tool_followup_rounds: 1, ..RunCycleConfig::default() });

    agent.run_cycle("calculate").await.unwrap();

    assert_eq!(
        agent.context.reasoning_output, "The series is 1, 2, 3.",
        "the prose answer from the re-ask is the reply"
    );
    let p = prompts.lock().unwrap();
    assert_eq!(p.len(), 4, "plan + one no-tool Step + finalize + one bounded re-ask (ReAct)");
    assert!(
        p[3].contains("ALREADY been executed"),
        "the re-ask must forbid further tool calls; got: {}",
        p[3]
    );
}

// ── F2 (2026-09-17): the reply must not contradict its own evidence ───
//
// Live defect this covers: `calc` returned "35184372088832", the reply said
// "35,184,372,088,32" (a digit lost while adding thousands separators), and the
// verdict still read Met — because `answer.delivered` inspects the TOOL's return
// ("delivery confirmed at tool edge") and never the answer the human received.

const PLAN_CALC: &str = r#"{"calls":[{"tool":"calc","args":{"expression":"8**15"},"expect":"ok"}],"impasse":false}"#;
const CALC_OK: &str = r#"{"ok":true,"result":"35184372088832"}"#;

#[tokio::test]
async fn finalize_reasks_when_the_reply_contradicts_its_evidence() {
    let prompts = Arc::new(Mutex::new(vec![]));
    let mock = MockTentacle::new().with_tool("calc", CALC_OK);
    let mut agent = base_agent(scripted(
        vec![
            PLAN_CALC,
            "8 to the 15th is 35,184,372,088,32.", // the live mistake
            "8 to the 15th is 35,184,372,088,832.", // corrected after the re-ask
        ],
        prompts.clone(),
    ))
    .with_pipeline(build_pipeline(mock, 1000).await)
    .with_run_config(RunCycleConfig { tool_followup_rounds: 1, ..RunCycleConfig::default() });

    agent.run_cycle("what is 8**15").await.unwrap();

    assert_eq!(
        agent.context.reasoning_output, "8 to the 15th is 35,184,372,088,832.",
        "the consistent reply is the one accepted"
    );
    let p = prompts.lock().unwrap();
    assert_eq!(p.len(), 3, "plan + finalize + one re-ask");
    assert!(
        p[2].contains("35184372088832"),
        "the re-ask must state the authoritative value, not just demand prose; got: {}",
        p[2]
    );
}

#[tokio::test]
async fn contradictory_reply_degrades_to_the_evidence_echo_when_no_retry_is_allowed() {
    let prompts = Arc::new(Mutex::new(vec![]));
    let mock = MockTentacle::new().with_tool("calc", CALC_OK);
    let mut agent = base_agent(scripted(
        vec![PLAN_CALC, "8 to the 15th is 35,184,372,088,32."],
        prompts.clone(),
    ))
    .with_pipeline(build_pipeline(mock, 1000).await)
    .with_run_config(RunCycleConfig { tool_followup_rounds: 0, ..RunCycleConfig::default() });

    agent.run_cycle("what is 8**15").await.unwrap();

    let reply = &agent.context.reasoning_output;
    assert!(
        reply.contains("35184372088832"),
        "with no retry allowed the honest evidence echo carries the value verbatim; got: {reply}"
    );
    assert!(
        !reply.contains("088,32."),
        "the contradictory paraphrase must not survive; got: {reply}"
    );
}

#[tokio::test]
async fn a_reply_that_asks_for_a_tool_is_refused_even_in_prose_plus_tool_shape() {
    // The shape that escaped BOTH parsers live: prose followed by `Tool: {json}`.
    let prompts = Arc::new(Mutex::new(vec![]));
    let mock = MockTentacle::new().with_tool("numbers", r#"{"series":[1.0,2.0,3.0]}"#);
    let mut agent = base_agent(scripted(
        vec![
            PLAN_A,
            "Let me search for that.\nTool: {\"tool\": \"web_search\", \"args\": {\"q\": \"x\"}}",
            "The series is 1, 2, 3.",
        ],
        prompts.clone(),
    ))
    .with_pipeline(build_pipeline(mock, 1000).await)
    .with_run_config(RunCycleConfig { tool_followup_rounds: 1, ..RunCycleConfig::default() });

    agent.run_cycle("calculate").await.unwrap();

    assert_eq!(agent.context.reasoning_output, "The series is 1, 2, 3.");
    assert!(
        !agent.context.reasoning_output.contains("\"tool\""),
        "a tool request must never reach the human as an answer"
    );
}

/// B18 (ADR-0048 D1) — the **ledger** leg: two runs of ONE input must reach the ledger with two
/// DIFFERENT keys.
///
/// WHY THIS ASSERTS THE ENVELOPE KEY: the ledger row's key is not invented in Reflection — it is
/// `self.context.job.job_id`, read at `src/run_cycle/reflection.rs:30` and handed straight to
/// `build_verdict(&job_id)`. The envelope is assembled in Reasoning (stage 2), before Execution,
/// so asserting it needs no tool call, no mock server and no timing — while the ledger key is the
/// SAME VALUE by that line. The equality itself is already pinned by
/// `run_cycle_full_chain_met` (`assert_eq!(job_id, &job.job_id)`).
///
/// The obvious alternative — driving a tool call so a verdict row exists, then reading it — was
/// tried and rejected: the in-process `MockTentacle` fails intermittently (measured: 2-6 of 15
/// tests in this file red per run at default threads vs 1 at `--test-threads=1`; the same family
/// hits `run_cycle_full_chain_met`/`_unmet`/`run_cycle_deterministic_replay`). That flake is
/// PRE-EXISTING and out of scope, and a test that inherits it is not a contract test — so the
/// assertion is on the deterministic source of the same value instead.
///
/// /// Mutation: revert the join key in `arm_reasoning` to `derive_job_id(&self.context.user_input)`
/// /// ⇒ both envelopes carry the same digest ⇒ `assert_ne!(ka, kb)` goes red (measured).
#[tokio::test]
async fn two_runs_of_one_input_assemble_distinct_ledger_keys() {
    let output = r#"{"calls":[{"tool":"numbers","args":{},"expect":"numbers"}],"impasse":false}"#;
    let run = |mock: MockTentacle| {
        let reason: Arc<dyn ReasoningAdapter> =
            Arc::new(StructuredReasoning { output: output.into() });
        async move {
            let mut agent = base_agent(reason).with_pipeline(build_pipeline(mock, 1000).await);
            agent.run_cycle("one input, two runs").await.unwrap();
            agent
                .context
                .job
                .as_ref()
                .expect("the tt_job envelope is assembled in Reasoning (stage 2)")
                .job_id
                .clone()
        }
    };

    let ka = run(MockTentacle::new().with_tool("numbers", r#"{"series":[1.0]}"#)).await;
    let kb = run(MockTentacle::new().with_tool("numbers", r#"{"series":[1.0]}"#)).await;

    assert_ne!(
        ka, kb,
        "B18: one input, two runs must reach the ledger with two keys, got {ka} and {kb}"
    );
    for k in [&ka, &kb] {
        assert!(
            anaphase::session_events::is_period_id(k),
            "the ledger key must be an allocated period id, not a digest: {k}"
        );
    }
    assert_ne!(
        ka,
        anaphase::contract::derive_job_id("one input, two runs"),
        "the input digest is the OLD key and must not be used"
    );
}

struct ContinueOnce {
    seen: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl ReasoningAdapter for ContinueOnce {
    async fn reason(&self, prompt: &str, _model: &str, _trace_id: &str) -> Result<String, String> {
        self.seen.lock().unwrap().push(prompt.to_string());
        if prompt.contains("继续上一目标") {
            Ok("全部完成".into())
        } else if prompt.contains("Original question:") {
            Ok("first step done".into())
        } else {
            Ok(r#"{"calls":[{"tool":"numbers","args":{},"expect":"numbers"}],"impasse":false}"#.into())
        }
    }
}

#[tokio::test]
async fn continued_loop_feeds_tool_results_into_one_more_reasoning_round() {
    let mock = MockTentacle::new().with_tool("numbers", r#"{"series":[1.0,2.0,3.0]}"#);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let reason: Arc<dyn ReasoningAdapter> =
        Arc::new(ContinueOnce { seen: seen.clone() });
    let mut agent = base_agent(reason).with_pipeline(build_pipeline(mock, 1000).await);
    agent.context.resume = Some("earlier: user said their favourite colour is cyan".to_string());

    let out = agent.run_cycle_continued("compute").await.unwrap();
    assert!(out.done && !out.impasse, "loop should close normally: {out:?}");
    let prompts = seen.lock().unwrap();
    let finalizes: Vec<&String> = prompts.iter().filter(|p| p.contains("Original question:")).collect();
    assert!(!finalizes.is_empty());
    assert!(finalizes.iter().any(|p| p.contains("favourite colour is cyan")),
        "finalize prompt must carry the previous episode context so 'that question' can be resolved");
    let continuations = prompts
        .iter()
        .filter(|p| p.contains("继续上一目标") && !p.contains("Original question:"))
        .count();
    assert_eq!(continuations, 1, "one tool round → exactly one continuation reasoning call");
    assert!(agent.context.calls.is_empty(), "the closing no-tool cycle must stop the loop");
    assert!(agent.context.resume_period.is_some(), "continuation must name its preceding period as parent");
}

struct ManyRounds {
    reasoning_calls: Arc<Mutex<usize>>,
}

#[async_trait::async_trait]
impl ReasoningAdapter for ManyRounds {
    async fn reason(&self, prompt: &str, _model: &str, _trace_id: &str) -> Result<String, String> {
        if prompt.contains("Original question:") {
            return Ok("step done".into());
        }
        let mut n = self.reasoning_calls.lock().unwrap();
        *n += 1;
        if *n <= 8 {
            Ok(format!(
                r#"{{"calls":[{{"tool":"numbers","args":{{"i":{}}},"expect":"numbers"}}],"impasse":false}}"#,
                *n
            ))
        } else {
            Ok("finished".into())
        }
    }
}

#[tokio::test]
async fn continued_loop_has_no_small_default_turn_cap() {
    let mock = MockTentacle::new().with_tool("numbers", r#"{"series":[1.0,2.0,3.0]}"#);
    let calls = Arc::new(Mutex::new(0));
    let reason: Arc<dyn ReasoningAdapter> = Arc::new(ManyRounds { reasoning_calls: calls.clone() });
    let mut agent = base_agent(reason).with_pipeline(build_pipeline(mock, 1000).await);

    let out = agent.run_cycle_continued("keep going").await.unwrap();
    assert!(out.done && !out.impasse);
    assert!(*calls.lock().unwrap() >= 9, "the loop must outlive the old 7-period cap");
    assert!(agent.context.calls.is_empty());
}

struct RepeatForever;

#[async_trait::async_trait]
impl ReasoningAdapter for RepeatForever {
    async fn reason(&self, prompt: &str, _model: &str, _trace_id: &str) -> Result<String, String> {
        if prompt.contains("Original question:") {
            Ok("step done".into())
        } else {
            Ok(r#"{"calls":[{"tool":"numbers","args":{},"expect":"numbers"}],"impasse":false}"#.into())
        }
    }
}

#[tokio::test]
async fn continued_loop_stops_on_repeated_tool_rounds_without_new_result() {
    let mock = MockTentacle::new().with_tool("numbers", r#"{"series":[1.0,2.0,3.0]}"#);
    let mut agent = base_agent(Arc::new(RepeatForever)).with_pipeline(build_pipeline(mock, 1000).await);
    let out = agent.run_cycle_continued("keep going").await.unwrap();
    assert!(out.impasse && !out.success, "a repeated identical round is not a success: {out:?}");
    assert!(
        agent.context.reasoning_output.contains("自动接续已停止"),
        "the stop reason must be visible: {}",
        agent.context.reasoning_output
    );
}

struct Alternating {
    n: Arc<Mutex<usize>>,
}

#[async_trait::async_trait]
impl ReasoningAdapter for Alternating {
    async fn reason(&self, prompt: &str, _model: &str, _trace_id: &str) -> Result<String, String> {
        if prompt.contains("Original question:") {
            return Ok("step done".into());
        }
        let mut n = self.n.lock().unwrap();
        *n += 1;
        let key = if *n % 2 == 1 { "a" } else { "b" };
        Ok(format!(
            r#"{{"calls":[{{"tool":"numbers","args":{{"{key}":1}},"expect":"numbers"}}],"impasse":false}}"#
        ))
    }
}

#[tokio::test]
async fn continued_loop_stops_on_a_b_a_cycle_too() {
    let mock = MockTentacle::new().with_tool("numbers", r#"{"series":[1.0,2.0,3.0]}"#);
    let n = Arc::new(Mutex::new(0));
    let reason: Arc<dyn ReasoningAdapter> = Arc::new(Alternating { n: n.clone() });
    let mut agent = base_agent(reason).with_pipeline(build_pipeline(mock, 1000).await);
    let out = agent.run_cycle_continued("keep going").await.unwrap();
    assert!(out.impasse && !out.success, "A→B→A repeats an already seen signature");
    assert_eq!(*n.lock().unwrap(), 3, "it stopped on the second A, not after a turn cap");
}

#[derive(Default)]
struct ConversationMemory {
    appended: Mutex<Vec<(String, String, Vec<(String, String)>)>>,
    cards: Mutex<Vec<Option<String>>>,
}

#[async_trait::async_trait]
impl MemoryAdapter for ConversationMemory {
    async fn query(&self, _query: &str, _include_recessive: bool) -> Result<QueryResult, String> {
        Ok(QueryResult { nodes: vec![], impasse_level: 2, suggested_actions: vec![], provenance: Some(MindProvenance { suggested_mode: "Skilled".into(), effective_mode: "Anchor".into(), negotiation: "mock".into() }), ..Default::default() })
    }

    async fn remember(&self, _content: &str, _parent_ids: &[String]) -> Result<String, String> {
        Ok("mock".into())
    }

    async fn conversation_append(
        &self,
        conversation_id: &str,
        turn_key: &str,
        entries: &[(String, String)],
        card: Option<&str>,
    ) -> Result<u64, String> {
        self.cards.lock().unwrap().push(card.map(str::to_string));
        self.appended.lock().unwrap().push((
            conversation_id.to_string(),
            turn_key.to_string(),
            entries.to_vec(),
        ));
        Ok(2)
    }

    async fn conversation_tail(&self, _conversation_id: &str, limit: u32) -> Result<serde_json::Value, String> {
        assert_eq!(limit, 50);
        Ok(serde_json::json!({
            "entries": [{"seq": 1, "role": "driver", "text": "hi"}],
            "as_of_seq": 1,
            "has_more": false
        }))
    }
}

struct FinalOnly;

#[async_trait::async_trait]
impl ReasoningAdapter for FinalOnly {
    async fn reason(&self, _prompt: &str, _model: &str, _trace_id: &str) -> Result<String, String> {
        Ok("hello from helix".into())
    }
}

#[tokio::test]
async fn completed_turn_is_recorded_as_conversation_tail() {
    let memory = Arc::new(ConversationMemory::default());
    let mut agent = base_agent(Arc::new(FinalOnly));
    agent = agent.with_events(std::sync::Arc::new(std::sync::Mutex::new(anaphase::events::EventRing::new(128))));
    agent.memory = memory.clone();
    let dir = std::env::temp_dir().join(format!("anaphase_conversation_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let event_dir = dir.clone();
    agent.session_events_dir = Some(dir);

    agent.run_cycle_continued("hi").await.unwrap();
    let appended = memory.appended.lock().unwrap();
    assert_eq!(appended.len(), 1);
    assert_eq!(appended[0].1, agent.context.period_id.clone().unwrap());
    assert_eq!(appended[0].2[0], ("driver".to_string(), "hi".to_string()));
    assert_eq!(appended[0].2[1], ("helix".to_string(), "hello from helix".to_string()));
    assert_eq!(agent.context.conversation.as_ref().unwrap()["as_of_seq"], 1);
    assert_eq!(agent.context.memory_impasse_level, 2);
    assert_eq!(agent.context.memory_provenance.as_ref().unwrap().effective_mode, "Anchor");
    let events: String = std::fs::read_dir(&event_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .collect();
    assert!(events.contains("\"memory_impasse_level\":2"), "{events}");
    assert!(events.contains("\"memory_effective_mode\":\"Anchor\""), "{events}");
    assert!(events.contains("\"type\":\"activity\""), "session stream must carry Activity for 经历 replay: {events}");
    assert!(events.contains("\"steps\":[\"Perception\""), "activity steps must carry ordered labels: {events}");
}

#[tokio::test]
async fn client_turn_key_overrides_period_id_for_conversation_append() {
    let memory = Arc::new(ConversationMemory::default());
    let mut agent = base_agent(Arc::new(FinalOnly));
    agent.memory = memory.clone();
    let dir = std::env::temp_dir().join(format!("anaphase_conversation_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    agent.session_events_dir = Some(dir);
    agent.context.conversation_turn_key = Some("client-turn-1".into());

    agent.run_cycle_continued("hi").await.unwrap();
    let appended = memory.appended.lock().unwrap();
    assert_eq!(appended[0].1, "client-turn-1");
}

mod lodestone_binding {
    use super::*;

    struct OnceLodestone;

    #[async_trait::async_trait]
    impl ReasoningAdapter for OnceLodestone {
        async fn reason(&self, prompt: &str, _model: &str, _trace_id: &str) -> Result<String, String> {
            if prompt.contains("Original question:") || prompt.contains("继续上一目标") {
                Ok("done".into())
            } else {
                Ok(r#"{"calls":[{"tool":"lodestone","args":{"op":"read","card":"sessions/c1.md","depth":"lodes"},"expect":"ok"}],"impasse":false}"#.into())
            }
        }
    }

    #[tokio::test]
    async fn a_turn_using_one_theme_card_does_not_set_the_experience_card() {
        let memory = Arc::new(ConversationMemory::default());
        let mut agent = base_agent(Arc::new(OnceLodestone));
        agent.memory = memory.clone();
        let mut pl = build_pipeline(MockTentacle::new(), 1000).await;
        pl.lodestone = Some(memory.clone());
        agent = agent.with_pipeline(pl);
        let dir = std::env::temp_dir().join(format!("anaphase_bind_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        agent.session_events_dir = Some(dir);

        agent.run_cycle_continued("read this card").await.unwrap();
        assert_eq!(memory.cards.lock().unwrap()[0], None, "experience identity is the conversation, not the theme card a tool touched");
    }
}

#[tokio::test]
async fn resume_from_kth_period_makes_the_next_period_its_child() {
    let dir = std::env::temp_dir().join(format!("anaphase_kth_resume_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let pids = [
        "run-aaaaaaaaaaaaaaaa-p1111111111111111",
        "run-aaaaaaaaaaaaaaaa-p2222222222222222",
        "run-aaaaaaaaaaaaaaaa-p3333333333333333",
    ];
    for (i, pid) in pids.iter().enumerate() {
        let mut rows = vec![
            serde_json::json!({"type":"turn/start","period_id":pid,"job_id":"run-aaaaaaaaaaaaaaaa","seq":0,"time":format!("2026-12-19T00:0{i}:00Z"),"data":{}}),
            serde_json::json!({"type":"user/message","period_id":pid,"job_id":"run-aaaaaaaaaaaaaaaa","seq":1,"time":format!("2026-12-19T00:0{i}:01Z"),"data":{"text":format!("q{i}")}}),
        ];
        if i > 0 { rows.push(serde_json::json!({"type":"context/inject","period_id":pid,"job_id":"run-aaaaaaaaaaaaaaaa","seq":2,"time":format!("2026-12-19T00:0{i}:02Z"),"data":{"resume_from":pids[i-1]}})); }
        rows.push(serde_json::json!({"type":"assistant/reply","period_id":pid,"job_id":"run-aaaaaaaaaaaaaaaa","seq":3,"time":format!("2026-12-19T00:0{i}:03Z"),"data":{"text":format!("a{i}")}}));
        std::fs::write(dir.join(format!("{pid}.events.jsonl")), rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();
    }
    let mut agent = base_agent(Arc::new(FinalOnly));
    agent.memory = Arc::new(ConversationMemory::default());
    agent.session_events_dir = Some(dir.clone());
    // the same selected-turn contract must hold in all three declared modes.
    for mode in [anaphase::config::Mode::Drive, anaphase::config::Mode::Partner, anaphase::config::Mode::Survive] {
        let mut m = base_agent(Arc::new(FinalOnly)).with_mode(mode);
        m.memory = Arc::new(ConversationMemory::default());
        m.session_events_dir = Some(dir.clone());
        m.select_experience_at(pids[0], pids[1]).await.unwrap();
        assert_eq!(m.context.resume_period.as_deref(), Some(pids[1]), "same selected-period contract in every mode");
    }
    // select the SECOND period (not the last): it must become the lineage parent.
    agent.select_experience_at(pids[0], pids[1]).await.unwrap();
    assert_eq!(agent.context.resume_period.as_deref(), Some(pids[1]));
    agent.run_cycle("next").await.unwrap();
    let mut found = false;
    for e in std::fs::read_dir(&dir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.ends_with(".events.jsonl") || pids.iter().any(|p| name == format!("{p}.events.jsonl")) { continue; }
        for line in std::fs::read_to_string(e.path()).unwrap().lines() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                if v["type"] == "context/inject" && v["data"]["resume_from"] == pids[1] { found = true; }
            }
        }
    }
    assert!(found, "the new period must carry context/inject.resume_from = the selected 2nd period, not the last one");
}

#[tokio::test]
async fn select_experience_at_does_not_require_mind_tail() {
    let dir = std::env::temp_dir().join(format!("anaphase_kth_nomind_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let pids = ["run-bbbbbbbbbbbbbbbb-p1111111111111111", "run-bbbbbbbbbbbbbbbb-p2222222222222222"];
    for (i, pid) in pids.iter().enumerate() {
        let mut rows = vec![serde_json::json!({"type":"turn/start","period_id":pid,"job_id":"run-bbbbbbbbbbbbbbbb","seq":0,"time":format!("2026-12-19T00:0{i}:00Z"),"data":{}}), serde_json::json!({"type":"user/message","period_id":pid,"job_id":"run-bbbbbbbbbbbbbbbb","seq":1,"time":format!("2026-12-19T00:0{i}:01Z"),"data":{"text":format!("q{i}")}})];
        if i > 0 { rows.push(serde_json::json!({"type":"context/inject","period_id":pid,"job_id":"run-bbbbbbbbbbbbbbbb","seq":2,"time":format!("2026-12-19T00:0{i}:02Z"),"data":{"resume_from":pids[i-1]}})); }
        std::fs::write(dir.join(format!("{pid}.events.jsonl")), rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();
    }
    let mut agent = base_agent(Arc::new(FinalOnly)); // Noop memory: conversation_tail returns Err
    agent.session_events_dir = Some(dir);
    agent.select_experience_at(pids[0], pids[0]).await.expect("Mind tail failure must not block selecting an experience");
    assert_eq!(agent.context.resume_period.as_deref(), Some(pids[0]));
}
