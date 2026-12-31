//! Foundation runtime: runs one real task through the kernel while keeping
//! every external capability behind an adapter contract — memory only through
//! Helix-Mind, reasoning through its adapter, every action through Tentacle,
//! and persistence only through the kernel's existing session-event journal.

pub mod action;
pub mod approval;
pub mod control;
mod main_path;
mod period;
mod prompt;

pub use action::{ActionPort, ActionResponse, TentacleAction};
pub use approval::{ApprovalPresentation, ApprovalRegistry, ResumeOutcome};
pub use control::{ControlChain, RoutePort};
pub use period::{conversation_history, inspect_period, PeriodInspection};

use crate::adapters::{MemoryAdapter, MemoryNode, ReasoningAdapter};
use crate::contract::{derive_job_id, derive_seen_bloom};
use crate::criteria::{exec_ok, CheckReport};
use crate::evidence::EvidenceRecord;
use crate::hitl::HITLApprover;
use crate::kernel::{
    Checkpoint, IdentityObservation, JobState, JobStatus, Kernel, KernelError, MemoryObservation, RouteObservation, SessionJournal,
    StepState,
};
use crate::ledger::{Clock, LedgerRecord};
use crate::session_events::try_allocate_period_id;
use crate::trace::Redaction;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug)]
pub enum RuntimeError {
    Identity(String),
    Kernel(KernelError),
    InvalidTask(String),
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RuntimeError::Identity(m) => write!(f, "identity error: {m}"),
            RuntimeError::Kernel(e) => write!(f, "kernel error: {e}"),
            RuntimeError::InvalidTask(m) => write!(f, "invalid task: {m}"),
        }
    }
}

impl std::error::Error for RuntimeError {}

impl From<KernelError> for RuntimeError {
    fn from(value: KernelError) -> Self {
        Self::Kernel(value)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskRequest {
    pub input: String,
}

/// Explicit continuation context resolved before side effects: the unique
/// parent period id (recorded as journal lineage) and the bounded previous
/// conversation text rebuilt deterministically from the existing journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Continuation {
    pub parent_period_id: String,
    pub history: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskReport {
    pub period_id: String,
    pub job_id: String,
    pub status: JobStatus,
    pub reply: Option<String>,
    pub failure_reason: Option<String>,
    pub evidence_ids: Vec<String>,
    pub memory_node_ids: Vec<String>,
    pub memory_degraded: Option<String>,
    pub checkpoints: Vec<Checkpoint>,
    pub journal_path: String,
    /// Present when a control chain resolved a model route for this task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<RouteObservation>,
    /// Continuation parent period id when this period is a follow-up turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_period_id: Option<String>,
    /// Live-agent-compatible memory summary JSON string (nodes/newest/tools).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_summary: Option<String>,
    /// Named degradation reasons from the identity/tool prompt assembly.
    #[serde(default)]
    pub identity_degraded: Vec<String>,
    /// Public pending-approval presentation when status is ApprovalPending.
    /// Never carries the one-time approval handle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ApprovalPresentation>,
}

pub struct FoundationRuntime {
    memory: Arc<dyn MemoryAdapter>,
    reason: Arc<dyn ReasoningAdapter>,
    action: Arc<dyn ActionPort>,
    session_events_dir: PathBuf,
    redact: Redaction,
    clock: Arc<dyn Clock>,
    identity_labels: BTreeMap<String, String>,
    control: Option<ControlChain>,
    identity_observation: Option<IdentityObservation>,
    approval_registry: Arc<ApprovalRegistry>,
}

impl FoundationRuntime {
    pub fn new(
        memory: Arc<dyn MemoryAdapter>,
        reason: Arc<dyn ReasoningAdapter>,
        action: Arc<dyn ActionPort>,
        session_events_dir: PathBuf,
        redact: Redaction,
        clock: Arc<dyn Clock>,
        identity_labels: BTreeMap<String, String>,
    ) -> Self {
        Self {
            memory,
            reason,
            action,
            session_events_dir,
            redact,
            clock,
            identity_labels,
            control: None,
            identity_observation: None,
            approval_registry: Arc::new(ApprovalRegistry::new()),
        }
    }

    /// Share one in-memory approval registry across requests in this process.
    pub fn with_approval_registry(mut self, registry: Arc<ApprovalRegistry>) -> Self {
        self.approval_registry = registry;
        self
    }

    pub fn approval_registry(&self) -> Arc<ApprovalRegistry> {
        Arc::clone(&self.approval_registry)
    }

    /// Attach the production control chain (route, HITL/safety audit, Tuck
    /// gate, bounded multi-round planning). Without it Foundation 1 behavior
    /// is unchanged.
    pub fn with_control(mut self, control: ControlChain) -> Self {
        self.control = Some(control);
        self
    }

    /// Attach the identity/tool prompt assembly observation so the controlled
    /// kernel journal records it (including explicit degradation reasons).
    pub fn with_identity_observation(mut self, observation: IdentityObservation) -> Self {
        self.identity_observation = Some(observation);
        self
    }

    pub async fn run_task(&self, request: TaskRequest) -> Result<TaskReport, RuntimeError> {
        self.run_task_with_continuation(request, None).await
    }

    pub async fn run_task_with_continuation(
        &self,
        request: TaskRequest,
        continuation: Option<Continuation>,
    ) -> Result<TaskReport, RuntimeError> {
        if self.control.is_some() {
            return self.run_controlled(request, continuation).await;
        }
        if continuation.is_some() {
            return Err(RuntimeError::InvalidTask("continuation requires the controlled foundation runtime".to_string()));
        }
        if request.input.trim().is_empty() {
            return Err(RuntimeError::InvalidTask("task input is empty".to_string()));
        }
        let job_id = derive_job_id(&request.input);
        let period_id = try_allocate_period_id(&job_id, self.clock.now()).map_err(RuntimeError::Identity)?;
        let mut journal = SessionJournal::create(self.session_events_dir.clone(), &period_id, &job_id, self.redact.clone())?;
        let mut kernel = Kernel::new(&period_id, &job_id, self.clock.clone());
        kernel.start(&mut journal, &request.input)?;
        kernel.checkpoint(&mut journal, "job_started")?;

        let (observation, nodes) = self.observe_memory(&request.input).await;
        kernel.record_memory(&mut journal, observation)?;
        kernel.checkpoint(&mut journal, "memory_observed")?;

        let raw_plan = self.reason.reason(&prompt::plan_prompt(&request.input, &nodes), "foundation", &period_id).await;
        let raw_plan = match raw_plan {
            Ok(text) => text,
            Err(e) => {
                self.fail_with_verdict(&mut kernel, &mut journal, false, &format!("reasoning_plan_failed: {e}"))?;
                return Ok(report(&kernel, &journal));
            }
        };
        let decision = match prompt::interpret_plan(&raw_plan) {
            Ok(d) => d,
            Err(reason) => {
                self.fail_with_verdict(&mut kernel, &mut journal, false, &reason)?;
                return Ok(report(&kernel, &journal));
            }
        };
        match decision {
            prompt::PlanDecision::Answer(raw_answer) => {
                let answer = match prompt::interpret_final(&raw_answer) {
                    Ok(a) => a,
                    Err(e) => {
                        self.fail_with_verdict(&mut kernel, &mut journal, false, &format!("answer_rejected: {e}"))?;
                        return Ok(report(&kernel, &journal));
                    }
                };
                kernel.record_reply(&mut journal, &answer)?;
                let record = verdict_record(&kernel, &job_id, true, kernel.clock_now());
                kernel.record_ledger(&mut journal, record)?;
                kernel.checkpoint(&mut journal, "verdict")?;
                kernel.complete(&mut journal)?;
            }
            prompt::PlanDecision::Execute(calls) => {
                kernel.record_plan(&mut journal, calls)?;
                kernel.checkpoint(&mut journal, "plan")?;
                if let Some(early) = self.execute_steps(&mut kernel, &mut journal, &period_id, &job_id).await? {
                    let _ = early;
                    return Ok(report(&kernel, &journal));
                }
                let evidence = evidence_list(&kernel);
                let raw_final =
                    self.reason.reason(&prompt::final_prompt(&request.input, &nodes, &evidence), "foundation", &period_id).await;
                let raw_final = match raw_final {
                    Ok(text) => text,
                    Err(e) => {
                        self.fail_with_verdict(&mut kernel, &mut journal, false, &format!("reasoning_final_failed: {e}"))?;
                        return Ok(report(&kernel, &journal));
                    }
                };
                let answer = match prompt::interpret_final(&raw_final) {
                    Ok(a) => a,
                    Err(e) => {
                        self.fail_with_verdict(&mut kernel, &mut journal, false, &format!("final_answer_rejected: {e}"))?;
                        return Ok(report(&kernel, &journal));
                    }
                };
                kernel.record_reply(&mut journal, &answer)?;
                let record = verdict_record(&kernel, &job_id, true, kernel.clock_now());
                kernel.record_ledger(&mut journal, record)?;
                kernel.checkpoint(&mut journal, "verdict")?;
                kernel.complete(&mut journal)?;
            }
        }
        Ok(report(&kernel, &journal))
    }

    async fn observe_memory(&self, input: &str) -> (MemoryObservation, Vec<MemoryNode>) {
        match self.memory.query(input, false).await {
            Ok(result) => {
                let node_ids = result.nodes.iter().map(|n| n.id.clone()).collect();
                (MemoryObservation { node_ids, trace_id: result.trace_id, degraded: None }, result.nodes)
            }
            Err(e) => (MemoryObservation { node_ids: Vec::new(), trace_id: None, degraded: Some(e) }, Vec::new()),
        }
    }

    /// Returns Some(reason) when the task already failed and was recorded.
    async fn execute_steps(
        &self,
        kernel: &mut Kernel,
        journal: &mut SessionJournal,
        period_id: &str,
        job_id: &str,
    ) -> Result<Option<String>, RuntimeError> {
        let mut steps: Vec<StepState> = kernel.state().steps.values().cloned().collect();
        steps.sort_by_key(|s| s.index);
        let identity_label = self.identity_labels.get("identity").cloned();
        for step in steps {
            let params = serde_json::to_string(&step.args).map_err(|e| RuntimeError::InvalidTask(format!("serialize args: {e}")))?;
            if HITLApprover::is_high_risk_call(&step.tool, &params) {
                let reason = HITLApprover::capability_undeclared_reason().to_string();
                kernel.block_step(journal, &step.id, &reason)?;
                let record = LedgerRecord::blocked(job_id, &step.tool, step.index, &reason, identity_label.as_deref());
                kernel.record_ledger(journal, record)?;
                kernel.checkpoint(journal, "blocked")?;
                kernel.fail(journal, &format!("blocked: {reason}"))?;
                return Ok(Some(reason));
            }
            kernel.start_step(journal, &step.id)?;
            let trace_id = format!("{period_id}#{}", step.index);
            let bloom = derive_seen_bloom(&step.tool, &params);
            let outcome = self.action.execute(&step.tool, &params, &trace_id, self.identity_labels.clone(), bloom).await;
            match outcome {
                Err(crate::adapters::tentacle::TentacleExecutionError::ApprovalPending(pending)) => {
                    let body = "approval_pending_requires_controlled_runtime";
                    let evidence = EvidenceRecord::new(job_id, step.index, &step.tool, step.expect.clone(), false, body, 0);
                    kernel.finish_step(journal, &step.id, evidence)?;
                    let record = LedgerRecord::approval_pending(
                        job_id,
                        &step.tool,
                        step.index,
                        &pending.request_id,
                        pending.expires_at_ms,
                        &pending.action_fingerprint,
                        &pending.critical_reason,
                        identity_label.as_deref(),
                    );
                    kernel.record_ledger(journal, record)?;
                    kernel.checkpoint(journal, "approval_pending")?;
                    kernel.fail(journal, body)?;
                    return Ok(Some(body.to_string()));
                }
                Err(err) => {
                    let transport = err.detail_named();
                    let class =
                        if matches!(err, crate::adapters::tentacle::TentacleExecutionError::Other(_)) { "transport" } else { err.code() };
                    let evidence = EvidenceRecord::new(job_id, step.index, &step.tool, step.expect.clone(), false, &transport, 0);
                    kernel.finish_step(journal, &step.id, evidence)?;
                    let record =
                        LedgerRecord::execution_failed(job_id, &step.tool, step.index, class, &transport, identity_label.as_deref());
                    kernel.record_ledger(journal, record)?;
                    kernel.checkpoint(journal, "execution_failed")?;
                    kernel.fail(journal, &format!("tool_transport_failed: {}#{}", step.tool, step.index))?;
                    return Ok(Some(transport));
                }
                Ok(resp) => {
                    let body = if resp.ok { resp.data } else { resp.error };
                    let evidence =
                        EvidenceRecord::new(job_id, step.index, &step.tool, step.expect.clone(), resp.ok, &body, resp.duration_ms);
                    let ok = evidence.ok;
                    kernel.finish_step(journal, &step.id, evidence)?;
                    kernel.checkpoint(journal, &format!("step-{}", step.index))?;
                    if !ok {
                        let reason = format!("tool_failed: {}#{}", step.tool, step.index);
                        self.fail_with_verdict(kernel, journal, false, &reason)?;
                        return Ok(Some(reason));
                    }
                }
            }
        }
        Ok(None)
    }

    fn fail_with_verdict(
        &self,
        kernel: &mut Kernel,
        journal: &mut SessionJournal,
        answer_ok: bool,
        reason: &str,
    ) -> Result<(), RuntimeError> {
        let job_id = kernel.job_id().to_string();
        let record = verdict_record(kernel, &job_id, answer_ok, kernel.clock_now());
        kernel.record_ledger(journal, record)?;
        kernel.checkpoint(journal, "verdict")?;
        kernel.fail(journal, reason)?;
        Ok(())
    }
}

fn evidence_list(kernel: &Kernel) -> Vec<EvidenceRecord> {
    let mut evidence: Vec<EvidenceRecord> = kernel.state().evidence.values().cloned().collect();
    evidence.sort_by_key(|e| e.call_index);
    evidence
}

fn verdict_record(kernel: &Kernel, job_id: &str, answer_ok: bool, now: u64) -> LedgerRecord {
    let evidence = evidence_list(kernel);
    let mut reports: Vec<CheckReport> = evidence
        .iter()
        .map(|e| {
            let mut report = exec_ok(e.ok);
            report = report.with_provenance(e.expect.as_str(), &e.evidence_id);
            if !e.ok {
                report.detail = format!("{} (tool returned ok=false)", report.detail);
            }
            report
        })
        .collect();
    reports.push(CheckReport {
        check: "answer.final".to_string(),
        passed: answer_ok,
        detail: if answer_ok { "non-empty natural-language answer recorded".to_string() } else { "final answer not delivered".to_string() },
        judge: "rule".to_string(),
        gate: "hard".to_string(),
        expect: "text".to_string(),
        evidence_id: String::new(),
    });
    let evidence_ids = evidence.iter().map(|e| e.evidence_id.clone()).collect();
    let all_ok = answer_ok && evidence.iter().all(|e| e.ok);
    if all_ok {
        LedgerRecord::met(job_id, evidence_ids, reports)
    } else {
        LedgerRecord::unmet(job_id, evidence_ids, reports, now, None)
    }
}

fn report(kernel: &Kernel, journal: &SessionJournal) -> TaskReport {
    let state: &JobState = kernel.state();
    let (memory_node_ids, memory_degraded) = match &state.memory {
        Some(m) => (m.node_ids.clone(), m.degraded.clone()),
        None => (Vec::new(), None),
    };
    TaskReport {
        period_id: state.period_id.clone(),
        job_id: state.job_id.clone(),
        status: state.status,
        reply: state.reply.clone(),
        failure_reason: state.failure_reason.clone(),
        evidence_ids: state.evidence_ids(),
        memory_node_ids,
        memory_degraded,
        checkpoints: state.checkpoints.clone(),
        journal_path: journal.path().display().to_string(),
        route: None,
        parent_period_id: state.parent_period_id.clone(),
        memory_summary: None,
        identity_degraded: Vec::new(),
        approval: state.pending_approval.as_ref().map(ApprovalPresentation::from_state),
    }
}
