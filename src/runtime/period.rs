//! Read-only period inspection. Legacy periods (rows without `data.kernel`)
//! are reported as `legacy_read_only` with the exact `MissingKernelPayload`
//! reason; their files are never rewritten or deleted.

use crate::kernel::{JobStatus, Kernel, KernelError, SessionJournal};
use crate::ledger::Clock;
use crate::session_events::read_period;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeriodInspection {
    pub period_id: String,
    /// `"kernel"` or `"legacy_read_only"`.
    pub status: String,
    #[serde(default)]
    pub job_status: Option<JobStatus>,
    #[serde(default)]
    pub reply: Option<String>,
    #[serde(default)]
    pub failure_reason: Option<String>,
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
                reply: state.reply.clone(),
                failure_reason: state.failure_reason.clone(),
                reason: None,
                rows: rows.len(),
                journal_path,
            })
        }
        Err(KernelError::MissingKernelPayload { seq, event_type }) => Ok(PeriodInspection {
            period_id: period_id.to_string(),
            status: "legacy_read_only".to_string(),
            job_status: None,
            reply: None,
            failure_reason: None,
            reason: Some(format!("legacy_read_only: MissingKernelPayload at seq {seq} ({event_type})")),
            rows: rows.len(),
            journal_path,
        }),
        Err(e) => Err(e),
    }
}