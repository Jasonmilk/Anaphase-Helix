//! In-memory Tentacle Critical approval continuations.
//!
//! A challenge handle is a one-time capability returned to the original
//! caller. It lives only inside this process's `ApprovalRegistry`; it is never
//! serialized into journals, ledgers, session events, HTTP responses or logs.
//! An explicit resume reuses the original tool, normalized params, caller
//! credential and handle for exactly one tool call (no LLM / replanning).

use crate::adapters::tentacle::{ApprovalHandle, TentacleExecutionError};
use crate::contract::{derive_job_id, Call, Expect};
use crate::evidence::EvidenceRecord;
use crate::kernel::{Kernel, PendingApprovalState, SessionJournal};
use crate::ledger::{Clock, LedgerRecord};
use crate::runtime::action::{ActionPort, ActionResponse};
use crate::session_events::try_allocate_period_id;
use crate::trace::Redaction;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Complete, copyable operator command displayed to the human operator.
pub const OPERATOR_COMMAND_ENV: &str = "ANAPHASE_TENTACLE_OPERATOR_COMMAND";
/// Same security state directory passed to Tentacle, when only the directory
/// is known. `OPERATOR_COMMAND_ENV` takes precedence when both are present.
pub const SECURITY_STATE_DIR_ENV: &str = "ANAPHASE_TENTACLE_SECURITY_STATE_DIR";

fn shell_quote_display(value: &str) -> String {
    let safe = !value.is_empty()
        && value.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ':' | '@' | '+' | '=')
        });
    if safe {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// Build the operator hint command from a shared helper so `up` output and
/// `/v1/chat` pending payloads cannot drift. Both the executable and the
/// security-state directory are shell-quoted; callers pass a resolved
/// absolute executable path wherever one is available.
pub fn operator_command(executable: &str, dir: Option<&str>) -> String {
    let executable = executable.trim();
    let executable = if executable.is_empty() {
        "tentacle-operator"
    } else {
        executable
    };
    let command = shell_quote_display(executable);
    match dir.map(str::trim).filter(|s| !s.is_empty()) {
        Some(dir) => format!(
            "{command} --security-state-dir {}",
            shell_quote_display(dir)
        ),
        None => format!("{command} --security-state-dir <security-state-dir>"),
    }
}

pub fn operator_command_from_env() -> String {
    if let Ok(cmd) = std::env::var(OPERATOR_COMMAND_ENV) {
        let trimmed = cmd.trim();
        if !trimmed.is_empty() && !trimmed.chars().any(|c| c.is_control()) {
            return trimmed.to_string();
        }
    }
    if let Ok(dir) = std::env::var(SECURITY_STATE_DIR_ENV) {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return operator_command("tentacle-operator", Some(trimmed));
        }
    }
    operator_command("tentacle-operator", None)
}

/// Public pending-approval presentation. Never contains the handle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalPresentation {
    pub request_id: String,
    pub tool: String,
    pub expires_at_ms: u64,
    pub action_fingerprint: String,
    pub critical_reason: String,
    pub operator_hint: String,
}

impl ApprovalPresentation {
    pub fn from_state(state: &PendingApprovalState) -> Self {
        Self {
            request_id: state.request_id.clone(),
            tool: state.tool.clone(),
            expires_at_ms: state.expires_at_ms,
            action_fingerprint: state.action_fingerprint.clone(),
            critical_reason: state.critical_reason.clone(),
            operator_hint: operator_command_from_env(),
        }
    }

    pub fn from_pending(pending: &crate::adapters::tentacle::ApprovalPending) -> Self {
        Self {
            request_id: pending.request_id.clone(),
            tool: pending.tool.clone(),
            expires_at_ms: pending.expires_at_ms,
            action_fingerprint: pending.action_fingerprint.clone(),
            critical_reason: pending.critical_reason.clone(),
            operator_hint: operator_command_from_env(),
        }
    }
}

/// Everything needed to replay one pending call. The handle is kept only in
/// this structure in process memory; no serialization is derived.
pub struct PendingInvocation {
    pub request_id: String,
    pub expires_at_ms: u64,
    pub action_fingerprint: String,
    pub critical_reason: String,
    pub handle: ApprovalHandle,
    pub tool: String,
    pub params: String,
    pub args: BTreeMap<String, serde_json::Value>,
    pub expect: Expect,
    pub trace_id: String,
    pub identity_labels: BTreeMap<String, String>,
    pub bloom: String,
    pub step_index: u32,
    pub original_period_id: String,
    pub original_job_id: String,
    pub identity_label: Option<String>,
    pub action: Arc<dyn ActionPort>,
    pub events_dir: PathBuf,
    pub redact: Redaction,
    pub clock: Arc<dyn Clock>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeClaimError {
    Unknown,
    Consumed,
    InFlight,
}

impl ResumeClaimError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unknown => "approval_continuation_unknown",
            Self::Consumed => "approval_continuation_consumed",
            Self::InFlight => "approval_resume_in_progress",
        }
    }

    pub fn detail(&self) -> &'static str {
        match self {
            Self::Unknown => "no pending approval continuation exists in this process (expired, never issued, or Anaphase restarted)",
            Self::Consumed => "approval continuation was already consumed or terminated; start a new request",
            Self::InFlight => "approval continuation is already being resumed",
        }
    }
}

/// Retained tombstones for terminal resumes. After this TTL a duplicate
/// request degrades from 409 consumed to 404 unknown (bounded memory).
pub const APPROVAL_CONSUMED_TTL_MS: u64 = 10 * 60 * 1000;
/// Hard caps so a long-lived process cannot grow the registry without bound.
pub const APPROVAL_PENDING_CAPACITY: usize = 1024;
pub const APPROVAL_CONSUMED_CAPACITY: usize = 4096;

#[derive(Debug, Clone, Copy)]
struct RegistryLimits {
    consumed_ttl_ms: u64,
    pending_capacity: usize,
    consumed_capacity: usize,
}

impl Default for RegistryLimits {
    fn default() -> Self {
        Self {
            consumed_ttl_ms: APPROVAL_CONSUMED_TTL_MS,
            pending_capacity: APPROVAL_PENDING_CAPACITY,
            consumed_capacity: APPROVAL_CONSUMED_CAPACITY,
        }
    }
}

#[derive(Default)]
struct RegistryInner {
    pending: HashMap<String, Arc<PendingInvocation>>,
    in_flight: HashSet<String>,
    /// request_id -> consumed_at_ms (bounded tombstone set).
    consumed: HashMap<String, u64>,
}

/// Process-memory registry of pending approval calls. Restarting Anaphase
/// loses all entries (fail-closed), matching Tentacle's restart invalidation.
pub struct ApprovalRegistry {
    inner: Mutex<RegistryInner>,
    limits: RegistryLimits,
}

impl Default for ApprovalRegistry {
    fn default() -> Self {
        Self {
            inner: Mutex::new(RegistryInner::default()),
            limits: RegistryLimits::default(),
        }
    }
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl ApprovalRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    fn with_limits(pending_capacity: usize, consumed_capacity: usize, consumed_ttl_ms: u64) -> Self {
        Self {
            inner: Mutex::new(RegistryInner::default()),
            limits: RegistryLimits {
                consumed_ttl_ms,
                pending_capacity,
                consumed_capacity,
            },
        }
    }

    /// Pure time-based pruning: drop expired pending entries (except any
    /// in-flight resume, which must be allowed to finish) and consumed
    /// tombstones past TTL, then trim consumed tombstones to the hard cap.
    /// Returns `(removed_pending, removed_consumed)`.
    pub fn prune(&self, now_ms: u64) -> (usize, usize) {
        let Ok(mut inner) = self.inner.lock() else {
            return (0, 0);
        };
        prune_locked(&mut inner, now_ms, &self.limits)
    }

    pub fn remember(&self, invocation: PendingInvocation) -> Result<(), String> {
        let request_id = invocation.request_id.clone();
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "approval_registry_lock_poisoned".to_string())?;
        prune_locked(&mut inner, unix_now_ms(), &self.limits);
        if inner.pending.contains_key(&request_id)
            || inner.consumed.contains_key(&request_id)
            || inner.in_flight.contains(&request_id)
        {
            return Err("approval_request_id_already_registered".to_string());
        }
        if inner.pending.len() >= self.limits.pending_capacity {
            return Err("approval_registry_pending_capacity_exceeded".to_string());
        }
        inner.pending.insert(request_id, Arc::new(invocation));
        Ok(())
    }

    pub fn pending_count(&self) -> usize {
        self.inner
            .lock()
            .map(|inner| inner.pending.len())
            .unwrap_or(0)
    }

    #[cfg(test)]
    fn consumed_count(&self) -> usize {
        self.inner
            .lock()
            .map(|inner| inner.consumed.len())
            .unwrap_or(0)
    }

    /// Remove an entry that could not be recorded into the journal (no
    /// resume capability may survive a failed pending transition).
    pub fn discard(&self, request_id: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.pending.remove(request_id);
            inner.in_flight.remove(request_id);
        }
    }

    pub fn begin_resume(
        self: &Arc<Self>,
        request_id: &str,
    ) -> Result<ResumeLease, ResumeClaimError> {
        self.begin_resume_at(request_id, unix_now_ms())
    }

    fn begin_resume_at(
        self: &Arc<Self>,
        request_id: &str,
        now_ms: u64,
    ) -> Result<ResumeLease, ResumeClaimError> {
        let mut inner = self.inner.lock().map_err(|_| ResumeClaimError::InFlight)?;
        prune_locked(&mut inner, now_ms, &self.limits);
        if inner.in_flight.contains(request_id) {
            return Err(ResumeClaimError::InFlight);
        }
        let Some(invocation) = inner.pending.get(request_id).cloned() else {
            return Err(if inner.consumed.contains_key(request_id) {
                ResumeClaimError::Consumed
            } else {
                ResumeClaimError::Unknown
            });
        };
        if invocation.expires_at_ms <= now_ms {
            // prune_locked already removes non-in-flight expired pending; this
            // is a defensive fail-closed guard against clock skew.
            inner.pending.remove(request_id);
            return Err(ResumeClaimError::Unknown);
        }
        inner.in_flight.insert(request_id.to_string());
        Ok(ResumeLease {
            registry: Arc::clone(self),
            request_id: request_id.to_string(),
            invocation,
            finished: false,
        })
    }
}

fn prune_locked(inner: &mut RegistryInner, now_ms: u64, limits: &RegistryLimits) -> (usize, usize) {
    let before_pending = inner.pending.len();
    let expired_pending: Vec<String> = inner
        .pending
        .iter()
        .filter(|(id, inv)| !inner.in_flight.contains(*id) && inv.expires_at_ms <= now_ms)
        .map(|(id, _)| id.clone())
        .collect();
    for id in expired_pending {
        inner.pending.remove(&id);
    }
    let removed_pending = before_pending.saturating_sub(inner.pending.len());

    let before_consumed = inner.consumed.len();
    inner.consumed.retain(|_, at| now_ms.saturating_sub(*at) < limits.consumed_ttl_ms);
    if inner.consumed.len() > limits.consumed_capacity {
        let mut oldest: Vec<(String, u64)> = inner
            .consumed
            .iter()
            .map(|(id, at)| (id.clone(), *at))
            .collect();
        oldest.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        let excess = inner.consumed.len() - limits.consumed_capacity;
        for (id, _) in oldest.into_iter().take(excess) {
            inner.consumed.remove(&id);
        }
    }
    (removed_pending, before_consumed.saturating_sub(inner.consumed.len()))
}

/// Single-flight lease for one resume attempt. Dropping without an explicit
/// finish releases the in-flight marker; the pending entry stays resumable.
pub struct ResumeLease {
    registry: Arc<ApprovalRegistry>,
    request_id: String,
    invocation: Arc<PendingInvocation>,
    finished: bool,
}

impl ResumeLease {
    pub fn invocation(&self) -> &Arc<PendingInvocation> {
        &self.invocation
    }

    fn release_in_flight(&self) {
        if let Ok(mut inner) = self.registry.inner.lock() {
            inner.in_flight.remove(&self.request_id);
        }
    }

    /// Tentacle still reports the same pending challenge: keep the capability
    /// available for a later explicit resume (no execution occurred). If the
    /// challenge expired meanwhile, drop it immediately instead of keeping a
    /// dead capability until the next prune.
    pub fn keep_pending(mut self) {
        if let Ok(mut inner) = self.registry.inner.lock() {
            inner.in_flight.remove(&self.request_id);
            prune_locked(&mut inner, unix_now_ms(), &self.registry.limits);
        }
        self.finished = true;
    }

    /// Terminal outcome (executed, refused, unavailable, protocol error):
    /// consume the entry so a second resume never reaches Tentacle. Release
    /// in-flight and record the tombstone atomically under one lock.
    pub fn consume_terminal(mut self) {
        if let Ok(mut inner) = self.registry.inner.lock() {
            inner.in_flight.remove(&self.request_id);
            inner.pending.remove(&self.request_id);
            let now = unix_now_ms();
            prune_locked(&mut inner, now, &self.registry.limits);
            inner.consumed.insert(self.request_id.clone(), now);
            prune_locked(&mut inner, now, &self.registry.limits);
        }
        self.finished = true;
    }
}

impl Drop for ResumeLease {
    fn drop(&mut self) {
        if !self.finished {
            self.release_in_flight();
        }
    }
}

/// Public outcome of an explicit resume call.
#[derive(Debug)]
pub enum ResumeOutcome {
    Pending {
        presentation: ApprovalPresentation,
    },
    Executed {
        tool: String,
        request_id: String,
        response: ActionResponse,
        period_id: String,
        journal_path: String,
        journal_error: Option<String>,
    },
    Failed {
        error_code: String,
        detail: String,
        tool: Option<String>,
        request_id: String,
        executed: bool,
    },
    NotResumable {
        error_code: String,
        detail: String,
        request_id: String,
    },
}

fn redact_approval_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(idx) = rest.find("apv_") {
        out.push_str(&rest[..idx]);
        let tail = &rest[idx..];
        let end = tail
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, '"' | '\'' | ',' | ';' | ')' | ']' | '}' | '<' | '>')
            })
            .unwrap_or(tail.len());
        out.push_str("<redacted>");
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn truncate_detail(raw: &str) -> String {
    let redacted = redact_approval_like(raw.trim());
    if redacted.chars().count() <= 512 {
        redacted
    } else {
        let mut out: String = redacted.chars().take(512).collect();
        out.push('…');
        out
    }
}

struct ResumeJournal {
    period_id: String,
    job_id: String,
    journal: SessionJournal,
    kernel: Kernel,
    journal_path: String,
}

fn begin_resume_journal(inv: &PendingInvocation) -> Result<ResumeJournal, String> {
    let job_id = derive_job_id(&format!(
        "approval-resume:{}:{}",
        inv.request_id, inv.original_period_id
    ));
    let period_id = try_allocate_period_id(&job_id, inv.clock.now())?;
    let mut journal = SessionJournal::create(
        inv.events_dir.clone(),
        &period_id,
        &job_id,
        inv.redact.clone(),
    )
    .map_err(|e| format!("resume_journal_create_failed: {e}"))?;
    let journal_path = journal.path().display().to_string();
    let mut kernel = Kernel::new(&period_id, &job_id, inv.clock.clone());
    kernel
        .start(&mut journal, &format!("approval-resume:{}", inv.request_id))
        .map_err(|e| format!("resume_journal_start_failed: {e}"))?;
    kernel
        .record_continuation(&mut journal, &inv.original_period_id)
        .map_err(|e| format!("resume_journal_continuation_failed: {e}"))?;
    let call = Call {
        tool: inv.tool.clone(),
        args: inv.args.clone(),
        expect: Some(inv.expect.clone()),
    };
    kernel
        .record_plan(&mut journal, vec![call])
        .map_err(|e| format!("resume_journal_plan_failed: {e}"))?;
    kernel
        .checkpoint(&mut journal, "approval_resume_plan")
        .map_err(|e| format!("resume_journal_plan_checkpoint_failed: {e}"))?;
    kernel
        .start_step(&mut journal, "s0")
        .map_err(|e| format!("resume_journal_start_step_failed: {e}"))?;
    Ok(ResumeJournal {
        period_id,
        job_id,
        journal,
        kernel,
        journal_path,
    })
}

/// Explicitly resume one pending call from the registry. Callers can only
/// supply `request_id`; tool, params, identity and handle come from memory.
pub async fn resume_pending(registry: &Arc<ApprovalRegistry>, request_id: &str) -> ResumeOutcome {
    let lease = match registry.begin_resume(request_id) {
        Ok(lease) => lease,
        Err(err) => {
            return ResumeOutcome::NotResumable {
                error_code: err.code().to_string(),
                detail: err.detail().to_string(),
                request_id: request_id.to_string(),
            };
        }
    };
    let inv = Arc::clone(lease.invocation());
    let mut resume_journal = match begin_resume_journal(&inv) {
        Ok(journal) => journal,
        Err(detail) => {
            lease.consume_terminal();
            return ResumeOutcome::Failed {
                error_code: "approval_resume_journal_failed".to_string(),
                detail: truncate_detail(&detail),
                tool: Some(inv.tool.clone()),
                request_id: inv.request_id.clone(),
                executed: false,
            };
        }
    };

    let result = inv
        .action
        .execute_with_approval(
            &inv.tool,
            &inv.params,
            &inv.trace_id,
            inv.identity_labels.clone(),
            inv.bloom.clone(),
            &inv.handle,
        )
        .await;

    match result {
        Ok(resp) => {
            let body = if resp.ok {
                resp.data.clone()
            } else {
                resp.error.clone()
            };
            let outcome = if resp.ok {
                "tool_executed"
            } else {
                "tool_failed"
            };
            let journal_error =
                finalize_resume_success(&mut resume_journal, &inv, &resp, &body, outcome);
            lease.consume_terminal();
            ResumeOutcome::Executed {
                tool: inv.tool.clone(),
                request_id: inv.request_id.clone(),
                response: resp,
                period_id: resume_journal.period_id.clone(),
                journal_path: resume_journal.journal_path.clone(),
                journal_error,
            }
        }
        Err(TentacleExecutionError::ApprovalPending(ref pending)) => {
            if pending.request_id != inv.request_id || pending.tool != inv.tool {
                let detail = "approval_pending_challenge_binding_mismatch".to_string();
                let _ = record_resume_failure(
                    &mut resume_journal,
                    &inv,
                    "tentacle_approval_protocol_error",
                    &detail,
                );
                lease.consume_terminal();
                return ResumeOutcome::Failed {
                    error_code: "tentacle_approval_protocol_error".to_string(),
                    detail: detail.to_string(),
                    tool: Some(inv.tool.clone()),
                    request_id: inv.request_id.clone(),
                    executed: false,
                };
            }
            lease.keep_pending();
            ResumeOutcome::Pending {
                presentation: ApprovalPresentation::from_pending(pending),
            }
        }
        Err(err) => {
            let code = err.code().to_string();
            let detail = truncate_detail(&err.detail_named());
            let _ = record_resume_failure(&mut resume_journal, &inv, &code, &detail);
            lease.consume_terminal();
            ResumeOutcome::Failed {
                error_code: code,
                detail,
                tool: Some(inv.tool.clone()),
                request_id: inv.request_id.clone(),
                executed: false,
            }
        }
    }
}

fn finalize_resume_success(
    resume: &mut ResumeJournal,
    inv: &PendingInvocation,
    resp: &ActionResponse,
    body: &str,
    outcome: &str,
) -> Option<String> {
    let mut errors: Vec<String> = Vec::new();
    if let Err(e) = resume.kernel.record_approval_resumed(
        &mut resume.journal,
        &inv.request_id,
        &inv.tool,
        0,
        outcome,
    ) {
        errors.push(format!("approval_resumed_event: {e}"));
    }
    let evidence = EvidenceRecord::new(
        &resume.job_id,
        0,
        &inv.tool,
        inv.expect.clone(),
        resp.ok,
        &truncate_detail(body),
        resp.duration_ms,
    );
    if let Err(e) = resume
        .kernel
        .finish_step(&mut resume.journal, "s0", evidence)
    {
        errors.push(format!("step_finished: {e}"));
    }
    let record = LedgerRecord::approval_resumed(
        &resume.job_id,
        &inv.tool,
        inv.step_index,
        &inv.request_id,
        resp.ok,
        outcome,
        &truncate_detail(body),
        inv.identity_label.as_deref(),
    );
    if let Err(e) = resume.kernel.record_ledger(&mut resume.journal, record) {
        errors.push(format!("ledger_record: {e}"));
    }
    if let Err(e) = resume
        .kernel
        .checkpoint(&mut resume.journal, "approval_resumed")
    {
        errors.push(format!("checkpoint: {e}"));
    }
    if !resp.ok {
        if let Err(e) = resume
            .kernel
            .fail(&mut resume.journal, "approval_resume_tool_failed")
        {
            errors.push(format!("job_fail: {e}"));
        }
    }
    if errors.is_empty() {
        None
    } else {
        Some(truncate_detail(&errors.join("; ")))
    }
}

fn record_resume_failure(
    resume: &mut ResumeJournal,
    inv: &PendingInvocation,
    code: &str,
    detail: &str,
) -> Result<(), String> {
    let reason = format!("{code}: {}", truncate_detail(detail));
    resume
        .kernel
        .record_approval_resumed(&mut resume.journal, &inv.request_id, &inv.tool, 0, code)
        .map_err(|e| format!("approval_resumed_event: {e}"))?;
    resume
        .kernel
        .block_step(&mut resume.journal, "s0", &reason)
        .map_err(|e| format!("step_blocked: {e}"))?;
    let record = LedgerRecord::approval_resumed(
        &resume.job_id,
        &inv.tool,
        inv.step_index,
        &inv.request_id,
        false,
        code,
        &truncate_detail(detail),
        inv.identity_label.as_deref(),
    );
    resume
        .kernel
        .record_ledger(&mut resume.journal, record)
        .map_err(|e| format!("ledger_record: {e}"))?;
    resume
        .kernel
        .checkpoint(&mut resume.journal, "approval_resume_blocked")
        .map_err(|e| format!("checkpoint: {e}"))?;
    resume
        .kernel
        .fail(&mut resume.journal, &reason)
        .map_err(|e| format!("job_fail: {e}"))?;
    Ok(())
}

#[cfg(test)]
#[path = "approval_tests.rs"]
mod approval_tests;
