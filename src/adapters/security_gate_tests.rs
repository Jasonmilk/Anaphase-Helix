//! Unit tests for the HTTP security-gate adapter.
//!
//! A child module of `security_gate` (mounted with `#[path]`), so it can reach the
//! private decision helpers. It lives in its own file because the line budget counts an
//! inline `#[cfg(test)] mod` as production NCLOC: the same tests cost 246 lines there
//! and nothing here (test paths are excluded), and the file that ships is the smaller
//! one. `src/reflex_tests.rs` was split out for the same reason.

use super::*;
use crate::security::GateCheck;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

fn check() -> GateCheck {
    GateCheck {
        job_id: "job-1".to_string(),
        index: 0,
        scope: "anaphase".to_string(),
        tool: "danger_tool".to_string(),
        args_json: r#"{"target":"/tmp"}"#.to_string(),
        identity_labels: BTreeMap::new(),
    }
}

#[derive(Debug)]
struct FakeTransport {
    reply: Result<(u16, String), String>,
    sent: Arc<Mutex<Vec<(String, String, Option<String>)>>>,
}

impl FakeTransport {
    fn replying(
        status: u16,
        body: &str,
    ) -> (Box<dyn GateTransport>, Arc<Mutex<Vec<(String, String, Option<String>)>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let t = FakeTransport {
            reply: Ok((status, body.to_string())),
            sent: sent.clone(),
        };
        (Box::new(t), sent)
    }

    fn failing(why: &str) -> Box<dyn GateTransport> {
        Box::new(FakeTransport {
            reply: Err(why.to_string()),
            sent: Arc::new(Mutex::new(Vec::new())),
        })
    }
}

#[async_trait]
impl GateTransport for FakeTransport {
    async fn post_json(
        &self,
        url: &str,
        body: String,
        bearer: Option<&str>,
    ) -> Result<(u16, String), String> {
        self.sent
            .lock()
            .unwrap()
            .push((url.to_string(), body, bearer.map(str::to_string)));
        self.reply.clone()
    }
}

async fn verdict_from(status: u16, body: &str) -> GateVerdict {
    verdict_from_with_token(status, body, None).await
}

async fn verdict_from_with_token(status: u16, body: &str, token: Option<&str>) -> GateVerdict {
    let (t, _) = FakeTransport::replying(status, body);
    HttpSecurityGate::with_transport_and_token(
        "http://gate.test/v1/gate",
        t,
        token.map(str::to_string),
    )
    .check(&check())
    .await
}

#[test]
fn every_failure_path_fails_closed_and_names_its_class() {
    // SD-01 contract (2026-12-30): infrastructure/protocol failures are
    // `GateUnavailable`, never `HitlRequired` and never permitting.
    let cases: [(&str, GateVerdict); 4] = [
        ("transport", unreachable_verdict("connection refused")),
        ("http 500", verdict_for(500, "{}")),
        ("not json", verdict_for(200, "<html/>")),
        ("unknown decision", verdict_for(200, r#"{"decision":"maybe"}"#)),
    ];
    for (label, verdict) in cases {
        assert!(!verdict.permits(), "{label}: must not permit");
        assert!(
            matches!(verdict, GateVerdict::GateUnavailable(_)),
            "{label}: must be GateUnavailable, got {verdict:?}"
        );
    }
}

/// The same table, but driven through `check` — so a future edit that stops consulting
/// the transport, or maps its error to `Pass`, is caught here and not only in the unit
/// of the mapping function.
#[tokio::test]
async fn check_never_permits_on_any_failure() {
    let blocked = [
        ("http 503", verdict_from(503, "upstream down").await),
        ("http 404", verdict_from(404, "").await),
        ("http 400", verdict_from(400, r#"{"error":{"type":"bad"}}"#).await),
        ("http 429", verdict_from(429, "").await),
        ("not json", verdict_from(200, "<html/>").await),
        (
            "unknown decision",
            verdict_from(200, r#"{"decision":"maybe"}"#).await,
        ),
        ("missing decision", verdict_from(200, "{}").await),
    ];
    for (label, verdict) in blocked {
        assert!(
            !verdict.permits(),
            "{label}: must not permit, got {verdict:?}"
        );
        assert!(
            matches!(verdict, GateVerdict::GateUnavailable(_)),
            "{label}: must be GateUnavailable, got {verdict:?}"
        );
    }
    let transport_error = HttpSecurityGate::with_transport(
        "http://gate.test/v1/gate",
        FakeTransport::failing("connection refused"),
    )
    .check(&check())
    .await;
    assert!(
        !transport_error.permits(),
        "a transport error is not an approval: {transport_error:?}"
    );
    assert!(
        matches!(transport_error, GateVerdict::GateUnavailable(_)),
        "a transport error is GateUnavailable, got {transport_error:?}"
    );
}

/// 401 and 403 are identity-layer refusals: they map to the two `AuthFailure`
/// kinds, never to `HitlRequired`, never to `Reject`, and never permit.
#[tokio::test]
async fn authentication_and_scope_refusals_map_to_auth_failure_kinds() {
    let unauthorized = verdict_from(
        401,
        r#"{"error":{"type":"auth_missing","message":"missing bearer credential"}}"#,
    )
    .await;
    assert_eq!(
        unauthorized,
        GateVerdict::AuthFailure {
            kind: GateAuthFailureKind::Unauthenticated,
            reason: "missing bearer credential".to_string(),
        }
    );
    assert!(!unauthorized.permits());
    assert!(!matches!(unauthorized, GateVerdict::HitlRequired(_)));

    let insufficient = verdict_from(
        403,
        r#"{"error":{"type":"insufficient_scope","message":"requested scope is not held"}}"#,
    )
    .await;
    assert_eq!(
        insufficient,
        GateVerdict::AuthFailure {
            kind: GateAuthFailureKind::InsufficientScope,
            reason: "requested scope is not held".to_string(),
        }
    );
    assert!(!insufficient.permits());
    assert!(!matches!(insufficient, GateVerdict::HitlRequired(_)));
}

/// A 401/403 body cannot downgrade itself to observe mode: status wins, and the
/// body is only consulted for the human-readable `error.message`.
#[tokio::test]
async fn auth_refusals_are_never_softened_by_an_observe_only_body() {
    for (status, kind) in [
        (401, GateAuthFailureKind::Unauthenticated),
        (403, GateAuthFailureKind::InsufficientScope),
    ] {
        let body = r#"{"decision":"reject","observe_only":true,"reason":"observe"}"#;
        let verdict = verdict_from(status, body).await;
        assert!(!verdict.permits(), "HTTP {status} must not permit: {verdict:?}");
        assert_eq!(
            verdict,
            GateVerdict::AuthFailure {
                kind,
                reason: format!("security gate returned HTTP {status}"),
            }
        );
        // A stray `observe_only: true` in a 5xx body is equally powerless.
        let unavailable = verdict_from(500, body).await;
        assert!(
            matches!(unavailable, GateVerdict::GateUnavailable(_)),
            "HTTP 500 must be GateUnavailable, got {unavailable:?}"
        );
    }
}

/// Non-2xx statuses outside 401/403 are infrastructure/protocol failures, and so
/// are transport errors and timeouts — never `HitlRequired`.
#[tokio::test]
async fn non_auth_status_and_transport_errors_map_to_gate_unavailable() {
    for status in [400u16, 404, 429, 500, 502, 503] {
        let verdict = verdict_from(status, "upstream down").await;
        assert!(
            matches!(verdict, GateVerdict::GateUnavailable(_)),
            "HTTP {status}: expected GateUnavailable, got {verdict:?}"
        );
    }
    let timed_out = HttpSecurityGate::with_transport(
        "http://gate.test/v1/gate",
        FakeTransport::failing("operation timed out"),
    )
    .check(&check())
    .await;
    assert!(
        matches!(timed_out, GateVerdict::GateUnavailable(_)),
        "timeout must be GateUnavailable, got {timed_out:?}"
    );
    assert!(
        format!("{timed_out:?}").contains("unreachable"),
        "the block must still name its direction: {timed_out:?}"
    );
}

#[tokio::test]
async fn only_an_explicit_hitl_required_decision_maps_to_hitl_required() {
    assert_eq!(
        verdict_from(200, r#"{"decision":"hitl_required","reason":"ask"}"#).await,
        GateVerdict::HitlRequired("ask".to_string())
    );
    for (label, verdict) in [
        ("unknown decision", verdict_from(200, r#"{"decision":"maybe"}"#).await),
        ("missing decision", verdict_from(200, "{}").await),
        ("unparseable", verdict_from(200, "<html/>").await),
        ("http 500", verdict_from(500, "{}").await),
        ("http 401", verdict_from(401, "{}").await),
        ("http 403", verdict_from(403, "{}").await),
        ("transport", unreachable_verdict("connection refused")),
    ] {
        assert!(
            !matches!(verdict, GateVerdict::HitlRequired(_)),
            "{label}: must not be HitlRequired, got {verdict:?}"
        );
    }
}

#[tokio::test]
async fn the_door_keepers_decisions_map_onto_the_local_verdicts() {
    assert_eq!(
        verdict_from(200, r#"{"decision":"pass"}"#).await,
        GateVerdict::Pass
    );
    assert_eq!(
        verdict_from(200, r#"{"decision":"reject","reason":"policy"}"#).await,
        GateVerdict::Reject("policy".to_string())
    );
    assert_eq!(
        verdict_from(200, r#"{"decision":"hitl_required","reason":"ask"}"#).await,
        GateVerdict::HitlRequired("ask".to_string())
    );
    // The mirror: a decision Anaphase cannot itself produce must still arrive.
    assert_eq!(
        verdict_from(200, r#"{"decision":"hard_override"}"#).await,
        GateVerdict::HardOverride
    );
}

/// 2026-12-19: Tuck's fail-closed gate=none response (`decision=reject`, `observe_only=false`)
/// must arrive as a non-permitting verdict — never `Observed` (which permits).
#[tokio::test]
async fn empty_gate_rejection_is_not_observed() {
    let body = r#"{"decision":"reject","effect":"None","observe_only":false,"reason":"gate=none — 未装配任何准入表；fail-closed 拒绝"}"#;
    let verdict = verdict_from(200, body).await;
    assert!(matches!(verdict, GateVerdict::Reject(_)), "got {verdict:?}");
    assert!(!verdict.permits(), "gate=none must not permit: {verdict:?}");
}

/// Non-vacuity: the decision must be about **this** call, so the tool name and the job
/// id have to be on the wire, and the configured URL must be the one used. A gate
/// consulted with an empty body would still "return Pass" against any mock.
#[tokio::test]
async fn the_check_is_what_gets_sent() {
    let (t, sent) = FakeTransport::replying(200, r#"{"decision":"pass"}"#);
    let gate = HttpSecurityGate::with_transport("http://flowmodus.test/api/security/gate", t);
    assert_eq!(gate.check(&check()).await, GateVerdict::Pass);

    let sent = sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "the gate must be consulted exactly once");
    assert_eq!(sent[0].0, "http://flowmodus.test/api/security/gate");
    let body: serde_json::Value = serde_json::from_str(&sent[0].1).expect("sent body is JSON");
    assert_eq!(body["tool"], "danger_tool");
    assert_eq!(body["job_id"], "job-1");
    assert_eq!(sent[0].2, None, "no token configured means no Authorization header");
}

/// SD-01 step 1 (B variant): a configured token travels as a bearer credential;
/// an unset or blank token sends nothing, so an old door-keeper is unaffected.
#[tokio::test]
async fn configured_token_is_sent_as_bearer_and_absent_token_sends_nothing() {
    let fake = "fake-gate-token-not-a-secret";
    let (t, sent) = FakeTransport::replying(200, r#"{"decision":"pass"}"#);
    let authed = HttpSecurityGate::with_transport_and_token(
        "http://gate.test/v1/security/gate",
        t,
        Some(fake.to_string()),
    );
    assert_eq!(authed.check(&check()).await, GateVerdict::Pass);
    let sent = sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].2.as_deref(), Some(fake));
    assert_eq!(bearer_header_value(fake), format!("Bearer {fake}"));

    for blank in [None, Some(String::new()), Some("   ".to_string())] {
        let (t, sent) = FakeTransport::replying(200, r#"{"decision":"pass"}"#);
        let gate = HttpSecurityGate::with_transport_and_token(
            "http://gate.test/v1/security/gate",
            t,
            blank,
        );
        assert_eq!(gate.check(&check()).await, GateVerdict::Pass);
        assert_eq!(
            sent.lock().unwrap()[0].2,
            None,
            "blank/unset token must not send an Authorization header"
        );
    }
}

/// The credential never appears in Debug output.
#[test]
fn debug_output_redacts_the_token() {
    let fake = "fake-token-must-not-leak-in-debug";
    let (t, _) = FakeTransport::replying(200, r#"{"decision":"pass"}"#);
    let gate = HttpSecurityGate::with_transport_and_token(
        "http://gate.test/v1/security/gate",
        t,
        Some(fake.to_string()),
    );
    let debug = format!("{gate:?}");
    assert!(!debug.contains(fake), "token leaked into Debug: {debug}");
    assert!(debug.contains("REDACTED"), "Debug should say the credential is redacted: {debug}");

    let real_ctor = HttpSecurityGate::with_token(
        "http://gate.test/v1/security/gate",
        Duration::from_millis(50),
        Some(fake.to_string()),
    );
    assert!(!format!("{real_ctor:?}").contains(fake));
}

/// A credential that cannot be an HTTP header value fails closed before any
/// transport call, and the error text never echoes it.
#[tokio::test]
async fn invalid_header_credential_fails_closed_without_echoing_it() {
    let (t, sent) = FakeTransport::replying(200, r#"{"decision":"pass"}"#);
    let gate = HttpSecurityGate::with_transport_and_token(
        "http://gate.test/v1/security/gate",
        t,
        Some("fake-token-with\r\ninjected-header".to_string()),
    );
    let verdict = gate.check(&check()).await;
    assert!(
        matches!(verdict, GateVerdict::GateUnavailable(_)),
        "invalid credential header must fail closed, got {verdict:?}"
    );
    assert!(
        !format!("{verdict:?}").contains("injected-header"),
        "verdict must not echo the credential: {verdict:?}"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "an invalid credential must not reach the transport"
    );
}

/// Error reasons from 401/403 bodies are bounded and fall back when absent.
#[test]
fn auth_error_reasons_are_bounded_and_fall_back() {
    assert_eq!(error_reason(401, ""), "security gate returned HTTP 401");
    assert_eq!(
        error_reason(403, r#"{"error":{"type":"insufficient_scope"}}"#),
        "security gate returned HTTP 403"
    );
    let huge = format!(r#"{{"error":{{"message":"{}"}}}}"#, "x".repeat(1000));
    let reason = error_reason(401, &huge);
    assert_eq!(reason.chars().count(), MAX_ERROR_REASON_CHARS + 1);
    assert!(reason.ends_with('…'));
}

/// A blocking verdict must say *why*. `reqwest`'s top-level message names neither the
/// timeout nor the refused connection, so the cause chain is flattened in.
#[test]
fn a_blocking_reason_carries_its_cause_chain() {
    let inner = std::io::Error::new(std::io::ErrorKind::TimedOut, "operation timed out");
    let outer = std::io::Error::new(std::io::ErrorKind::Other, inner);
    let text = describe(&outer);
    assert!(
        text.contains("operation timed out"),
        "cause chain lost: {text}"
    );
}

/// The one **real** transport test: a gate that is configured but has nobody listening
/// must block, and must say that is why. No mock is involved, so a mock that misbehaves
/// cannot make this pass for the wrong reason.
#[tokio::test]
async fn an_unreachable_gate_does_not_permit() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/gate", listener.local_addr().unwrap());
    drop(listener);
    let gate = HttpSecurityGate::new(&url, Duration::from_secs(2));
    let verdict = gate.check(&check()).await;
    assert!(
        !verdict.permits(),
        "no door-keeper must never read as approval: {verdict:?}"
    );
    assert!(
        format!("{verdict:?}").contains("unreachable"),
        "the block must name its direction: {verdict:?}"
    );
}

#[test]
fn default_gate_timeout_is_bounded() {
    assert!(DEFAULT_GATE_TIMEOUT <= Duration::from_secs(2));
}

mod gate_url_tests {
    use super::gate_url;

    #[test]
    fn derives_the_decision_path_from_the_tuck_endpoint() {
        // 一个真端点的**路径**是部署事实 ⇒ 由 Tuck 的地址派生，不另立字段。
        assert_eq!(
            gate_url(Some("http://127.0.0.1:60052"), None).as_deref(),
            Some("http://127.0.0.1:60052/v1/security/gate")
        );
        // 尾斜杠不能让路径拼成 `//v1/...`（一个字符的差别能让门看起来"连不上"）
        assert_eq!(
            gate_url(Some("http://127.0.0.1:60052/"), None).as_deref(),
            Some("http://127.0.0.1:60052/v1/security/gate")
        );
    }

    #[test]
    fn an_explicit_url_wins_over_the_derived_one() {
        assert_eq!(
            gate_url(Some("http://tuck:60052"), Some("http://gate.example/decide")).as_deref(),
            Some("http://gate.example/decide")
        );
    }

    #[test]
    fn no_tuck_endpoint_means_no_gate_at_all() {
        // ★ 关键区分：`None` = **没装门**，而不是"装了一道全都放行的门"。
        //   （后者的缺席看不见，比 `None` 更糟 —— 本模块头注写的正是这件事。）
        assert_eq!(gate_url(None, None), None);
        assert_eq!(gate_url(Some("   "), Some("")), None);
    }
}

