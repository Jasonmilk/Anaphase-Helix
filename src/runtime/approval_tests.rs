use super::*;
use crate::adapters::tentacle::ApprovalPending;
use crate::kernel::SessionJournal;
use crate::ledger::SystemClock;
use async_trait::async_trait;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Debug)]
enum FakeOutcome {
    Ok,
    ToolFail,
    PendingSame,
    PendingOtherRequest,
    PendingOtherTool,
    Denied(String),
    Frozen,
    Unavailable,
    StateUnavailable,
    Protocol,
    Transport,
}

struct FakeAction {
    outcome: Mutex<FakeOutcome>,
    calls: Mutex<Vec<(String, String, Option<String>)>>,
    executions: AtomicUsize,
}

impl FakeAction {
    fn new(outcome: FakeOutcome) -> Arc<Self> {
        Arc::new(Self {
            outcome: Mutex::new(outcome),
            calls: Mutex::new(Vec::new()),
            executions: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> Vec<(String, String, Option<String>)> {
        self.calls.lock().unwrap().clone()
    }
}

fn pending(request_id: &str, tool: &str, handle: &ApprovalHandle) -> ApprovalPending {
    ApprovalPending {
        request_id: request_id.to_string(),
        handle: handle.clone(),
        expires_at_ms: 2_000_000_000_000,
        action_fingerprint: "sha256:probe".to_string(),
        tool: tool.to_string(),
        critical_reason: "manifest_critical".to_string(),
    }
}

#[async_trait]
impl ActionPort for FakeAction {
    async fn execute(
        &self,
        _tool: &str,
        _params: &str,
        _trace_id: &str,
        _identity_labels: BTreeMap<String, String>,
        _seen_entropy_bloom: String,
    ) -> Result<ActionResponse, TentacleExecutionError> {
        self.executions.fetch_add(1, Ordering::SeqCst);
        Err(TentacleExecutionError::Other(
            "unexpected_direct_execute".to_string(),
        ))
    }

    async fn execute_with_approval(
        &self,
        tool: &str,
        params: &str,
        _trace_id: &str,
        _identity_labels: BTreeMap<String, String>,
        _seen_entropy_bloom: String,
        approval_handle: &ApprovalHandle,
    ) -> Result<ActionResponse, TentacleExecutionError> {
        self.executions.fetch_add(1, Ordering::SeqCst);
        self.calls.lock().unwrap().push((
            tool.to_string(),
            params.to_string(),
            Some(approval_handle.as_str().to_string()),
        ));
        let outcome = self.outcome.lock().unwrap().clone();
        match outcome {
            FakeOutcome::Ok => Ok(ActionResponse {
                ok: true,
                data: r#"{"applied":"alpha"}"#.to_string(),
                error: String::new(),
                duration_ms: 7,
            }),
            FakeOutcome::ToolFail => Ok(ActionResponse {
                ok: false,
                data: String::new(),
                error: "probe_side_effect_failed".to_string(),
                duration_ms: 5,
            }),
            FakeOutcome::PendingSame => Err(TentacleExecutionError::ApprovalPending(pending(
                "req_alpha",
                "approval_probe",
                approval_handle,
            ))),
            FakeOutcome::PendingOtherRequest => Err(TentacleExecutionError::ApprovalPending(
                pending("req_other", "approval_probe", approval_handle),
            )),
            FakeOutcome::PendingOtherTool => Err(TentacleExecutionError::ApprovalPending(pending(
                "req_alpha",
                "numbers",
                approval_handle,
            ))),
            FakeOutcome::Denied(detail) => Err(TentacleExecutionError::ApprovalDenied { detail }),
            FakeOutcome::Frozen => Err(TentacleExecutionError::ExecutionFrozen {
                detail: "operator_freeze_active".to_string(),
            }),
            FakeOutcome::Unavailable => Err(TentacleExecutionError::ApprovalUnavailable {
                detail: "state_store_not_configured".to_string(),
            }),
            FakeOutcome::StateUnavailable => {
                Err(TentacleExecutionError::SecurityStateUnavailable {
                    detail: "security_state_read_only".to_string(),
                })
            }
            FakeOutcome::Protocol => Err(TentacleExecutionError::ApprovalProtocolError {
                detail: "approval_challenge_invalid".to_string(),
            }),
            FakeOutcome::Transport => Err(TentacleExecutionError::Other(
                "transport down apv_req_alpha.secret-material".to_string(),
            )),
        }
    }
}

fn temp_events_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "anaphase-approval-{tag}-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn invocation(
    events_dir: &Path,
    action: Arc<dyn ActionPort>,
    request_id: &str,
) -> PendingInvocation {
    let args: BTreeMap<String, serde_json::Value> =
        serde_json::from_str(r#"{"note":"alpha"}"#).unwrap();
    PendingInvocation {
        request_id: request_id.to_string(),
        expires_at_ms: 2_000_000_000_000,
        action_fingerprint: "sha256:probe".to_string(),
        critical_reason: "manifest_critical".to_string(),
        handle: ApprovalHandle::new("apv_req_alpha.secret-material"),
        tool: "approval_probe".to_string(),
        params: r#"{"note":"alpha"}"#.to_string(),
        args,
        expect: Expect::Ok,
        trace_id: "trace-approval".to_string(),
        identity_labels: BTreeMap::new(),
        bloom: String::new(),
        step_index: 2,
        original_period_id: "period-original".to_string(),
        original_job_id: "job-original".to_string(),
        identity_label: Some("label-a".to_string()),
        action,
        events_dir: events_dir.to_path_buf(),
        redact: Redaction::new(Vec::new()),
        clock: Arc::new(SystemClock),
    }
}

fn collect_text(root: &Path) -> String {
    let mut out = String::new();
    fn walk(dir: &Path, out: &mut String) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                out.push_str(&text);
                out.push('\n');
            }
        }
    }
    walk(root, &mut out);
    out
}

fn registry_with(events_dir: &Path, action: Arc<dyn ActionPort>) -> Arc<ApprovalRegistry> {
    let registry = Arc::new(ApprovalRegistry::new());
    registry
        .remember(invocation(events_dir, action, "req_alpha"))
        .unwrap();
    registry
}

#[tokio::test]
async fn resume_executes_original_call_once_and_never_persists_handle() {
    let events_dir = temp_events_dir("once");
    let action = FakeAction::new(FakeOutcome::Ok);
    let registry = registry_with(&events_dir, action.clone());

    match resume_pending(&registry, "req_alpha").await {
        ResumeOutcome::Executed {
            tool,
            request_id,
            response,
            period_id,
            journal_path,
            journal_error,
        } => {
            assert_eq!(tool, "approval_probe");
            assert_eq!(request_id, "req_alpha");
            assert!(response.ok);
            assert_eq!(response.data, r#"{"applied":"alpha"}"#);
            assert!(period_id.starts_with("run-"), "{period_id}");
            assert!(PathBuf::from(&journal_path).exists(), "{journal_path}");
            assert_eq!(journal_error, None);
        }
        other => panic!("expected executed, got {other:?}"),
    }
    assert_eq!(action.executions.load(Ordering::SeqCst), 1);
    let calls = action.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "approval_probe");
    assert_eq!(calls[0].1, r#"{"note":"alpha"}"#);
    assert_eq!(calls[0].2.as_deref(), Some("apv_req_alpha.secret-material"));

    let second = resume_pending(&registry, "req_alpha").await;
    match second {
        ResumeOutcome::NotResumable {
            error_code,
            detail,
            request_id,
        } => {
            assert_eq!(error_code, "approval_continuation_consumed");
            assert_eq!(request_id, "req_alpha");
            assert!(detail.contains("already consumed"), "{detail}");
        }
        other => panic!("expected consumed on duplicate resume, got {other:?}"),
    }
    assert_eq!(action.executions.load(Ordering::SeqCst), 1);
    assert_eq!(registry.pending_count(), 0);

    let files = collect_text(&events_dir);
    assert!(files.contains("approval_resumed"), "{files}");
    assert!(files.contains("approval_resume_plan"), "{files}");
    assert!(files.contains("period-original"), "{files}");
    assert!(
        !files.contains("apv_"),
        "handle leaked into journal/ledger:\n{files}"
    );
    assert!(
        !files.contains("secret-material"),
        "handle leaked into journal/ledger"
    );
    let _ = std::fs::remove_dir_all(&events_dir);
}

#[tokio::test]
async fn resume_pending_keeps_capability_without_exposing_handle() {
    let events_dir = temp_events_dir("pending");
    let action = FakeAction::new(FakeOutcome::PendingSame);
    let registry = registry_with(&events_dir, action.clone());

    match resume_pending(&registry, "req_alpha").await {
        ResumeOutcome::Pending { presentation } => {
            assert_eq!(presentation.request_id, "req_alpha");
            assert_eq!(presentation.tool, "approval_probe");
            let json = serde_json::to_string(&presentation).unwrap();
            assert!(!json.contains("apv_"), "{json}");
            assert!(!json.contains("secret-material"), "{json}");
            let debug = format!("{presentation:?}");
            assert!(!debug.contains("apv_"), "{debug}");
        }
        other => panic!("expected still pending, got {other:?}"),
    }
    assert_eq!(action.executions.load(Ordering::SeqCst), 1);
    assert_eq!(registry.pending_count(), 1);

    *action.outcome.lock().unwrap() = FakeOutcome::Ok;
    match resume_pending(&registry, "req_alpha").await {
        ResumeOutcome::Executed { response, .. } => assert!(response.ok),
        other => panic!("expected later explicit resume to execute, got {other:?}"),
    }
    assert_eq!(action.executions.load(Ordering::SeqCst), 2);
    assert_eq!(registry.pending_count(), 0);
    let files = collect_text(&events_dir);
    assert!(!files.contains("apv_"), "handle leaked:\n{files}");
    let _ = std::fs::remove_dir_all(&events_dir);
}

#[tokio::test]
async fn resume_pending_binding_mismatch_is_protocol_failure_and_consumes() {
    for (outcome, label) in [
        (FakeOutcome::PendingOtherRequest, "request"),
        (FakeOutcome::PendingOtherTool, "tool"),
    ] {
        let events_dir = temp_events_dir("mismatch");
        let action = FakeAction::new(outcome);
        let registry = registry_with(&events_dir, action.clone());
        match resume_pending(&registry, "req_alpha").await {
            ResumeOutcome::Failed {
                error_code,
                detail,
                executed,
                ..
            } => {
                assert_eq!(error_code, "tentacle_approval_protocol_error", "{label}");
                assert_eq!(detail, "approval_pending_challenge_binding_mismatch");
                assert!(!executed);
            }
            other => panic!("expected protocol failure for {label}, got {other:?}"),
        }
        assert_eq!(registry.pending_count(), 0);
        match resume_pending(&registry, "req_alpha").await {
            ResumeOutcome::NotResumable { error_code, .. } => {
                assert_eq!(error_code, "approval_continuation_consumed");
            }
            other => panic!("expected consumed after protocol failure, got {other:?}"),
        }
        assert_eq!(action.executions.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&events_dir);
    }
}

#[tokio::test]
async fn resume_named_failures_are_terminal_redacted_and_side_effect_free() {
    let cases = [
        (
            FakeOutcome::Denied("approval_denied_by_operator apv_leak.secret".to_string()),
            "tentacle_approval_denied",
            true,
        ),
        (FakeOutcome::Frozen, "tentacle_execution_frozen", false),
        (
            FakeOutcome::Unavailable,
            "tentacle_approval_unavailable",
            false,
        ),
        (
            FakeOutcome::StateUnavailable,
            "tentacle_security_state_unavailable",
            false,
        ),
        (
            FakeOutcome::Protocol,
            "tentacle_approval_protocol_error",
            false,
        ),
        (FakeOutcome::Transport, "tentacle_execution_failed", true),
    ];
    for (outcome, expected_code, must_redact) in cases {
        let events_dir = temp_events_dir("named");
        let action = FakeAction::new(outcome);
        let registry = registry_with(&events_dir, action.clone());
        match resume_pending(&registry, "req_alpha").await {
            ResumeOutcome::Failed {
                error_code,
                detail,
                tool,
                request_id,
                executed,
            } => {
                assert_eq!(error_code, expected_code);
                assert_eq!(tool.as_deref(), Some("approval_probe"));
                assert_eq!(request_id, "req_alpha");
                assert!(!executed);
                if must_redact {
                    assert!(!detail.contains("apv_"), "{detail}");
                    assert!(detail.contains("<redacted>"), "{detail}");
                }
            }
            other => panic!("expected {expected_code}, got {other:?}"),
        }
        assert_eq!(registry.pending_count(), 0);
        match resume_pending(&registry, "req_alpha").await {
            ResumeOutcome::NotResumable { error_code, .. } => {
                assert_eq!(error_code, "approval_continuation_consumed");
            }
            other => panic!("expected consumed after {expected_code}, got {other:?}"),
        }
        assert_eq!(action.executions.load(Ordering::SeqCst), 1);
        let files = collect_text(&events_dir);
        assert!(
            !files.contains("apv_"),
            "handle leaked for {expected_code}:\n{files}"
        );
        assert!(
            files.contains(expected_code),
            "journal lacks {expected_code}:\n{files}"
        );
        let _ = std::fs::remove_dir_all(&events_dir);
    }
}

#[tokio::test]
async fn tool_failure_response_is_executed_once_and_journaled_terminal() {
    let events_dir = temp_events_dir("tool-fail");
    let action = FakeAction::new(FakeOutcome::ToolFail);
    let registry = registry_with(&events_dir, action.clone());
    match resume_pending(&registry, "req_alpha").await {
        ResumeOutcome::Executed {
            response,
            journal_error,
            ..
        } => {
            assert!(!response.ok);
            assert_eq!(response.error, "probe_side_effect_failed");
            assert_eq!(journal_error, None);
        }
        other => panic!("expected executed tool failure, got {other:?}"),
    }
    assert_eq!(action.executions.load(Ordering::SeqCst), 1);
    let files = collect_text(&events_dir);
    assert!(files.contains("approval_resume_tool_failed"), "{files}");
    assert!(files.contains("\"kind\":\"job_failed\""), "{files}");
    assert!(files.contains("\"verdict\":\"Unmet\""), "{files}");
    assert!(!files.contains("apv_"), "{files}");
    let _ = std::fs::remove_dir_all(&events_dir);
}

#[test]
fn post_execution_journal_failure_is_surfaced_from_finalize() {
    let events_dir = temp_events_dir("post-journal");
    let action = FakeAction::new(FakeOutcome::Ok);
    let inv = invocation(&events_dir, action, "req_alpha");
    let mut resume = begin_resume_journal(&inv).expect("resume journal starts");
    // Swap only the writer after the pre-execution journal exists: this is a
    // real append failure (read-only journal), not a fake error string.
    resume.journal =
        SessionJournal::open_replay(events_dir.clone(), &resume.period_id).expect("replay journal");
    let resp = ActionResponse {
        ok: true,
        data: r#"{"applied":"alpha"}"#.to_string(),
        error: String::new(),
        duration_ms: 7,
    };
    let err = finalize_resume_success(&mut resume, &inv, &resp, &resp.data, "tool_executed")
        .expect("post-execution journal failure must be reported");
    assert!(err.contains("journal opened read-only"), "{err}");
    let _ = std::fs::remove_dir_all(&events_dir);
}

#[tokio::test]
async fn journal_failure_never_calls_tentacle_and_consumes_capability() {
    let file_path = std::env::temp_dir().join(format!(
        "anaphase-approval-not-a-dir-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(&file_path, "not a directory").unwrap();
    let action = FakeAction::new(FakeOutcome::Ok);
    let registry = registry_with(&file_path, action.clone());
    match resume_pending(&registry, "req_alpha").await {
        ResumeOutcome::Failed {
            error_code,
            executed,
            ..
        } => {
            assert_eq!(error_code, "approval_resume_journal_failed");
            assert!(!executed);
        }
        other => panic!("expected journal failure, got {other:?}"),
    }
    assert_eq!(action.executions.load(Ordering::SeqCst), 0);
    assert_eq!(registry.pending_count(), 0);
    match resume_pending(&registry, "req_alpha").await {
        ResumeOutcome::NotResumable { error_code, .. } => {
            assert_eq!(error_code, "approval_continuation_consumed");
        }
        other => panic!("expected consumed, got {other:?}"),
    }
    let _ = std::fs::remove_file(&file_path);
}

#[tokio::test]
async fn registry_claims_unknown_consumed_inflight_duplicate_and_discard() {
    let events_dir = temp_events_dir("claims");
    let action = FakeAction::new(FakeOutcome::Ok);
    let registry = registry_with(&events_dir, action);

    match registry.begin_resume("req_missing") {
        Err(ResumeClaimError::Unknown) => {}
        other => panic!("expected unknown, got {:?}", other.map(|_| "lease")),
    }
    let lease = registry.begin_resume("req_alpha").unwrap();
    match registry.begin_resume("req_alpha") {
        Err(ResumeClaimError::InFlight) => {}
        other => panic!("expected in-flight, got {:?}", other.map(|_| "lease")),
    }
    lease.keep_pending();
    assert_eq!(registry.pending_count(), 1);

    let duplicate = registry.remember(invocation(
        &events_dir,
        FakeAction::new(FakeOutcome::Ok),
        "req_alpha",
    ));
    assert_eq!(
        duplicate.unwrap_err(),
        "approval_request_id_already_registered"
    );

    registry.discard("req_alpha");
    assert_eq!(registry.pending_count(), 0);
    match registry.begin_resume("req_alpha") {
        Err(ResumeClaimError::Unknown) => {}
        other => panic!(
            "expected discarded to be unknown, got {:?}",
            other.map(|_| "lease")
        ),
    }
    let _ = std::fs::remove_dir_all(&events_dir);
}

#[tokio::test]
async fn operator_hint_prefers_explicit_env_over_directory_or_placeholder() {
    let _ = operator_command_from_env();
    assert_eq!(
        operator_command("/opt/helix/tentacle-operator", Some("/tmp/space dir")),
        "/opt/helix/tentacle-operator --security-state-dir '/tmp/space dir'"
    );
    assert_eq!(
        operator_command("/opt/helix tools/tentacle-operator", Some("/tmp/space dir")),
        "'/opt/helix tools/tentacle-operator' --security-state-dir '/tmp/space dir'"
    );
    assert!(operator_command("/opt/helix/tentacle-operator", None).contains("<security-state-dir>"));
}
