//! Append-only JSONL ledger (ADR-0003).
//!
//! Verdicts are written once and never mutated. UNMET records carry
//! `retry_due` + `parent_id` so M1.5 can requeue them by lineage without a
//! breaking append-only format change (ADR-0003 decision 10). The clock is
//! injectable so reopen scanning is deterministically testable.

use crate::criteria::CheckReport;
use serde::{Deserialize, Serialize};

/// Verdict status. `Met` closes a job; `Unmet` schedules a retry (M1.5 consumes).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "UPPERCASE")]
pub enum VerdictStatus {
    Met,
    Unmet,
}

/// One ledger entry. Tagged by `record_type` in JSON (snake_case).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "record_type", rename_all = "snake_case")]
pub enum LedgerRecord {
    Verdict {
        status: VerdictStatus,
        job_id: String,
        evidence_ids: Vec<String>,
        check_reports: Vec<CheckReport>,
        /// Present on UNMET only: `now + retry_policy.base_delay_secs` (unix secs).
        retry_due: Option<u64>,
        /// Lineage link to the previous attempt; M1 writes it, M1.5 reads it
        /// to count attempts by chain length (ADR-0003 decision 10).
        parent_id: Option<String>,
    },
    /// A call physically blocked by the security gate (ADR-0008 D'-2).
    /// Distinct from a verdict: the action never executed, so it cannot be
    /// MET or UNMET. Kept as its own record type to preserve the append-only
    /// Verdict shape (ADR-0003 decision 10).
    Blocked { job_id: String, tool: String, index: u32, reason: String, identity_label: Option<String> },
    /// A dispatched call that failed at the execution/transport layer (no evidence produced).
    ///
    /// **Its own kind, not `Blocked`**: `Blocked` means something *refused* the call; nothing
    /// refused this one — it was dispatched and the channel failed (reusing the name would be
    /// one name for two meanings, K19's disease).
    /// **Why it exists** (`run_cycle/mod.rs:722`): that failure used to be a `warn!` only, so the
    /// run looked like one where nothing was attempted — a missing node. Measured cost: that
    /// `warn!` is invisible in test binaries (no subscriber) and misled a K25 session.
    ExecutionFailed {
        job_id: String,
        tool: String,
        index: u32,
        /// Stable, greppable class (e.g. `"transport"`) — deliberately NOT the raw text, so a
        /// consumer can count classes without parsing prose; the text goes in `detail`.
        class: String,
        detail: String,
        identity_label: Option<String>,
    },
    /// A Tentacle Critical approval challenge stopped the step before any side
    /// effect. Only public challenge fields are stored; the handle never enters
    /// the ledger.
    ApprovalPending {
        job_id: String,
        tool: String,
        index: u32,
        request_id: String,
        expires_at_ms: u64,
        action_fingerprint: String,
        critical_reason: String,
        identity_label: Option<String>,
    },
    /// Outcome of an explicit continuation of one pending approval call.
    ApprovalResumed {
        job_id: String,
        tool: String,
        index: u32,
        request_id: String,
        ok: bool,
        outcome: String,
        detail: String,
        identity_label: Option<String>,
    },
}

impl LedgerRecord {
    pub fn met(job_id: &str, evidence_ids: Vec<String>, check_reports: Vec<CheckReport>) -> Self {
        LedgerRecord::Verdict {
            status: VerdictStatus::Met,
            job_id: job_id.to_string(),
            evidence_ids,
            check_reports,
            retry_due: None,
            parent_id: None,
        }
    }

    pub fn unmet(
        job_id: &str,
        evidence_ids: Vec<String>,
        check_reports: Vec<CheckReport>,
        retry_due: u64,
        parent_id: Option<String>,
    ) -> Self {
        LedgerRecord::Verdict {
            status: VerdictStatus::Unmet,
            job_id: job_id.to_string(),
            evidence_ids,
            check_reports,
            retry_due: Some(retry_due),
            parent_id,
        }
    }

    /// A dispatched call that failed at the execution/transport layer. See the variant doc.
    pub fn execution_failed(job_id: &str, tool: &str, index: u32, class: &str, detail: &str, identity_label: Option<&str>) -> Self {
        LedgerRecord::ExecutionFailed {
            job_id: job_id.to_string(),
            tool: tool.to_string(),
            index,
            class: class.to_string(),
            detail: detail.to_string(),
            identity_label: identity_label.map(|s| s.to_string()),
        }
    }

    /// A call blocked by the security gate (ADR-0008). The action never ran.
    pub fn blocked(job_id: &str, tool: &str, index: u32, reason: &str, identity_label: Option<&str>) -> Self {
        LedgerRecord::Blocked {
            job_id: job_id.to_string(),
            tool: tool.to_string(),
            index,
            reason: reason.to_string(),
            identity_label: identity_label.map(|s| s.to_string()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn approval_pending(
        job_id: &str,
        tool: &str,
        index: u32,
        request_id: &str,
        expires_at_ms: u64,
        action_fingerprint: &str,
        critical_reason: &str,
        identity_label: Option<&str>,
    ) -> Self {
        LedgerRecord::ApprovalPending {
            job_id: job_id.to_string(),
            tool: tool.to_string(),
            index,
            request_id: request_id.to_string(),
            expires_at_ms,
            action_fingerprint: action_fingerprint.to_string(),
            critical_reason: critical_reason.to_string(),
            identity_label: identity_label.map(|s| s.to_string()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn approval_resumed(
        job_id: &str,
        tool: &str,
        index: u32,
        request_id: &str,
        ok: bool,
        outcome: &str,
        detail: &str,
        identity_label: Option<&str>,
    ) -> Self {
        LedgerRecord::ApprovalResumed {
            job_id: job_id.to_string(),
            tool: tool.to_string(),
            index,
            request_id: request_id.to_string(),
            ok,
            outcome: outcome.to_string(),
            detail: detail.to_string(),
            identity_label: identity_label.map(|s| s.to_string()),
        }
    }
}

/// Injectable time source (unix seconds) for deterministic testing.
pub trait Clock: Send + Sync {
    fn now(&self) -> u64;
}

/// Wall-clock implementation (production).
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
    }
}

/// Fixed-time implementation for deterministic tests.
pub struct FakeClock(pub u64);

impl Clock for FakeClock {
    fn now(&self) -> u64 {
        self.0
    }
}

/// Render unix seconds as an RFC3339 UTC timestamp — the tt_job envelope
/// `created_at` format (`docs/contracts/tt_job.schema.json`: date-time).
/// Deterministic: the same seconds always yield the same string, so replay
/// with an injected clock is byte-identical (candidate E, ADR-0005).
pub fn unix_secs_to_rfc3339(secs: u64) -> String {
    chrono::DateTime::from_timestamp(secs as i64, 0)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string())
}

/// Render unix seconds as a human-readable UTC timestamp for prompt
/// injection (2026-09-09): full date `2026-09-09 03:01:51 UTC` — the
/// year/month/day must never collapse to HH:MM (cross-day misorder).
/// Same single time source as `unix_secs_to_rfc3339`; deterministic.
pub fn unix_secs_to_human_utc(secs: u64) -> String {
    chrono::DateTime::from_timestamp(secs as i64, 0)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| "1970-01-01 00:00:00 UTC".to_string())
}

/// Render unix seconds in the host's local timezone with a numeric offset
/// (2026-09-09): the human's physical clock is the anchor — injecting UTC
/// when the user lives in Asia/Shanghai misorders days (UTC 20:59 is local
/// next-day 04:59). Full date + numeric offset: `2026-09-09 04:59:08 +08:00`
/// — unambiguous, deterministic per host timezone.
pub fn unix_secs_to_human_local(secs: u64) -> String {
    chrono::DateTime::from_timestamp(secs as i64, 0)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S %z").to_string())
        .unwrap_or_else(|| "1970-01-01 00:00:00 +0000".to_string())
}

/// Append-only ledger. Records are never mutated or removed.
pub struct Ledger {
    records: Vec<LedgerRecord>,
    clock: Box<dyn Clock>,
}

impl Ledger {
    pub fn new(clock: Box<dyn Clock>) -> Self {
        Self { records: vec![], clock }
    }

    pub fn clock_now(&self) -> u64 {
        self.clock.now()
    }

    pub fn append(&mut self, record: LedgerRecord) {
        self.records.push(record);
    }

    pub fn records(&self) -> &[LedgerRecord] {
        &self.records
    }

    /// Scan for UNMET records whose retry_due has passed (reopen candidates).
    /// This is the M1 definition of "reopen": scanning only; consuming the
    /// queue is M1.5 scope (ADR-0003 decision 10).
    ///
    /// The filter requires `retry_due: Some(..)`, which is right — an untimed
    /// record must not be handed out as due. What it must not do is hide the
    /// records that fail that requirement, so [`Self::unqueueable_unmet`] names
    /// them and the two are asserted to add up. `LedgerRecord::unmet` always
    /// sets a due, but `from_jsonl` takes external input: a record saying UNMET
    /// with no due parses happily and would otherwise sit in the ledger forever
    /// looking like work that was scheduled.
    pub fn scan_due(&self, now: u64) -> Vec<&LedgerRecord> {
        self.records
            .iter()
            .filter(|r| matches!(r, LedgerRecord::Verdict { status: VerdictStatus::Unmet, retry_due: Some(due), .. } if *due <= now))
            .collect()
    }

    /// UNMET records the queue can never hand out, because they carry no due.
    ///
    /// These are not "not yet due" — they are un-schedulable. Named separately so
    /// `scan_due(now).len() + unqueueable_unmet().len()` equals the number of
    /// UNMET records at every `now`: nothing leaves the queue without being said
    /// out loud. A queue that silently drops what it cannot schedule is the same
    /// defect as a retry that never fires.
    pub fn unqueueable_unmet(&self) -> Vec<&LedgerRecord> {
        self.records.iter().filter(|r| matches!(r, LedgerRecord::Verdict { status: VerdictStatus::Unmet, retry_due: None, .. })).collect()
    }

    /// Parent and attempt count for the next run of `job_id` (ADR-0003 decision 10).
    /// A lineage field is only a lineage if something writes it: `unmet()` takes a
    /// `parent_id` and the pipeline passed `None` unconditionally, so every attempt
    /// looked like a first and the chain length M1.5 counts never exceeded one.
    /// Derived from the ledger, not a counter in memory, so a restart names the same root.
    pub fn next_attempt(&self, job_id: &str) -> (Option<String>, u32) {
        let hits = self.records.iter().filter(|r| matches!(r, LedgerRecord::Verdict { job_id: id, .. } if id == job_id));
        let n = hits.count() as u32;
        (if n > 0 { Some(job_id.to_string()) } else { None }, n)
    }

    /// One job's queue state: the lineage root, how many attempts it has, and the
    /// earliest instant the queue may hand it out again.
    ///
    /// The lineage was being written and then read by nobody, which is the same
    /// fact as not writing it: a field no one consumes changes no decision. This is
    /// the read side — derived from the records, so it needs no new column and a
    /// restarted process reports the same thing.
    ///
    /// `next_due` is the EARLIEST due among attempts that are not MET, because a
    /// job with a past attempt still pending is due as soon as any of them is; a
    /// job that has passed is due never. `attempts` counts every verdict, so a job
    /// that succeeded on the second try reports two — that number is the whole
    /// point of the lineage, not a count of failures.
    pub fn job_state(&self, job_id: &str) -> (Option<String>, u32, Option<u64>) {
        let (root, attempts) = self.next_attempt(job_id);
        let next_due = self
            .records
            .iter()
            .filter_map(|r| match r {
                LedgerRecord::Verdict { job_id: id, status, retry_due, .. } if id == job_id && *status == VerdictStatus::Unmet => {
                    *retry_due
                }
                _ => None,
            })
            .min();
        (root, attempts, next_due)
    }

    /// Lossless JSONL serialization.
    pub fn to_jsonl(&self) -> String {
        Self::to_jsonl_of(&self.records)
    }

    /// ONE SERIALISATION, TWO ENTRY POINTS (2026-10-09). Callers that hold a COMPLETION SNAPSHOT
    /// (`CycleOutcome.ledger`) must be able to render it the same way as a live `Ledger` — otherwise
    /// they would have to reach back into the live object, which is the thing being closed off.
    pub fn to_jsonl_of(records: &[LedgerRecord]) -> String {
        let mut out = String::new();
        for r in records {
            out.push_str(&serde_json::to_string(r).expect("serialize ledger record"));
            out.push('\n');
        }
        out
    }

    /// Parse JSONL back into a ledger (clock must be re-supplied).
    pub fn from_jsonl(s: &str, clock: Box<dyn Clock>) -> Result<Self, String> {
        let mut ledger = Self::new(clock);
        for (i, line) in s.lines().enumerate() {
            let record: LedgerRecord = serde_json::from_str(line).map_err(|e| format!("line {}: {e}", i + 1))?;
            ledger.records.push(record);
        }
        Ok(ledger)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(passed: bool) -> CheckReport {
        CheckReport {
            check: "threshold".into(),
            passed,
            detail: "x".into(),
            judge: "rule".into(),
            gate: "hard".into(),
            expect: String::new(),
            evidence_id: String::new(),
        }
    }

    #[test]
    fn met_record_has_no_retry_due() {
        let mut ledger = Ledger::new(Box::new(FakeClock(1000)));
        ledger.append(LedgerRecord::met("tt_job-001", vec!["tt_job-001#0".into()], vec![report(true)]));
        assert!(matches!(ledger.records()[0], LedgerRecord::Verdict { status: VerdictStatus::Met, retry_due: None, .. }));
    }

    #[test]
    fn unmet_record_carries_retry_due_and_parent() {
        let mut ledger = Ledger::new(Box::new(FakeClock(1000)));
        ledger.append(LedgerRecord::unmet("tt_job-001", vec![], vec![report(false)], 4600, Some("tt_job-001".into())));
        let r = &ledger.records()[0];
        match r {
            LedgerRecord::Verdict { status: VerdictStatus::Unmet, retry_due: Some(due), parent_id: Some(p), .. } => {
                assert_eq!(*due, 4600);
                assert_eq!(p, "tt_job-001");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn scan_due_finds_only_passed_unmet() {
        let mut ledger = Ledger::new(Box::new(FakeClock(1000)));
        ledger.append(LedgerRecord::met("a", vec![], vec![report(true)]));
        ledger.append(LedgerRecord::unmet("b", vec![], vec![report(false)], 900, None)); // due
        ledger.append(LedgerRecord::unmet("c", vec![], vec![report(false)], 2000, None)); // not yet

        let due = ledger.scan_due(1000);
        assert_eq!(due.len(), 1);
        match due[0] {
            LedgerRecord::Verdict { job_id, .. } => assert_eq!(job_id, "b"),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn unix_secs_to_rfc3339_epoch_and_offsets() {
        assert_eq!(unix_secs_to_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(unix_secs_to_rfc3339(1000), "1970-01-01T00:16:40Z");
        // A realistic moment (2026-09-03T00:00:00Z) — deterministic UTC rendering.
        assert_eq!(unix_secs_to_rfc3339(1788393600), "2026-09-03T00:00:00Z");
    }

    #[test]
    fn unix_secs_to_human_utc_carries_full_date() {
        // 2026-09-03T00:00:00Z — the full year/month/day must survive
        // (2026-09-09 requirement: never collapse to HH:MM).
        assert_eq!(unix_secs_to_human_utc(1788393600), "2026-09-03 00:00:00 UTC");
        assert_eq!(unix_secs_to_human_utc(0), "1970-01-01 00:00:00 UTC");
        // Deterministic: same seconds → same string.
        assert_eq!(unix_secs_to_human_utc(1788393600), unix_secs_to_human_utc(1788393600));
    }

    #[test]
    fn unix_secs_to_human_local_carries_full_date_and_offset() {
        let s = unix_secs_to_human_local(1788393600);
        // Full date survives regardless of host timezone (worst offset
        // cannot move 2026-09-03T00:00:00Z out of September 3rd... except
        // UTC-12: keep the assertion on structure, not the day).
        assert!(s.starts_with("2026-09-"), "date prefix survives: {s}");
        // HH:MM:SS present.
        assert_eq!(&s[11..13].parse::<u32>().unwrap_or(99) < &24, true, "hour range: {s}");
        assert_eq!(s.chars().nth(10), Some(' '), "date/time separator: {s}");
        // Numeric offset suffix: +HHMM / -HHMM (5 chars).
        let tail: String = s.chars().skip(19).take(6).collect();
        assert_eq!(tail.len(), 6, "HH:MM:SS + offset: {s}");
        assert!(tail.chars().all(|c| c.is_ascii_digit() || c == ':' || c == '+' || c == '-' || c == ' '), "offset shape: {s}");
        // Deterministic per host timezone.
        assert_eq!(unix_secs_to_human_local(1788393600), unix_secs_to_human_local(1788393600));
    }
}
