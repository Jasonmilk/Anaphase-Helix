//! Kernel foundation tests: deterministic fold/replay, checkpoint integrity,
//! invalid transitions leave no journal row, wakeups obey the injected clock,
//! and malformed journal rows fail with named errors. All local: no network.

use anaphase::contract::{derive_job_id, Call, Expect};
use anaphase::criteria::exec_ok;
use anaphase::evidence::EvidenceRecord;
use anaphase::kernel::{
    Kernel, KernelError, MemoryObservation, SessionJournal, KERNEL_SCHEMA,
};
use anaphase::ledger::{Clock, LedgerRecord};
use anaphase::session_events::try_allocate_period_id;
use anaphase::trace::Redaction;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

struct ManualClock(AtomicU64);

impl ManualClock {
    fn new(now: u64) -> Arc<Self> { Arc::new(Self(AtomicU64::new(now))) }
    fn set(&self, now: u64) { self.0.store(now, Ordering::SeqCst); }
}

impl Clock for ManualClock {
    fn now(&self) -> u64 { self.0.load(Ordering::SeqCst) }
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("anaphase-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn redaction() -> Redaction { Redaction::new(vec![]) }

#[test]
fn replay_is_deterministic_and_matches_live_state() {
    let dir = temp_dir("kernel-replay");
    let job_id = derive_job_id("kernel test input");
    let period_id = try_allocate_period_id(&job_id, 1000).unwrap();
    let clock = ManualClock::new(1000);
    let mut journal = SessionJournal::create(dir.clone(), &period_id, &job_id, redaction()).unwrap();
    let mut kernel = Kernel::new(&period_id, &job_id, clock.clone());
    kernel.start(&mut journal, "compute 7 + 7").unwrap();
    kernel.record_memory(&mut journal, MemoryObservation {
        node_ids: vec!["n1".to_string()],
        trace_id: Some("mock-trace".to_string()),
        degraded: None,
    }).unwrap();
    kernel.checkpoint(&mut journal, "memory_observed").unwrap();

    let mut args0 = BTreeMap::new();
    args0.insert("x".to_string(), serde_json::json!(7));
    let calls = vec![
        Call { tool: "calc".to_string(), args: args0, expect: Some(Expect::Ok) },
        Call { tool: "report".to_string(), args: BTreeMap::new(), expect: Some(Expect::Ok) },
    ];
    kernel.record_plan(&mut journal, calls).unwrap();
    kernel.checkpoint(&mut journal, "plan").unwrap();

    for (i, (tool, data, duration)) in [("calc", r#"{"sum":14}"#, 12u64), ("report", r#"{"text":"14"}"#, 4u64)].iter().enumerate() {
        let step_id = format!("s{i}");
        let step = kernel.state().step(&step_id).unwrap().clone();
        assert_eq!(step.tool, *tool);
        kernel.start_step(&mut journal, &step_id).unwrap();
        let evidence = EvidenceRecord::new(
            &job_id, i as u32, tool, Expect::Ok, true, data, *duration,
        );
        kernel.finish_step(&mut journal, &step_id, evidence).unwrap();
        kernel.checkpoint(&mut journal, &format!("step-{i}")).unwrap();
    }

    kernel.schedule_wakeup(&mut journal, "w1", 1100, "timed follow-up").unwrap();
    clock.set(1099);
    assert!(kernel.fire_due_wakeups(&mut journal).unwrap().is_empty(), "wakeup must not fire before due_at");
    clock.set(1100);
    assert_eq!(kernel.fire_due_wakeups(&mut journal).unwrap(), vec!["w1".to_string()]);
    assert!(kernel.fire_due_wakeups(&mut journal).unwrap().is_empty(), "wakeup fires once");
    kernel.checkpoint(&mut journal, "wakeup_fired").unwrap();

    kernel.record_reply(&mut journal, "7 + 7 = 14").unwrap();
    let ids = kernel.state().evidence_ids();
    let reports = vec![
        exec_ok(true).with_provenance("ok", &ids[0]),
        exec_ok(true).with_provenance("ok", &ids[1]),
    ];
    kernel.record_ledger(&mut journal, LedgerRecord::met(&job_id, ids, reports)).unwrap();
    kernel.checkpoint(&mut journal, "verdict").unwrap();
    kernel.complete(&mut journal).unwrap();

    let live_state = kernel.state().clone();
    let live_digest = live_state.digest();
    let rows = journal.read_events().unwrap();
    assert!(rows.iter().all(|r| r.seq < rows.len() as u64));
    assert_eq!(rows.first().unwrap().event.kind(), "job_started");
    assert_eq!(rows.last().unwrap().event.kind(), "job_completed");
    assert!(journal.path().exists());

    let replay_journal = SessionJournal::open_replay(dir.clone(), &period_id).unwrap();
    let replayed = Kernel::replay(&replay_journal, ManualClock::new(5)).unwrap();
    assert_eq!(replayed.state(), &live_state, "replay must fold to the identical state");
    assert_eq!(replayed.state().digest(), live_digest);
    assert_eq!(replayed.state().checkpoints, live_state.checkpoints);
    assert_eq!(replayed.state().wakeups["w1"].fired_at, Some(1100));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn redacted_input_replays_with_matching_state_and_checkpoints() {
    let dir = temp_dir("kernel-replay-redacted-input");
    let raw_input = "please explain Bearer supersecret123";
    let job_id = derive_job_id(raw_input);
    let period_id = try_allocate_period_id(&job_id, 4000).unwrap();
    let clock = ManualClock::new(4000);
    let mut journal = SessionJournal::create(
        dir.clone(),
        &period_id,
        &job_id,
        Redaction::new(vec![]),
    )
    .unwrap();
    let mut kernel = Kernel::new(&period_id, &job_id, clock);
    kernel.start(&mut journal, raw_input).unwrap();
    kernel.checkpoint(&mut journal, "job_started").unwrap();

    let live_state = kernel.state().clone();
    let live_digest = live_state.digest();
    drop(journal);

    let path = dir.join(format!("{period_id}.events.jsonl"));
    let raw_log = std::fs::read_to_string(&path).unwrap();
    assert!(
        !raw_log.contains("supersecret123"),
        "raw bearer token leaked to the journal: {raw_log}"
    );
    assert!(raw_log.contains("[REDACTED]"), "journal has no redaction marker: {raw_log}");
    assert!(
        !live_state.input.as_deref().unwrap_or_default().contains("supersecret123"),
        "live kernel state kept the raw token: {:?}",
        live_state.input
    );
    assert!(live_state.input.as_deref().unwrap_or_default().contains("[REDACTED]"));

    let replay_journal = SessionJournal::open_replay(dir.clone(), &period_id).unwrap();
    let replayed = Kernel::replay(&replay_journal, ManualClock::new(0))
        .expect("replay must accept the same redacted representation the journal persisted");
    assert_eq!(replayed.state(), &live_state, "replay must fold to the identical canonical state");
    assert_eq!(replayed.state().digest(), live_digest);
    assert_eq!(replayed.state().checkpoints, live_state.checkpoints);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn redacted_reply_and_evidence_replay_with_matching_state_and_checkpoints() {
    let dir = temp_dir("kernel-replay-redacted-reply-evidence");
    let raw_input = "summarize report";
    let job_id = derive_job_id(raw_input);
    let period_id = try_allocate_period_id(&job_id, 5000).unwrap();
    let clock = ManualClock::new(5000);
    let redaction = Redaction::new(vec!["corp-secret-".to_string()]);
    let mut journal = SessionJournal::create(dir.clone(), &period_id, &job_id, redaction).unwrap();
    let mut kernel = Kernel::new(&period_id, &job_id, clock);
    kernel.start(&mut journal, raw_input).unwrap();
    kernel.checkpoint(&mut journal, "job_started").unwrap();

    let mut args = BTreeMap::new();
    args.insert("note".to_string(), serde_json::json!("api_key=plansecrettoken"));
    kernel.record_plan(&mut journal, vec![Call {
        tool: "echo".to_string(),
        args,
        expect: Some(Expect::Ok),
    }]).unwrap();
    kernel.checkpoint(&mut journal, "plan").unwrap();

    let step_id = "s0";
    kernel.start_step(&mut journal, step_id).unwrap();
    let evidence = EvidenceRecord::new(
        &job_id,
        0,
        "echo",
        Expect::Ok,
        true,
        "Bearer evidsecret corp-secret-999",
        7,
    );
    kernel.finish_step(&mut journal, step_id, evidence).unwrap();
    kernel.checkpoint(&mut journal, "step-0").unwrap();
    kernel.record_reply(&mut journal, "answer Bearer replysecret and corp-secret-888").unwrap();
    let ids = kernel.state().evidence_ids();
    kernel.record_ledger(
        &mut journal,
        LedgerRecord::met(&job_id, ids.clone(), vec![
            exec_ok(true).with_provenance("ok", &ids[0]),
        ]),
    ).unwrap();
    kernel.checkpoint(&mut journal, "verdict").unwrap();
    kernel.complete(&mut journal).unwrap();

    let live_state = kernel.state().clone();
    let live_digest = live_state.digest();
    drop(journal);

    let path = dir.join(format!("{period_id}.events.jsonl"));
    let raw_log = std::fs::read_to_string(&path).unwrap();
    for secret in ["evidsecret", "replysecret", "plansecrettoken", "corp-secret-999", "corp-secret-888"] {
        assert!(!raw_log.contains(secret), "raw secret {secret:?} leaked to journal: {raw_log}");
    }
    assert!(raw_log.contains("[REDACTED]"), "journal has no redaction marker: {raw_log}");
    assert_eq!(live_state.steps[step_id].args["note"], serde_json::json!("[REDACTED]"));
    assert_eq!(
        live_state.evidence[&format!("{job_id}#0")].data,
        "[REDACTED] [REDACTED]",
        "evidence data must be canonical redacted text"
    );
    assert_eq!(
        live_state.reply.as_deref(),
        Some("answer [REDACTED] and [REDACTED]"),
        "reply must be canonical redacted text"
    );

    let replay_journal = SessionJournal::open_replay(dir.clone(), &period_id).unwrap();
    let replayed = Kernel::replay(&replay_journal, ManualClock::new(0))
        .expect("replay must accept redacted reply/evidence/plan");
    assert_eq!(replayed.state(), &live_state);
    assert_eq!(replayed.state().digest(), live_digest);
    assert_eq!(replayed.state().checkpoints, live_state.checkpoints);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn tampered_checkpoint_is_rejected_by_replay() {
    let dir = temp_dir("kernel-tamper");
    let job_id = derive_job_id("kernel tamper input");
    let period_id = try_allocate_period_id(&job_id, 2000).unwrap();
    let clock = ManualClock::new(2000);
    let mut journal = SessionJournal::create(dir.clone(), &period_id, &job_id, redaction()).unwrap();
    let mut kernel = Kernel::new(&period_id, &job_id, clock);
    kernel.start(&mut journal, "hello").unwrap();
    kernel.checkpoint(&mut journal, "c1").unwrap();
    drop(journal);

    let path = dir.join(format!("{period_id}.events.jsonl"));
    let mut rows: Vec<serde_json::Value> = std::fs::read_to_string(&path).unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let checkpoint = rows.iter_mut().find(|r| r["data"]["kernel"]["event"]["kind"] == "checkpointed").unwrap();
    checkpoint["data"]["kernel"]["event"]["state_sha256"] = serde_json::json!("0".repeat(64));
    let text: String = rows.iter().map(|r| serde_json::to_string(r).unwrap() + "\n").collect();
    std::fs::write(&path, text).unwrap();

    let replay_journal = SessionJournal::open_replay(dir.clone(), &period_id).unwrap();
    let err = match Kernel::replay(&replay_journal, ManualClock::new(0)) {
        Ok(_) => panic!("tampered checkpoint must be rejected"),
        Err(e) => e,
    };
    assert!(matches!(err, KernelError::CheckpointMismatch { .. }), "got {err:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn invalid_transitions_do_not_append_any_row() {
    let dir = temp_dir("kernel-invalid");
    let job_id = derive_job_id("kernel invalid input");
    let period_id = try_allocate_period_id(&job_id, 3000).unwrap();
    let clock = ManualClock::new(3000);
    let mut journal = SessionJournal::create(dir.clone(), &period_id, &job_id, redaction()).unwrap();
    let mut kernel = Kernel::new(&period_id, &job_id, clock);

    let before = journal.read_events().unwrap_err();
    assert!(matches!(before, KernelError::EmptyLog));
    kernel.start(&mut journal, "hello").unwrap();
    let count = journal.read_events().unwrap().len();
    assert_eq!(count, 2);

    let err = kernel.finish_step(&mut journal, "s0", EvidenceRecord::new(
        &job_id, 0, "calc", Expect::Ok, true, "{}", 1,
    )).unwrap_err();
    assert!(matches!(err, KernelError::UnknownStep { .. }), "got {err:?}");
    assert_eq!(journal.read_events().unwrap().len(), count, "rejected transition must not append");

    let err = kernel.complete(&mut journal).err().unwrap();
    assert!(matches!(err, KernelError::EmptyReply), "got {err:?}");
    assert_eq!(journal.read_events().unwrap().len(), count);

    let err = kernel.start(&mut journal, "again").err().unwrap();
    assert!(matches!(err, KernelError::JobAlreadyStarted), "got {err:?}");
    assert_eq!(journal.read_events().unwrap().len(), count);

    kernel.record_reply(&mut journal, "answer").unwrap();
    let ids = kernel.state().evidence_ids();
    kernel.record_ledger(&mut journal, LedgerRecord::met(&job_id, ids, vec![
        exec_ok(true).with_provenance("text", ""),
    ])).unwrap();
    kernel.complete(&mut journal).unwrap();
    let completed_count = journal.read_events().unwrap().len();
    let err = kernel.fail(&mut journal, "too late").err().unwrap();
    assert!(matches!(err, KernelError::AlreadyTerminal { .. }), "got {err:?}");
    assert_eq!(journal.read_events().unwrap().len(), completed_count);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn malformed_journal_row_fails_with_named_error() {
    let dir = temp_dir("kernel-malformed");
    let period_id = "run-malformed-p0";
    let path = dir.join(format!("{period_id}.events.jsonl"));
    let row = format!(
        "{{\"type\":\"turn/start\",\"period_id\":\"{period_id}\",\"job_id\":\"run-malformed\",\"seq\":0,\"time\":\"1970-01-01T00:16:40Z\",\"data\":{{}}}}\n"
    );
    std::fs::write(&path, row).unwrap();

    let journal = SessionJournal::open_replay(dir.clone(), period_id).unwrap();
    let err = journal.read_events().unwrap_err();
    assert!(matches!(err, KernelError::MissingKernelPayload { seq: 0, .. }), "got {err:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn unsupported_schema_is_rejected() {
    let dir = temp_dir("kernel-schema");
    let period_id = "run-schema-p0";
    let path = dir.join(format!("{period_id}.events.jsonl"));
    let data = serde_json::json!({
        "kernel": {"schema": KERNEL_SCHEMA + 1, "event": {"kind": "job_started", "job_id": "run-schema", "at": 1000}}
    });
    let row = serde_json::json!({
        "type": "turn/start", "period_id": period_id, "job_id": "run-schema",
        "seq": 0, "time": "1970-01-01T00:16:40Z", "data": data,
    });
    std::fs::write(&path, serde_json::to_string(&row).unwrap() + "\n").unwrap();
    let journal = SessionJournal::open_replay(dir.clone(), period_id).unwrap();
    let err = journal.read_events().unwrap_err();
    assert!(matches!(err, KernelError::UnsupportedSchema { seq: 0, schema: 2 }), "got {err:?}");
    let _ = std::fs::remove_dir_all(dir);
}