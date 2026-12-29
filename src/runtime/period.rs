//! Read-only period inspection. Legacy periods (rows without `data.kernel`)
//! are reported as `legacy_read_only` with the exact `MissingKernelPayload`
//! reason; their files are never rewritten or deleted.

use crate::kernel::{JobStatus, Kernel, KernelError, SessionJournal};
use crate::ledger::Clock;
use crate::session_events::read_period;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

/// Bounds for the deterministic history block read from the journal chain.
/// The newest 8 turns are included, each side capped at 800 characters.
pub const MAX_HISTORY_TURNS: usize = 8;
pub const HISTORY_TURN_CHARS: usize = 800;
const MAX_HISTORY_VISITS: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeriodInspection {
    pub period_id: String,
    /// `"kernel"` or `"legacy_read_only"`.
    pub status: String,
    #[serde(default)]
    pub job_status: Option<JobStatus>,
    #[serde(default)]
    pub input: Option<String>,
    #[serde(default)]
    pub reply: Option<String>,
    #[serde(default)]
    pub failure_reason: Option<String>,
    /// Continuation parent period id read from the replayed kernel state.
    #[serde(default)]
    pub parent_period_id: Option<String>,
    /// Present for legacy periods: `legacy_read_only: MissingKernelPayload at ...`.
    #[serde(default)]
    pub reason: Option<String>,
    pub rows: usize,
    pub journal_path: String,
}

struct ReplayClock;
impl Clock for ReplayClock {
    fn now(&self) -> u64 { 0 }
}

pub fn inspect_period(dir: &Path, period_id: &str) -> Result<PeriodInspection, KernelError> {
    let rows = read_period(dir, period_id)
        .map_err(|e| KernelError::JournalIo { message: e.to_string() })?;
    let journal_path = dir.join(format!("{period_id}.events.jsonl")).display().to_string();
    let journal = SessionJournal::open_replay(dir.to_path_buf(), period_id)?;
    match Kernel::replay(&journal, Arc::new(ReplayClock)) {
        Ok(kernel) => {
            let state = kernel.state();
            Ok(PeriodInspection {
                period_id: period_id.to_string(),
                status: "kernel".to_string(),
                job_status: Some(state.status),
                input: state.input.clone(),
                reply: state.reply.clone(),
                failure_reason: state.failure_reason.clone(),
                parent_period_id: state.parent_period_id.clone(),
                reason: None,
                rows: rows.len(),
                journal_path,
            })
        }
        Err(KernelError::MissingKernelPayload { seq, event_type }) => Ok(PeriodInspection {
            period_id: period_id.to_string(),
            status: "legacy_read_only".to_string(),
            job_status: None,
            input: None,
            reply: None,
            failure_reason: None,
            parent_period_id: None,
            reason: Some(format!("legacy_read_only: MissingKernelPayload at seq {seq} ({event_type})")),
            rows: rows.len(),
            journal_path,
        }),
        Err(e) => Err(e),
    }
}

fn clip_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Deterministically rebuild the previous conversation from the existing
/// kernel journal lineage (no second store, no in-memory-only history).
/// Walks `parent_period_id` backwards up to `MAX_HISTORY_TURNS`, then emits
/// oldest-first. Any unreadable or non-kernel ancestor is an error so the
/// caller can fail closed as `parent_unreadable` before side effects.
pub fn conversation_history(dir: &Path, leaf_period_id: &str) -> Result<String, KernelError> {
    let mut turns: Vec<(String, String)> = Vec::new();
    let mut cursor = Some(leaf_period_id.to_string());
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut visits = 0usize;
    while let Some(period_id) = cursor {
        if visits >= MAX_HISTORY_VISITS {
            break;
        }
        visits += 1;
        if !seen.insert(period_id.clone()) {
            return Err(KernelError::InvalidContinuation { parent_period_id: period_id });
        }
        let info = inspect_period(dir, &period_id)?;
        if info.status != "kernel" {
            return Err(KernelError::InvalidContinuation { parent_period_id: period_id });
        }
        let input = info.input.unwrap_or_default();
        let reply = info.reply.unwrap_or_else(|| {
            info.failure_reason
                .as_deref()
                .map(|r| format!("(previous turn failed: {r})"))
                .unwrap_or_default()
        });
        if !input.trim().is_empty() || !reply.trim().is_empty() {
            turns.push((input, reply));
            if turns.len() >= MAX_HISTORY_TURNS {
                break;
            }
        }
        cursor = info.parent_period_id;
    }
    if turns.is_empty() {
        return Ok(String::new());
    }
    turns.reverse();
    let mut out = String::from("[previous conversation — from session event journal, oldest first]");
    for (input, reply) in turns {
        let input = input.trim();
        if !input.is_empty() {
            out.push_str("\nUser: ");
            out.push_str(&clip_chars(input, HISTORY_TURN_CHARS));
        }
        let reply = reply.trim();
        if !reply.is_empty() {
            out.push_str("\nAssistant: ");
            out.push_str(&clip_chars(reply, HISTORY_TURN_CHARS));
        }
    }
    Ok(out)
}
