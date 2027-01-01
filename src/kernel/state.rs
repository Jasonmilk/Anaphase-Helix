//! Deterministic kernel state machine: job/step ownership, transitions,
//! checkpoints and wakeups. This module has no adapters, network, LLM or UI
//! dependencies; every fact is folded from `KernelEvent`s in journal order.

use crate::contract::{Call, Expect};
use crate::evidence::EvidenceRecord;
use crate::ledger::LedgerRecord;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;

/// Schema version stamped on every kernel payload written into the session
/// journal. Bumped only with an explicit migration.
pub const KERNEL_SCHEMA: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    New,
    Running,
    Completed,
    Failed,
    /// The current step stopped at a Tentacle Critical approval challenge.
    /// No side effect happened; only an explicit continuation may resume it.
    ApprovalPending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepState {
    pub id: String,
    pub index: u32,
    pub tool: String,
    pub args: BTreeMap<String, serde_json::Value>,
    pub expect: Expect,
    pub deps: Vec<String>,
    pub status: StepStatus,
    #[serde(default)]
    pub blocked_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryObservation {
    pub node_ids: Vec<String>,
    #[serde(default)]
    pub trace_id: Option<String>,
    /// Present when Mind was unavailable; never a silent empty result.
    #[serde(default)]
    pub degraded: Option<String>,
}

/// Prompt-identity/tool-catalog assembly observation. Like route/safety
/// observations this is excluded from `DigestView` so existing checkpoint
/// digests stay byte-identical; it is still journaled and replayed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct IdentityObservation {
    #[serde(default)]
    pub degraded: Vec<String>,
    #[serde(default)]
    pub identity_chars: usize,
    #[serde(default)]
    pub tool_count: usize,
    /// Tool names returned by Tentacle's manifest list (empty if unavailable).
    #[serde(default)]
    pub tools: Vec<String>,
}

/// Control-chain observation owned by the kernel (no model-routing types leak
/// into kernel state; `DigestView` deliberately excludes observations so
/// existing Foundation 1 checkpoints keep their exact digest).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteObservation {
    pub mode: String,
    pub policy: String,
    #[serde(default)]
    pub supplier_id: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    /// R3 (ADR-0061) optional audit fields; absent on old rows/direct mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_endpoint_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_binding: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowlist_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_call: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeupStatus {
    Pending,
    Fired,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Wakeup {
    pub id: String,
    pub due_at: u64,
    pub reason: String,
    pub status: WakeupStatus,
    #[serde(default)]
    pub created_at: Option<u64>,
    #[serde(default)]
    pub fired_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub label: String,
    pub at: u64,
    pub state_sha256: String,
}

/// Public fields of a pending Tentacle Critical approval. The one-time handle
/// is never part of kernel state, journal events, ledger records or reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingApprovalState {
    pub request_id: String,
    pub tool: String,
    pub index: u32,
    pub expires_at_ms: u64,
    pub action_fingerprint: String,
    pub critical_reason: String,
}

/// Typed kernel event. The timestamp (`at`) belongs to the kernel clock and is
/// also rendered into the journal row's `time` field (single writer).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KernelEvent {
    JobStarted {
        job_id: String,
        at: u64,
    },
    InputRecorded {
        text: String,
        at: u64,
    },
    /// Explicit continuation lineage: this period continues `parent_period_id`.
    ContinuationRecorded {
        parent_period_id: String,
        at: u64,
    },
    IdentityAssembled {
        observation: IdentityObservation,
        at: u64,
    },
    MemoryObserved {
        observation: MemoryObservation,
        at: u64,
    },
    PlanRecorded {
        calls: Vec<Call>,
        at: u64,
    },
    RoundPlanned {
        round: u32,
        calls: Vec<Call>,
        at: u64,
    },
    ModelRouted {
        observation: RouteObservation,
        at: u64,
    },
    SafetyChecked {
        tool: String,
        index: u32,
        high_risk: bool,
        hitl_outcome: String,
        audit_outcome: Option<String>,
        cleared: bool,
        reason: Option<String>,
        at: u64,
    },
    SecurityGateChecked {
        tool: String,
        index: u32,
        presence: String,
        verdict: String,
        permits: bool,
        reason: Option<String>,
        at: u64,
    },
    StepStarted {
        step_id: String,
        tool: String,
        index: u32,
        args: BTreeMap<String, serde_json::Value>,
        at: u64,
    },
    StepFinished {
        step_id: String,
        evidence: EvidenceRecord,
        at: u64,
    },
    StepBlocked {
        step_id: String,
        tool: String,
        index: u32,
        reason: String,
        at: u64,
    },
    ApprovalPendingRequested {
        tool: String,
        index: u32,
        request_id: String,
        expires_at_ms: u64,
        action_fingerprint: String,
        critical_reason: String,
        at: u64,
    },
    ApprovalResumed {
        request_id: String,
        tool: String,
        index: u32,
        outcome: String,
        at: u64,
    },
    LedgerRecorded {
        record: LedgerRecord,
        at: u64,
    },
    ReplyRecorded {
        text: String,
        at: u64,
    },
    WakeupScheduled {
        wakeup_id: String,
        due_at: u64,
        reason: String,
        at: u64,
    },
    WakeupFired {
        wakeup_id: String,
        fired_at: u64,
        at: u64,
    },
    Checkpointed {
        label: String,
        state_sha256: String,
        at: u64,
    },
    JobCompleted {
        at: u64,
    },
    JobFailed {
        reason: String,
        at: u64,
    },
}

impl KernelEvent {
    pub fn at(&self) -> u64 {
        match self {
            KernelEvent::JobStarted { at, .. }
            | KernelEvent::InputRecorded { at, .. }
            | KernelEvent::ContinuationRecorded { at, .. }
            | KernelEvent::IdentityAssembled { at, .. }
            | KernelEvent::MemoryObserved { at, .. }
            | KernelEvent::PlanRecorded { at, .. }
            | KernelEvent::RoundPlanned { at, .. }
            | KernelEvent::ModelRouted { at, .. }
            | KernelEvent::SafetyChecked { at, .. }
            | KernelEvent::SecurityGateChecked { at, .. }
            | KernelEvent::StepStarted { at, .. }
            | KernelEvent::StepFinished { at, .. }
            | KernelEvent::StepBlocked { at, .. }
            | KernelEvent::ApprovalPendingRequested { at, .. }
            | KernelEvent::ApprovalResumed { at, .. }
            | KernelEvent::LedgerRecorded { at, .. }
            | KernelEvent::ReplyRecorded { at, .. }
            | KernelEvent::WakeupScheduled { at, .. }
            | KernelEvent::WakeupFired { at, .. }
            | KernelEvent::Checkpointed { at, .. }
            | KernelEvent::JobCompleted { at }
            | KernelEvent::JobFailed { at, .. } => *at,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            KernelEvent::JobStarted { .. } => "job_started",
            KernelEvent::InputRecorded { .. } => "input_recorded",
            KernelEvent::ContinuationRecorded { .. } => "continuation_recorded",
            KernelEvent::IdentityAssembled { .. } => "identity_assembled",
            KernelEvent::MemoryObserved { .. } => "memory_observed",
            KernelEvent::PlanRecorded { .. } => "plan_recorded",
            KernelEvent::RoundPlanned { .. } => "round_planned",
            KernelEvent::ModelRouted { .. } => "model_routed",
            KernelEvent::SafetyChecked { .. } => "safety_checked",
            KernelEvent::SecurityGateChecked { .. } => "security_gate_checked",
            KernelEvent::StepStarted { .. } => "step_started",
            KernelEvent::StepFinished { .. } => "step_finished",
            KernelEvent::StepBlocked { .. } => "step_blocked",
            KernelEvent::ApprovalPendingRequested { .. } => "approval_pending_requested",
            KernelEvent::ApprovalResumed { .. } => "approval_resumed",
            KernelEvent::LedgerRecorded { .. } => "ledger_recorded",
            KernelEvent::ReplyRecorded { .. } => "reply_recorded",
            KernelEvent::WakeupScheduled { .. } => "wakeup_scheduled",
            KernelEvent::WakeupFired { .. } => "wakeup_fired",
            KernelEvent::Checkpointed { .. } => "checkpointed",
            KernelEvent::JobCompleted { .. } => "job_completed",
            KernelEvent::JobFailed { .. } => "job_failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum KernelError {
    EmptyLog,
    SequenceGap { expected: u64, got: u64 },
    NonMonotonicTime { prev: u64, got: u64 },
    JobAlreadyStarted,
    JobIdMismatch { expected: String, got: String },
    NotRunning { status: JobStatus },
    AlreadyTerminal { status: JobStatus },
    EmptyInput,
    MemoryAlreadyObserved,
    PlanAlreadyRecorded,
    RoundOutOfOrder { round: u32 },
    UnknownStep { step_id: String },
    StepNotPending { step_id: String, status: StepStatus },
    StepNotRunning { step_id: String, status: StepStatus },
    DependencyNotSatisfied { step_id: String, dep: String, status: StepStatus },
    EvidenceMismatch { expected_job: String, expected_index: u32, got_job: String, got_index: u32 },
    DuplicateEvidence { evidence_id: String },
    DuplicateInput,
    ContinuationAlreadyRecorded,
    InvalidContinuation { parent_period_id: String },
    StepEventMismatch { step_id: String, field: &'static str },
    ReplyAlreadyRecorded,
    EmptyReply,
    EmptyReason { field: &'static str },
    StepsNotComplete,
    MissingMetVerdict,
    LedgerJobMismatch { expected: String, got: String },
    WakeupAlreadyScheduled { wakeup_id: String },
    UnknownWakeup { wakeup_id: String },
    WakeupNotPending { wakeup_id: String, status: WakeupStatus },
    WakeupNotDue { wakeup_id: String, due_at: u64, now: u64 },
    CheckpointMismatch { label: String, expected: String, actual: String },
    PeriodExists { period_id: String },
    PeriodNotFound { period_id: String },
    JournalMismatch { expected_period: String, got_period: String },
    JournalIo { message: String },
    MissingKernelPayload { seq: u64, event_type: String },
    UnsupportedSchema { seq: u64, schema: u64 },
    RowTimeMismatch { seq: u64, row_time: String, event_at: u64 },
    RowIdentityMismatch { seq: u64, field: &'static str, expected: String, got: String },
    BadKernelPayload { seq: u64, message: String },
    CanonicalizationFailed { message: String },
}

impl fmt::Display for KernelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for KernelError {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobState {
    pub period_id: String,
    pub job_id: String,
    pub status: JobStatus,
    pub input: Option<String>,
    pub memory: Option<MemoryObservation>,
    pub steps: BTreeMap<String, StepState>,
    pub evidence: BTreeMap<String, EvidenceRecord>,
    pub ledger: Vec<LedgerRecord>,
    pub reply: Option<String>,
    pub failure_reason: Option<String>,
    pub wakeups: BTreeMap<String, Wakeup>,
    pub checkpoints: Vec<Checkpoint>,
    /// Continuation parent period id when this period is a follow-up turn.
    /// `DigestView` skips it when None, so Foundation 1 checkpoint digests
    /// remain byte-identical; a continuation period commits its lineage.
    #[serde(default)]
    pub parent_period_id: Option<String>,
    /// Pending Critical approval for the running step; public fields only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_approval: Option<PendingApprovalState>,
    #[serde(default)]
    pub last_at: Option<u64>,
}

#[derive(Serialize)]
struct DigestView<'a> {
    period_id: &'a str,
    job_id: &'a str,
    status: &'a JobStatus,
    input: &'a Option<String>,
    memory: &'a Option<MemoryObservation>,
    steps: &'a BTreeMap<String, StepState>,
    evidence: &'a BTreeMap<String, EvidenceRecord>,
    ledger: &'a Vec<LedgerRecord>,
    reply: &'a Option<String>,
    failure_reason: &'a Option<String>,
    wakeups: &'a BTreeMap<String, Wakeup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_period_id: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending_approval: &'a Option<PendingApprovalState>,
}

impl JobState {
    pub fn new(period_id: &str, job_id: &str) -> Self {
        Self {
            period_id: period_id.to_string(),
            job_id: job_id.to_string(),
            status: JobStatus::New,
            input: None,
            memory: None,
            steps: BTreeMap::new(),
            evidence: BTreeMap::new(),
            ledger: Vec::new(),
            reply: None,
            failure_reason: None,
            wakeups: BTreeMap::new(),
            checkpoints: Vec::new(),
            parent_period_id: None,
            pending_approval: None,
            last_at: None,
        }
    }

    /// Canonical SHA-256 of the business state. Checkpoints and bookkeeping
    /// timestamps are excluded so a checkpoint proves what was true when taken.
    pub fn digest(&self) -> String {
        let view = DigestView {
            period_id: &self.period_id,
            job_id: &self.job_id,
            status: &self.status,
            input: &self.input,
            memory: &self.memory,
            steps: &self.steps,
            evidence: &self.evidence,
            ledger: &self.ledger,
            reply: &self.reply,
            failure_reason: &self.failure_reason,
            wakeups: &self.wakeups,
            parent_period_id: &self.parent_period_id,
            pending_approval: &self.pending_approval,
        };
        let bytes = serde_json::to_vec(&view).unwrap_or_default();
        let digest = Sha256::digest(&bytes);
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn step(&self, step_id: &str) -> Result<&StepState, KernelError> {
        self.steps.get(step_id).ok_or_else(|| KernelError::UnknownStep { step_id: step_id.to_string() })
    }

    pub fn pending_step_ids(&self) -> Vec<String> {
        self.steps.values().filter(|s| s.status == StepStatus::Pending).map(|s| s.id.clone()).collect()
    }

    pub fn evidence_ids(&self) -> Vec<String> {
        self.evidence.keys().cloned().collect()
    }

    pub fn apply_event(&mut self, event: &KernelEvent) -> Result<(), KernelError> {
        let at = event.at();
        if let Some(prev) = self.last_at {
            if at < prev {
                return Err(KernelError::NonMonotonicTime { prev, got: at });
            }
        }
        if matches!(self.status, JobStatus::Completed | JobStatus::Failed) {
            return Err(KernelError::AlreadyTerminal { status: self.status });
        }
        // A job waiting for approval may only append its checkpoint; every
        // other event requires Running and fails closed.
        if self.status == JobStatus::ApprovalPending && !matches!(event, KernelEvent::Checkpointed { .. }) {
            return Err(KernelError::NotRunning { status: self.status });
        }
        match event {
            KernelEvent::JobStarted { job_id, .. } => {
                if self.status != JobStatus::New {
                    return Err(KernelError::JobAlreadyStarted);
                }
                if job_id != &self.job_id {
                    return Err(KernelError::JobIdMismatch { expected: self.job_id.clone(), got: job_id.clone() });
                }
                self.status = JobStatus::Running;
            }
            KernelEvent::InputRecorded { text, .. } => {
                self.require_running()?;
                if self.input.is_some() {
                    return Err(KernelError::DuplicateInput);
                }
                if text.trim().is_empty() {
                    return Err(KernelError::EmptyInput);
                }
                self.input = Some(text.clone());
            }
            KernelEvent::ContinuationRecorded { parent_period_id, .. } => {
                self.require_running()?;
                if self.parent_period_id.is_some() {
                    return Err(KernelError::ContinuationAlreadyRecorded);
                }
                if parent_period_id.trim().is_empty() || parent_period_id == &self.period_id {
                    return Err(KernelError::InvalidContinuation { parent_period_id: parent_period_id.clone() });
                }
                self.parent_period_id = Some(parent_period_id.clone());
            }
            KernelEvent::IdentityAssembled { .. } => {
                self.require_running()?;
            }
            KernelEvent::MemoryObserved { observation, .. } => {
                self.require_running()?;
                if self.memory.is_some() {
                    return Err(KernelError::MemoryAlreadyObserved);
                }
                self.memory = Some(observation.clone());
            }
            KernelEvent::PlanRecorded { calls, .. } => {
                self.require_running()?;
                if !self.steps.is_empty() {
                    return Err(KernelError::PlanAlreadyRecorded);
                }
                for (i, call) in calls.iter().enumerate() {
                    let id = format!("s{i}");
                    let deps = if i == 0 { vec![] } else { vec![format!("s{}", i - 1)] };
                    self.steps.insert(
                        id.clone(),
                        StepState {
                            id,
                            index: i as u32,
                            tool: call.tool.clone(),
                            args: call.args.clone(),
                            expect: call.expect.clone().unwrap_or(Expect::Ok),
                            deps,
                            status: StepStatus::Pending,
                            blocked_reason: None,
                        },
                    );
                }
            }
            KernelEvent::RoundPlanned { round, calls, .. } => {
                self.require_running()?;
                if *round == 0 || calls.is_empty() {
                    return Err(KernelError::RoundOutOfOrder { round: *round });
                }
                if self.steps.is_empty() || self.steps.values().any(|s| s.status != StepStatus::Succeeded) {
                    return Err(KernelError::RoundOutOfOrder { round: *round });
                }
                let last = self.steps.values().max_by_key(|s| s.index).expect("steps non-empty");
                let start = last.index as usize + 1;
                let mut prev_id = last.id.clone();
                for (i, call) in calls.iter().enumerate() {
                    let id = format!("r{round}s{i}");
                    if self.steps.contains_key(&id) {
                        return Err(KernelError::RoundOutOfOrder { round: *round });
                    }
                    let deps = vec![prev_id.clone()];
                    self.steps.insert(
                        id.clone(),
                        StepState {
                            id: id.clone(),
                            index: (start + i) as u32,
                            tool: call.tool.clone(),
                            args: call.args.clone(),
                            expect: call.expect.clone().unwrap_or(Expect::Ok),
                            deps,
                            status: StepStatus::Pending,
                            blocked_reason: None,
                        },
                    );
                    prev_id = id;
                }
            }
            KernelEvent::ModelRouted { .. } | KernelEvent::SafetyChecked { .. } | KernelEvent::SecurityGateChecked { .. } => {
                self.require_running()?;
            }
            KernelEvent::StepStarted { step_id, tool, index, args, .. } => {
                self.require_running()?;
                let step = self.step(step_id)?.clone();
                if tool != &step.tool || *index != step.index || args != &step.args {
                    return Err(KernelError::StepEventMismatch { step_id: step.id.clone(), field: "start" });
                }
                if step.status != StepStatus::Pending {
                    return Err(KernelError::StepNotPending { step_id: step.id.clone(), status: step.status });
                }
                for dep in &step.deps {
                    let dep_state = self.step(dep)?;
                    if dep_state.status != StepStatus::Succeeded {
                        return Err(KernelError::DependencyNotSatisfied {
                            step_id: step.id.clone(),
                            dep: dep.clone(),
                            status: dep_state.status,
                        });
                    }
                }
                self.steps.get_mut(step_id).expect("step exists").status = StepStatus::Running;
            }
            KernelEvent::StepFinished { step_id, evidence, .. } => {
                self.require_running()?;
                let step = self.step(step_id)?.clone();
                if step.status != StepStatus::Running {
                    return Err(KernelError::StepNotRunning { step_id: step.id.clone(), status: step.status });
                }
                if evidence.job_id != self.job_id || evidence.call_index != step.index {
                    return Err(KernelError::EvidenceMismatch {
                        expected_job: self.job_id.clone(),
                        expected_index: step.index,
                        got_job: evidence.job_id.clone(),
                        got_index: evidence.call_index,
                    });
                }
                if self.evidence.contains_key(&evidence.evidence_id) {
                    return Err(KernelError::DuplicateEvidence { evidence_id: evidence.evidence_id.clone() });
                }
                self.evidence.insert(evidence.evidence_id.clone(), evidence.clone());
                self.steps.get_mut(step_id).expect("step exists").status =
                    if evidence.ok { StepStatus::Succeeded } else { StepStatus::Failed };
            }
            KernelEvent::StepBlocked { step_id, tool, index, reason, .. } => {
                self.require_running()?;
                let step = self.step(step_id)?.clone();
                if tool != &step.tool || *index != step.index {
                    return Err(KernelError::StepEventMismatch { step_id: step.id.clone(), field: "block" });
                }
                if !matches!(step.status, StepStatus::Pending | StepStatus::Running) {
                    return Err(KernelError::StepNotPending { step_id: step.id.clone(), status: step.status });
                }
                if reason.trim().is_empty() {
                    return Err(KernelError::EmptyReason { field: "blocked_reason" });
                }
                let step = self.steps.get_mut(step_id).expect("step exists");
                step.status = StepStatus::Blocked;
                step.blocked_reason = Some(reason.clone());
            }
            KernelEvent::ApprovalPendingRequested {
                tool, index, request_id, expires_at_ms, action_fingerprint, critical_reason, ..
            } => {
                self.require_running()?;
                if self.pending_approval.is_some() {
                    return Err(KernelError::AlreadyTerminal { status: self.status });
                }
                if request_id.trim().is_empty() || tool.trim().is_empty() || critical_reason.trim().is_empty() {
                    return Err(KernelError::EmptyReason { field: "approval_pending" });
                }
                let matches_running = self.steps.values().any(|s| s.index == *index && s.tool == *tool && s.status == StepStatus::Running);
                if !matches_running {
                    return Err(KernelError::StepEventMismatch { step_id: format!("#{index}"), field: "approval_pending" });
                }
                self.pending_approval = Some(PendingApprovalState {
                    request_id: request_id.clone(),
                    tool: tool.clone(),
                    index: *index,
                    expires_at_ms: *expires_at_ms,
                    action_fingerprint: action_fingerprint.clone(),
                    critical_reason: critical_reason.clone(),
                });
                self.status = JobStatus::ApprovalPending;
            }
            KernelEvent::ApprovalResumed { request_id, tool, index, outcome, .. } => {
                self.require_running()?;
                if request_id.trim().is_empty() || tool.trim().is_empty() || outcome.trim().is_empty() {
                    return Err(KernelError::EmptyReason { field: "approval_resumed" });
                }
                if !self.steps.values().any(|s| s.index == *index && s.tool == *tool && s.status == StepStatus::Running) {
                    return Err(KernelError::StepEventMismatch { step_id: format!("#{index}"), field: "approval_resumed" });
                }
            }
            KernelEvent::LedgerRecorded { record, .. } => {
                self.require_running()?;
                let got = ledger_job_id(record);
                if got != self.job_id {
                    return Err(KernelError::LedgerJobMismatch { expected: self.job_id.clone(), got });
                }
                self.ledger.push(record.clone());
            }
            KernelEvent::ReplyRecorded { text, .. } => {
                self.require_running()?;
                if self.reply.is_some() {
                    return Err(KernelError::ReplyAlreadyRecorded);
                }
                if text.trim().is_empty() {
                    return Err(KernelError::EmptyReply);
                }
                self.reply = Some(text.clone());
            }
            KernelEvent::WakeupScheduled { wakeup_id, due_at, reason, .. } => {
                self.require_running()?;
                if self.wakeups.contains_key(wakeup_id) {
                    return Err(KernelError::WakeupAlreadyScheduled { wakeup_id: wakeup_id.clone() });
                }
                self.wakeups.insert(
                    wakeup_id.clone(),
                    Wakeup {
                        id: wakeup_id.clone(),
                        due_at: *due_at,
                        reason: reason.clone(),
                        status: WakeupStatus::Pending,
                        created_at: Some(at),
                        fired_at: None,
                    },
                );
            }
            KernelEvent::WakeupFired { wakeup_id, fired_at, .. } => {
                self.require_running()?;
                let wakeup =
                    self.wakeups.get(wakeup_id).cloned().ok_or_else(|| KernelError::UnknownWakeup { wakeup_id: wakeup_id.clone() })?;
                if wakeup.status != WakeupStatus::Pending {
                    return Err(KernelError::WakeupNotPending { wakeup_id: wakeup.id.clone(), status: wakeup.status });
                }
                if *fired_at < wakeup.due_at || at < wakeup.due_at {
                    return Err(KernelError::WakeupNotDue { wakeup_id: wakeup.id.clone(), due_at: wakeup.due_at, now: at });
                }
                let wakeup = self.wakeups.get_mut(wakeup_id).expect("wakeup exists");
                wakeup.status = WakeupStatus::Fired;
                wakeup.fired_at = Some(*fired_at);
            }
            KernelEvent::Checkpointed { label, state_sha256, .. } => {
                if !matches!(self.status, JobStatus::Running | JobStatus::ApprovalPending) {
                    self.require_running()?;
                }
                let actual = self.digest();
                if &actual != state_sha256 {
                    return Err(KernelError::CheckpointMismatch { label: label.clone(), expected: state_sha256.clone(), actual });
                }
                self.checkpoints.push(Checkpoint { label: label.clone(), at, state_sha256: state_sha256.clone() });
            }
            KernelEvent::JobCompleted { .. } => {
                self.require_running()?;
                if self.reply.is_none() {
                    return Err(KernelError::EmptyReply);
                }
                if self.steps.values().any(|s| s.status != StepStatus::Succeeded) {
                    return Err(KernelError::StepsNotComplete);
                }
                let has_met = self.ledger.iter().any(|r| {
                    matches!(
                        r,
                        LedgerRecord::Verdict { status: crate::ledger::VerdictStatus::Met, job_id, .. }
                            if job_id == &self.job_id
                    )
                });
                if !has_met {
                    return Err(KernelError::MissingMetVerdict);
                }
                self.status = JobStatus::Completed;
            }
            KernelEvent::JobFailed { reason, .. } => {
                self.require_running()?;
                if reason.trim().is_empty() {
                    return Err(KernelError::EmptyReason { field: "failure_reason" });
                }
                self.failure_reason = Some(reason.clone());
                self.status = JobStatus::Failed;
            }
        }
        self.last_at = Some(at);
        Ok(())
    }

    fn require_running(&self) -> Result<(), KernelError> {
        if self.status == JobStatus::Running {
            Ok(())
        } else if matches!(self.status, JobStatus::Completed | JobStatus::Failed) {
            Err(KernelError::AlreadyTerminal { status: self.status })
        } else {
            Err(KernelError::NotRunning { status: self.status })
        }
    }
}

fn ledger_job_id(record: &LedgerRecord) -> String {
    match record {
        LedgerRecord::Verdict { job_id, .. }
        | LedgerRecord::Blocked { job_id, .. }
        | LedgerRecord::ExecutionFailed { job_id, .. }
        | LedgerRecord::ApprovalPending { job_id, .. }
        | LedgerRecord::ApprovalResumed { job_id, .. } => job_id.clone(),
    }
}
