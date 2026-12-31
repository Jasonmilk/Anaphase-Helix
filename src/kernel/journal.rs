//! Journal adapter: the kernel's typed events live in the existing
//! `SessionEventStream` (`<period_id>.events.jsonl`). No second store is
//! created: the row keeps an existing `EventType` summary for current readers
//! and carries the versioned `data.kernel` payload for deterministic replay.

use super::state::{KernelError, KernelEvent, KERNEL_SCHEMA};
use crate::ledger::{unix_secs_to_rfc3339, LedgerRecord};
use crate::session_events::{read_period, EventType, SessionEventStream};
use crate::trace::{short_sha, Redaction};
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq)]
pub struct StoredKernelEvent {
    pub seq: u64,
    pub event: KernelEvent,
}

pub struct SessionJournal {
    dir: PathBuf,
    period_id: String,
    job_id: String,
    redact: Redaction,
    stream: Option<SessionEventStream>,
}

impl SessionJournal {
    /// Create a new journal for a newly allocated period id. An existing file
    /// is refused rather than appended to: one period id names one run.
    pub fn create(dir: PathBuf, period_id: &str, job_id: &str, redact: Redaction) -> Result<Self, KernelError> {
        let path = dir.join(format!("{period_id}.events.jsonl"));
        if path.exists() {
            return Err(KernelError::PeriodExists { period_id: period_id.to_string() });
        }
        let stream = SessionEventStream::open(dir.clone(), period_id, job_id, redact.clone())
            .map_err(|e| KernelError::JournalIo { message: e.to_string() })?;
        Ok(Self { dir, period_id: period_id.to_string(), job_id: job_id.to_string(), redact, stream: Some(stream) })
    }

    /// Resume appending to an existing period journal (never truncates; seq
    /// continues from the file's last seq via `open_append`).
    pub fn resume(dir: PathBuf, period_id: &str, job_id: &str, redact: Redaction) -> Result<Self, KernelError> {
        let path = dir.join(format!("{period_id}.events.jsonl"));
        if !path.exists() {
            return Err(KernelError::PeriodNotFound { period_id: period_id.to_string() });
        }
        let stream = SessionEventStream::open_append(dir.clone(), period_id, job_id, redact.clone())
            .map_err(|e| KernelError::JournalIo { message: e.to_string() })?;
        Ok(Self { dir, period_id: period_id.to_string(), job_id: job_id.to_string(), redact, stream: Some(stream) })
    }

    /// Open an existing journal read-only for replay. The job id is read from
    /// the first row so replay can verify identity against the file itself.
    pub fn open_replay(dir: PathBuf, period_id: &str) -> Result<Self, KernelError> {
        let rows = read_period(&dir, period_id).map_err(|e| KernelError::JournalIo { message: e.to_string() })?;
        let first = rows.first().ok_or(KernelError::EmptyLog)?;
        if first.job_id.trim().is_empty() {
            return Err(KernelError::RowIdentityMismatch {
                seq: first.seq,
                field: "job_id",
                expected: "<non-empty>".to_string(),
                got: first.job_id.clone(),
            });
        }
        Ok(Self { dir, period_id: period_id.to_string(), job_id: first.job_id.clone(), redact: Redaction::new(vec![]), stream: None })
    }

    pub fn period_id(&self) -> &str {
        &self.period_id
    }
    pub fn job_id(&self) -> &str {
        &self.job_id
    }
    pub fn dir(&self) -> &PathBuf {
        &self.dir
    }
    pub fn path(&self) -> PathBuf {
        self.dir.join(format!("{}.events.jsonl", self.period_id))
    }
    pub fn redact(&self) -> &Redaction {
        &self.redact
    }

    /// Canonicalize an event before it enters kernel state: apply the same
    /// recursive redaction the journal writer uses to disk, so live state,
    /// checkpoint digests, `TaskReport` and replay all see one representation.
    pub fn canonicalize_event(&self, event: &KernelEvent) -> Result<KernelEvent, KernelError> {
        let value = serde_json::to_value(event).map_err(|e| KernelError::CanonicalizationFailed { message: e.to_string() })?;
        let redacted = self.redact.apply_value(value);
        serde_json::from_value(redacted).map_err(|e| KernelError::CanonicalizationFailed { message: e.to_string() })
    }

    pub fn append(&mut self, event: &KernelEvent) -> Result<(), KernelError> {
        let stream = self.stream.as_mut().ok_or_else(|| KernelError::JournalIo { message: "journal opened read-only".to_string() })?;
        let time = unix_secs_to_rfc3339(event.at());
        let data = row_data(event);
        stream.emit(&time, event_type(event), data).map_err(|e| KernelError::JournalIo { message: e.to_string() })
    }

    pub fn read_events(&self) -> Result<Vec<StoredKernelEvent>, KernelError> {
        let rows = read_period(&self.dir, &self.period_id).map_err(|e| KernelError::JournalIo { message: e.to_string() })?;
        if rows.is_empty() {
            return Err(KernelError::EmptyLog);
        }
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            if row.period_id != self.period_id {
                return Err(KernelError::RowIdentityMismatch {
                    seq: row.seq,
                    field: "period_id",
                    expected: self.period_id.clone(),
                    got: row.period_id,
                });
            }
            if row.job_id != self.job_id {
                return Err(KernelError::RowIdentityMismatch {
                    seq: row.seq,
                    field: "job_id",
                    expected: self.job_id.clone(),
                    got: row.job_id,
                });
            }
            let event = decode_event(row.seq, &row.data)?;
            if row.event_type != event_type(&event).as_str() {
                return Err(KernelError::BadKernelPayload {
                    seq: row.seq,
                    message: format!("row type {} does not match kernel kind {}", row.event_type, event.kind()),
                });
            }
            if row.time != unix_secs_to_rfc3339(event.at()) {
                return Err(KernelError::RowTimeMismatch { seq: row.seq, row_time: row.time, event_at: event.at() });
            }
            out.push(StoredKernelEvent { seq: row.seq, event });
        }
        Ok(out)
    }
}

fn event_type(event: &KernelEvent) -> EventType {
    match event {
        KernelEvent::JobStarted { .. } => EventType::TurnStart,
        KernelEvent::InputRecorded { .. } => EventType::UserMessage,
        KernelEvent::ContinuationRecorded { .. } | KernelEvent::MemoryObserved { .. } => EventType::ContextInject,
        KernelEvent::IdentityAssembled { .. } => EventType::FrameworkNote,
        KernelEvent::PlanRecorded { .. } | KernelEvent::RoundPlanned { .. } => EventType::FrameworkNote,
        KernelEvent::ModelRouted { .. } => EventType::ModelRoute,
        KernelEvent::SafetyChecked { .. } | KernelEvent::SecurityGateChecked { .. } => EventType::Check,
        KernelEvent::StepStarted { .. } => EventType::ToolCall,
        KernelEvent::StepFinished { .. } | KernelEvent::StepBlocked { .. } => EventType::ToolResult,
        KernelEvent::ApprovalPendingRequested { .. } | KernelEvent::ApprovalResumed { .. } => EventType::FrameworkNote,
        KernelEvent::LedgerRecorded { .. } => EventType::Verdict,
        KernelEvent::ReplyRecorded { .. } => EventType::AssistantReply,
        KernelEvent::WakeupScheduled { .. } | KernelEvent::WakeupFired { .. } | KernelEvent::Checkpointed { .. } => {
            EventType::FrameworkNote
        }
        KernelEvent::JobCompleted { .. } | KernelEvent::JobFailed { .. } => EventType::TurnEnd,
    }
}

fn row_data(event: &KernelEvent) -> Value {
    let kernel = json!({ "schema": KERNEL_SCHEMA, "event": event });
    let mut data = match event {
        KernelEvent::JobStarted { job_id, .. } => json!({ "job_id": job_id }),
        KernelEvent::InputRecorded { text, .. } => json!({ "text": text }),
        KernelEvent::ContinuationRecorded { parent_period_id, .. } => json!({
            "kind": "kernel/continuation",
            "text": format!("continues {parent_period_id}"),
            "resume_from": parent_period_id,
        }),
        KernelEvent::IdentityAssembled { observation, .. } => json!({
            "kind": "kernel/identity",
            "text": format!("identity assembled degraded={} tools={}",
                observation.degraded.len(), observation.tool_count),
            "identity_chars": observation.identity_chars,
            "tool_count": observation.tool_count,
            "tools": observation.tools,
            "degraded": observation.degraded,
        }),
        KernelEvent::MemoryObserved { observation, .. } => json!({
            "nodes": observation.node_ids.len(),
            "node_ids": observation.node_ids,
            "trace_id": observation.trace_id,
            "degraded": observation.degraded,
        }),
        KernelEvent::PlanRecorded { calls, .. } => json!({
            "kind": "kernel/plan",
            "text": format!("planned {} step(s)", calls.len()),
            "tools": calls.iter().map(|c| c.tool.clone()).collect::<Vec<_>>(),
        }),
        KernelEvent::RoundPlanned { round, calls, .. } => json!({
            "kind": "kernel/round_plan",
            "text": format!("round {round} planned {} step(s)", calls.len()),
            "round": round,
            "tools": calls.iter().map(|c| c.tool.clone()).collect::<Vec<_>>(),
        }),
        KernelEvent::ModelRouted { observation, .. } => json!({
            "kind": "kernel/model_route",
            "text": format!("route {} {} ok={}", observation.mode, observation.policy, observation.ok),
            "observation": observation,
        }),
        KernelEvent::SafetyChecked { tool, index, high_risk, hitl_outcome, audit_outcome, cleared, reason, .. } => json!({
            "kind": "kernel/safety",
            "text": format!("safety {}#{} cleared={cleared}", tool, index),
            "tool": tool, "index": index, "high_risk": high_risk,
            "hitl_outcome": hitl_outcome, "audit_outcome": audit_outcome,
            "cleared": cleared, "reason": reason,
        }),
        KernelEvent::SecurityGateChecked { tool, index, presence, verdict, permits, reason, .. } => json!({
            "kind": "kernel/security_gate",
            "text": format!("gate {}#{} permits={permits}", tool, index),
            "tool": tool, "index": index, "presence": presence,
            "verdict": verdict, "permits": permits, "reason": reason,
        }),
        KernelEvent::StepStarted { tool, index, args, .. } => json!({
            "tool": tool, "index": index, "args": args,
        }),
        KernelEvent::StepFinished { evidence, .. } => {
            json!({
                "tool": evidence.tool,
                "index": evidence.call_index,
                "ok": evidence.ok,
                "outcome": evidence.data,
                "outcome_sha": short_sha(&evidence.data),
                "source": "foundation-runtime",
            })
        }
        KernelEvent::StepBlocked { tool, index, reason, .. } => json!({
            "tool": tool,
            "index": index,
            "ok": false,
            "outcome": reason,
            "outcome_sha": short_sha(reason),
            "source": "foundation-runtime-blocked",
        }),
        KernelEvent::ApprovalPendingRequested { tool, index, request_id, expires_at_ms, action_fingerprint, critical_reason, .. } => {
            json!({
                "kind": "kernel/approval_pending",
                "text": format!("approval pending for {tool}#{index} request_id={request_id}"),
                "tool": tool,
                "index": index,
                "request_id": request_id,
                "expires_at_ms": expires_at_ms,
                "action_fingerprint": action_fingerprint,
                "critical_reason": critical_reason,
            })
        }
        KernelEvent::ApprovalResumed { request_id, tool, index, outcome, .. } => json!({
            "kind": "kernel/approval_resumed",
            "text": format!("approval resumed for {tool}#{index} request_id={request_id} outcome={outcome}"),
            "request_id": request_id,
            "tool": tool,
            "index": index,
            "outcome": outcome,
        }),
        KernelEvent::LedgerRecorded { record, .. } => ledger_summary(record),
        KernelEvent::ReplyRecorded { text, .. } => json!({ "text": text }),
        KernelEvent::WakeupScheduled { wakeup_id, due_at, reason, .. } => json!({
            "kind": "kernel/wakeup",
            "text": format!("scheduled {wakeup_id} at {due_at}: {reason}"),
            "wakeup_id": wakeup_id, "due_at": due_at, "status": "scheduled",
        }),
        KernelEvent::WakeupFired { wakeup_id, fired_at, .. } => json!({
            "kind": "kernel/wakeup",
            "text": format!("fired {wakeup_id} at {fired_at}"),
            "wakeup_id": wakeup_id, "fired_at": fired_at, "status": "fired",
        }),
        KernelEvent::Checkpointed { label, state_sha256, .. } => json!({
            "kind": "kernel/checkpoint",
            "text": format!("checkpoint {label}"),
            "label": label,
            "state_sha256": state_sha256,
        }),
        KernelEvent::JobCompleted { .. } => json!({ "verdict": "Met" }),
        KernelEvent::JobFailed { reason, .. } => json!({ "verdict": "Unmet", "reason": reason }),
    };
    if let Some(obj) = data.as_object_mut() {
        obj.insert("kernel".to_string(), kernel);
    }
    data
}

fn ledger_summary(record: &LedgerRecord) -> Value {
    match record {
        LedgerRecord::Verdict { status, job_id, evidence_ids, check_reports, .. } => json!({
            "record_type": "verdict",
            "job_id": job_id,
            "status": format!("{status:?}"),
            "evidence_ids": evidence_ids,
            "checks": check_reports.len(),
        }),
        LedgerRecord::Blocked { job_id, tool, index, reason, .. } => json!({
            "record_type": "blocked",
            "job_id": job_id,
            "status": "Blocked",
            "tool": tool,
            "index": index,
            "reason": reason,
        }),
        LedgerRecord::ExecutionFailed { job_id, tool, index, class, detail, .. } => json!({
            "record_type": "execution_failed",
            "job_id": job_id,
            "status": "ExecutionFailed",
            "tool": tool,
            "index": index,
            "reason": format!("{class}: {detail}"),
        }),
        LedgerRecord::ApprovalPending { job_id, tool, index, request_id, expires_at_ms, action_fingerprint, critical_reason, .. } => {
            json!({
                "record_type": "approval_pending",
                "job_id": job_id,
                "status": "ApprovalPending",
                "tool": tool,
                "index": index,
                "request_id": request_id,
                "expires_at_ms": expires_at_ms,
                "action_fingerprint": action_fingerprint,
                "critical_reason": critical_reason,
            })
        }
        LedgerRecord::ApprovalResumed { job_id, tool, index, request_id, ok, outcome, detail, .. } => json!({
            "record_type": "approval_resumed",
            "job_id": job_id,
            "status": "ApprovalResumed",
            "tool": tool,
            "index": index,
            "request_id": request_id,
            "ok": ok,
            "outcome": outcome,
            "detail": detail,
        }),
    }
}

fn decode_event(seq: u64, data: &Value) -> Result<KernelEvent, KernelError> {
    let kernel = data.get("kernel").ok_or_else(|| KernelError::MissingKernelPayload { seq, event_type: "<missing>".to_string() })?;
    let schema = kernel
        .get("schema")
        .and_then(Value::as_u64)
        .ok_or_else(|| KernelError::BadKernelPayload { seq, message: "kernel payload has no numeric schema".to_string() })?;
    if schema != KERNEL_SCHEMA as u64 {
        return Err(KernelError::UnsupportedSchema { seq, schema });
    }
    let event_value = kernel
        .get("event")
        .cloned()
        .ok_or_else(|| KernelError::BadKernelPayload { seq, message: "kernel payload has no event".to_string() })?;
    serde_json::from_value(event_value).map_err(|e| KernelError::BadKernelPayload { seq, message: e.to_string() })
}

/// Helper for deterministic test/journal inspection without duplicating types.
pub fn event_kinds(events: &[StoredKernelEvent]) -> Vec<&'static str> {
    events.iter().map(|e| e.event.kind()).collect()
}
