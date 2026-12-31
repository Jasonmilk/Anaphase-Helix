//! Kernel commands: the only legal mutation path. Every command validates a
//! candidate state, appends the fact to the session journal, and only then
//! adopts the new state (the journal is the source of truth).

use super::journal::SessionJournal;
use super::state::{IdentityObservation, JobState, KernelError, KernelEvent, MemoryObservation, RouteObservation, WakeupStatus};
use crate::contract::Call;
use crate::evidence::EvidenceRecord;
use crate::ledger::{Clock, LedgerRecord};
use std::sync::Arc;

pub struct Kernel {
    period_id: String,
    job_id: String,
    clock: Arc<dyn Clock>,
    state: JobState,
}

impl Kernel {
    pub fn new(period_id: &str, job_id: &str, clock: Arc<dyn Clock>) -> Self {
        Self { period_id: period_id.to_string(), job_id: job_id.to_string(), clock, state: JobState::new(period_id, job_id) }
    }

    /// Fold an existing period journal and verify every checkpoint it carries.
    pub fn replay(journal: &SessionJournal, clock: Arc<dyn Clock>) -> Result<Self, KernelError> {
        let stored = journal.read_events()?;
        let mut kernel = Self::new(journal.period_id(), journal.job_id(), clock);
        for (i, row) in stored.iter().enumerate() {
            if row.seq != i as u64 {
                return Err(KernelError::SequenceGap { expected: i as u64, got: row.seq });
            }
            let mut next = kernel.state.clone();
            next.apply_event(&row.event)?;
            kernel.state = next;
        }
        Ok(kernel)
    }

    pub fn period_id(&self) -> &str {
        &self.period_id
    }
    pub fn job_id(&self) -> &str {
        &self.job_id
    }
    pub fn state(&self) -> &JobState {
        &self.state
    }
    pub fn clock_now(&self) -> u64 {
        self.clock.now()
    }

    fn commit(&mut self, journal: &mut SessionJournal, event: KernelEvent) -> Result<(), KernelError> {
        if journal.period_id() != self.period_id || journal.job_id() != self.job_id {
            return Err(KernelError::JournalMismatch {
                expected_period: self.period_id.clone(),
                got_period: format!("{}:{}", journal.period_id(), journal.job_id()),
            });
        }
        let event = journal.canonicalize_event(&event)?;
        let mut next = self.state.clone();
        next.apply_event(&event)?;
        journal.append(&event)?;
        self.state = next;
        Ok(())
    }

    pub fn start(&mut self, journal: &mut SessionJournal, input: &str) -> Result<(), KernelError> {
        if input.trim().is_empty() {
            return Err(KernelError::EmptyInput);
        }
        let at = self.clock.now();
        self.commit(journal, KernelEvent::JobStarted { job_id: self.job_id.clone(), at })?;
        self.commit(journal, KernelEvent::InputRecorded { text: input.to_string(), at: self.clock.now() })
    }

    /// Record explicit continuation lineage before the job_started checkpoint
    /// so a continuation period's digest covers its parent pointer.
    pub fn record_continuation(&mut self, journal: &mut SessionJournal, parent_period_id: &str) -> Result<(), KernelError> {
        let at = self.clock.now();
        self.commit(journal, KernelEvent::ContinuationRecorded { parent_period_id: parent_period_id.to_string(), at })
    }

    pub fn record_identity_assembled(&mut self, journal: &mut SessionJournal, observation: IdentityObservation) -> Result<(), KernelError> {
        let at = self.clock.now();
        self.commit(journal, KernelEvent::IdentityAssembled { observation, at })
    }

    pub fn record_memory(&mut self, journal: &mut SessionJournal, observation: MemoryObservation) -> Result<(), KernelError> {
        let at = self.clock.now();
        self.commit(journal, KernelEvent::MemoryObserved { observation, at })
    }

    pub fn record_plan(&mut self, journal: &mut SessionJournal, calls: Vec<Call>) -> Result<(), KernelError> {
        let at = self.clock.now();
        self.commit(journal, KernelEvent::PlanRecorded { calls, at })
    }

    pub fn record_round_plan(&mut self, journal: &mut SessionJournal, round: u32, calls: Vec<Call>) -> Result<(), KernelError> {
        let at = self.clock.now();
        self.commit(journal, KernelEvent::RoundPlanned { round, calls, at })
    }

    pub fn record_route_observation(&mut self, journal: &mut SessionJournal, observation: RouteObservation) -> Result<(), KernelError> {
        let at = self.clock.now();
        self.commit(journal, KernelEvent::ModelRouted { observation, at })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_safety_checked(
        &mut self,
        journal: &mut SessionJournal,
        tool: &str,
        index: u32,
        high_risk: bool,
        hitl_outcome: &str,
        audit_outcome: Option<String>,
        cleared: bool,
        reason: Option<String>,
    ) -> Result<(), KernelError> {
        let at = self.clock.now();
        self.commit(
            journal,
            KernelEvent::SafetyChecked {
                tool: tool.to_string(),
                index,
                high_risk,
                hitl_outcome: hitl_outcome.to_string(),
                audit_outcome,
                cleared,
                reason,
                at,
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_security_gate_checked(
        &mut self,
        journal: &mut SessionJournal,
        tool: &str,
        index: u32,
        presence: &str,
        verdict: &str,
        permits: bool,
        reason: Option<String>,
    ) -> Result<(), KernelError> {
        let at = self.clock.now();
        self.commit(
            journal,
            KernelEvent::SecurityGateChecked {
                tool: tool.to_string(),
                index,
                presence: presence.to_string(),
                verdict: verdict.to_string(),
                permits,
                reason,
                at,
            },
        )
    }

    pub fn start_step(&mut self, journal: &mut SessionJournal, step_id: &str) -> Result<(), KernelError> {
        let step = self.state.step(step_id)?.clone();
        let at = self.clock.now();
        self.commit(journal, KernelEvent::StepStarted { step_id: step.id, tool: step.tool, index: step.index, args: step.args, at })
    }

    pub fn finish_step(&mut self, journal: &mut SessionJournal, step_id: &str, evidence: EvidenceRecord) -> Result<(), KernelError> {
        let at = self.clock.now();
        self.commit(journal, KernelEvent::StepFinished { step_id: step_id.to_string(), evidence, at })
    }

    pub fn block_step(&mut self, journal: &mut SessionJournal, step_id: &str, reason: &str) -> Result<(), KernelError> {
        let step = self.state.step(step_id)?.clone();
        let at = self.clock.now();
        self.commit(
            journal,
            KernelEvent::StepBlocked { step_id: step.id, tool: step.tool, index: step.index, reason: reason.to_string(), at },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_approval_pending_requested(
        &mut self,
        journal: &mut SessionJournal,
        tool: &str,
        index: u32,
        request_id: &str,
        expires_at_ms: u64,
        action_fingerprint: &str,
        critical_reason: &str,
    ) -> Result<(), KernelError> {
        let at = self.clock.now();
        self.commit(
            journal,
            KernelEvent::ApprovalPendingRequested {
                tool: tool.to_string(),
                index,
                request_id: request_id.to_string(),
                expires_at_ms,
                action_fingerprint: action_fingerprint.to_string(),
                critical_reason: critical_reason.to_string(),
                at,
            },
        )
    }

    pub fn record_approval_resumed(
        &mut self,
        journal: &mut SessionJournal,
        request_id: &str,
        tool: &str,
        index: u32,
        outcome: &str,
    ) -> Result<(), KernelError> {
        let at = self.clock.now();
        self.commit(
            journal,
            KernelEvent::ApprovalResumed {
                request_id: request_id.to_string(),
                tool: tool.to_string(),
                index,
                outcome: outcome.to_string(),
                at,
            },
        )
    }

    pub fn record_ledger(&mut self, journal: &mut SessionJournal, record: LedgerRecord) -> Result<(), KernelError> {
        let at = self.clock.now();
        self.commit(journal, KernelEvent::LedgerRecorded { record, at })
    }

    pub fn record_reply(&mut self, journal: &mut SessionJournal, text: &str) -> Result<(), KernelError> {
        let at = self.clock.now();
        self.commit(journal, KernelEvent::ReplyRecorded { text: text.to_string(), at })
    }

    pub fn schedule_wakeup(&mut self, journal: &mut SessionJournal, wakeup_id: &str, due_at: u64, reason: &str) -> Result<(), KernelError> {
        let at = self.clock.now();
        self.commit(journal, KernelEvent::WakeupScheduled { wakeup_id: wakeup_id.to_string(), due_at, reason: reason.to_string(), at })
    }

    /// Fire every pending wakeup whose `due_at <= now`, in sorted id order.
    /// Nothing sleeps here; the runtime supplies the tick via the clock.
    pub fn fire_due_wakeups(&mut self, journal: &mut SessionJournal) -> Result<Vec<String>, KernelError> {
        let now = self.clock.now();
        let due: Vec<String> =
            self.state.wakeups.values().filter(|w| w.status == WakeupStatus::Pending && w.due_at <= now).map(|w| w.id.clone()).collect();
        for wakeup_id in &due {
            self.commit(journal, KernelEvent::WakeupFired { wakeup_id: wakeup_id.clone(), fired_at: now, at: now })?;
        }
        Ok(due)
    }

    pub fn checkpoint(&mut self, journal: &mut SessionJournal, label: &str) -> Result<(), KernelError> {
        if label.trim().is_empty() {
            return Err(KernelError::EmptyReason { field: "checkpoint_label" });
        }
        let state_sha256 = self.state.digest();
        let at = self.clock.now();
        self.commit(journal, KernelEvent::Checkpointed { label: label.to_string(), state_sha256, at })
    }

    pub fn complete(&mut self, journal: &mut SessionJournal) -> Result<(), KernelError> {
        let at = self.clock.now();
        self.commit(journal, KernelEvent::JobCompleted { at })
    }

    pub fn fail(&mut self, journal: &mut SessionJournal, reason: &str) -> Result<(), KernelError> {
        let at = self.clock.now();
        self.commit(journal, KernelEvent::JobFailed { reason: reason.to_string(), at })
    }
}
