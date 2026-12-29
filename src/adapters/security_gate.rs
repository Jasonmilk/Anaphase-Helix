//! HTTP security-gate adapter — the door the production path was missing.
//!
//! `SecurityGate` is Anaphase's **local** contract (`src/security.rs`), deliberately
//! free of any door-keeper's types (`ADR-0008 D2`). The decision itself is made by the
//! door-keeper and reached over the wire the way every other organ is reached: a
//! configured endpoint plus an adapter. Anaphase（M5 之前）曾携带 `flowmodus_endpoint`（该转发面已退役）
//! / `judge_endpoint` and health-checks them (`src/health.rs`), so the peer side is an
//! endpoint on that existing serve face — not a new surface in another organ.
//!
//! # Fail-closed, and why every error path is spelled out
//!
//! P6: an optional must default to **strict**, not to absent. A gate that cannot be
//! reached has not approved anything. Returning `Pass` on any of these is the same
//! defect H5 fixed for `soft_reflex`: an unavailable check becomes indistinguishable
//! from a passed one. Since SD-01 (2026-12-30) the blocking verdict names *why*
//! instead of folding everything into `HitlRequired`:
//!
//! | failure | verdict |
//! |---|---|
//! | HTTP 401 — no credential / invalid credential | `AuthFailure{Unauthenticated}` |
//! | HTTP 403 — authenticated, scope insufficient | `AuthFailure{InsufficientScope}` |
//! | any other non-2xx (400/404/429/5xx …) | `GateUnavailable` |
//! | transport error / timeout | `GateUnavailable` |
//! | body is not the expected JSON (2xx) | `GateUnavailable` |
//! | decision string not recognised (2xx) | `GateUnavailable` |
//! | the check cannot even be serialised | `GateUnavailable` |
//!
//! `HitlRequired` is reserved for an explicit `hitl_required` decision — asking a
//! human is not the same event as an unreachable gate or a rejected credential.
//! 401/403 are checked before the body is parsed, so an `observe_only: true` field
//! in an error body can never turn an identity refusal into `Observed`.
//!
//! The message names its direction on purpose — a fail-open and a fail-closed branch
//! that both log at `warn!` have the same loudness and opposite meanings, so loudness
//! alone cannot tell a reader which one fired.
//!
//! # Shape: one untestable call, everything else tested
//!
//! The single thing a unit test cannot do for itself is put bytes on a socket, so that
//! and only that sits behind [`GateTransport`]. `check` — serialise, send, map — is then
//! covered end to end with a fake transport, including the success paths, and the
//! uncovered surface is one branch-free `reqwest` call rather than the whole adapter.
//! The mapping itself is pure (`verdict_for` / `unreachable_verdict`).
//!
//! **Open item (2026-09-20, unresolved).** A loopback mock server inside `cargo test`
//! did not work here: the adapter's request timed out against a hand-rolled HTTP/1.1
//! responder on both a tokio task and a blocking `std::thread`, while a separate
//! diagnostic proved `reqwest` itself reaches a tokio listener fine — so the fault is in
//! the mock, not the client. Rather than keep tests that pass for the wrong reason, the
//! transport is exercised for real only in its **failure** direction
//! (`an_unreachable_gate_does_not_permit`); the success direction goes through the fake.
//! Restoring a real success-direction socket test is tracked in the ledger.

use crate::security::{GateAuthFailureKind, GateCheck, GateVerdict, SecurityGate};
use async_trait::async_trait;
use serde::Deserialize;
use std::time::Duration;

/// Env var carrying the optional gate bearer credential (the only source in this step).
pub const GATE_TOKEN_ENV: &str = "ANAPHASE_SECURITY_GATE_TOKEN";

/// Upper bound on the gate-provided error text kept in a verdict reason.
const MAX_ERROR_REASON_CHARS: usize = 256;

/// One gate decision must not outlive the cycle it guards.
pub const DEFAULT_GATE_TIMEOUT: Duration = Duration::from_millis(800);

/// What the door-keeper returns. `reason` is carried for the two blocking decisions.
#[derive(Debug, Deserialize)]
struct GateResponse {
    decision: String,
    #[serde(default)]
    reason: String,
    /// 准入表的原始判定（`Allow` / `Deny`）。缺省空 ⇒ 老门没有这个字段。
    #[serde(default)]
    effect: String,
    /// 观察态标记（2026-12-03 契约增补）。**缺省 false**：老门没说"我在观察"时，
    /// 它的 `reject` 依然要拦 —— 缺省不得把一条拦阻判定静默降级成"只记录"。
    /// 观察是门**显式声明**的（`observe_only: true`）。
    #[serde(default)]
    observe_only: bool,
}

/// Error envelope Tuck returns for 401/403/503 (`{"error":{"type","message"}}`).
/// Only `message` is read, for a human-readable verdict reason; classification is
/// by HTTP status code and never depends on this body.
#[derive(Deserialize)]
struct GateErrorEnvelope {
    error: GateErrorBody,
}

#[derive(Deserialize)]
struct GateErrorBody {
    #[serde(default)]
    message: String,
}

/// A gate that could not be consulted has **not** approved anything.
fn unreachable_verdict(why: &str) -> GateVerdict {
    GateVerdict::GateUnavailable(format!("security gate unreachable: {why}"))
}

/// Best-effort human reason for an identity-layer refusal. Bounded, and never
/// derived from anything the caller sent (the credential is not read here).
fn error_reason(status: u16, body: &str) -> String {
    let message = serde_json::from_str::<GateErrorEnvelope>(body)
        .map(|envelope| envelope.error.message.trim().to_string())
        .unwrap_or_default();
    if message.is_empty() {
        return format!("security gate returned HTTP {status}");
    }
    let mut chars = message.chars();
    let bounded: String = chars.by_ref().take(MAX_ERROR_REASON_CHARS).collect();
    if chars.next().is_some() {
        format!("{bounded}…")
    } else {
        bounded
    }
}

/// Flatten an error and its causes. A bare `reqwest` message ("error sending request
/// for url …") names neither the timeout nor the refused connection, and a blocking
/// decision that cannot say *why* it blocked is not actionable.
fn describe(e: &(dyn std::error::Error + 'static)) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(s) = cur {
        out.push_str(" <- ");
        out.push_str(&s.to_string());
        cur = s.source();
    }
    out
}

/// Map an already-read response onto a verdict. Pure.
///
/// Status comes first: 401/403 are identity-layer refusals and are classified
/// before the body is parsed, so no body content (e.g. a stray `observe_only`)
/// can soften them. `HitlRequired` has exactly one source: a 2xx body whose
/// `decision` is literally `"hitl_required"`.
fn verdict_for(status: u16, body: &str) -> GateVerdict {
    match status {
        401 => {
            return GateVerdict::AuthFailure {
                kind: GateAuthFailureKind::Unauthenticated,
                reason: error_reason(status, body),
            }
        }
        403 => {
            return GateVerdict::AuthFailure {
                kind: GateAuthFailureKind::InsufficientScope,
                reason: error_reason(status, body),
            }
        }
        s if !(200..300).contains(&s) => {
            return GateVerdict::GateUnavailable(format!("security gate returned HTTP {status}"))
        }
        _ => {}
    }
    match serde_json::from_str::<GateResponse>(body) {
        /* 观察态：判定照记、不拦（ADR-0005 H-6）——门会照实说 `reject`，是否真拦看这个字段。
         * 缺省 `false`：老门没说"我在观察"时，它的拦阻判定不得被静默降级。 */
        Ok(r) if r.observe_only => GateVerdict::Observed(format!("{}|{}|{}", r.decision, r.effect, r.reason)),
        Ok(r) => {
            match r.decision.as_str() {
            "pass" => GateVerdict::Pass,
            "reject" => GateVerdict::Reject(r.reason),
            "hitl_required" => GateVerdict::HitlRequired(r.reason),
            // The mirror of the door-keeper's own emergency pass. It reaches the same
            // execution path as `Pass`; the audit evidence lives on the far side of the
            // contract (`SecurityGateResponse.audit_entry_id`), not here.
            "hard_override" => GateVerdict::HardOverride,
            other => GateVerdict::GateUnavailable(format!(
                "security gate returned an unknown decision {other:?}"
            )),
            }
        }
        Err(e) => GateVerdict::GateUnavailable(format!("security gate response is not parseable: {e}")),
    }
}

/// The one thing a unit test cannot do for itself: put bytes on a socket.
#[async_trait]
pub trait GateTransport: Send + Sync + std::fmt::Debug {
    /// Returns `(status, body)`, or a transport failure already flattened to text.
    /// `bearer` is the raw credential (no `Bearer ` prefix); `None` sends no
    /// `Authorization` header. Implementations must never echo it into errors.
    async fn post_json(
        &self,
        url: &str,
        body: String,
        bearer: Option<&str>,
    ) -> Result<(u16, String), String>;
}

/// The `Authorization` header value for a bearer credential.
fn bearer_header_value(token: &str) -> String {
    format!("Bearer {token}")
}

#[derive(Debug)]
struct ReqwestTransport(reqwest::Client);

#[async_trait]
impl GateTransport for ReqwestTransport {
    async fn post_json(
        &self,
        url: &str,
        body: String,
        bearer: Option<&str>,
    ) -> Result<(u16, String), String> {
        let mut request = self
            .0
            .post(url)
            .header("content-type", "application/json");
        if let Some(token) = bearer {
            request = request.header("authorization", bearer_header_value(token));
        }
        let resp = request
            .body(body)
            .send()
            .await
            .map_err(|e| describe(&e))?;
        let status = resp.status().as_u16();
        let text = resp.text().await.map_err(|e| describe(&e))?;
        Ok((status, text))
    }
}

/// The gate's decision path, derived from the **Tuck** deployment fact.
///
/// Why derived rather than a new config field (2026-10-09, K16 M2):
/// `AnaphaseConfig` has **no `Default` and 6+ bare struct literals in `tests/`**, so adding any
/// field would break them all at once (the same shape as adding a proto field — trap #27).
/// And it would be a *second* place naming Tuck. `tuck_endpoint` is already documented as the
/// "audit leg + fail-closed gate" (`config.rs:455`), so this reuses it: **one name, one truth**.
///
/// Precedence: explicit `gate_url` (env, for deployments whose path differs) > derived from
/// `tuck_endpoint`. `None` means **no gate installed** — which is *not* the same as a gate that
/// permits everything (that difference is the whole point; see this module's header).
pub fn gate_url(tuck_endpoint: Option<&str>, gate_url: Option<&str>) -> Option<String> {
    if let Some(u) = gate_url.map(str::trim).filter(|u| !u.is_empty()) {
        return Some(u.to_string());
    }
    let base = tuck_endpoint.map(str::trim).filter(|u| !u.is_empty())?;
    Some(format!("{}/v1/security/gate", base.trim_end_matches('/')))
}

/// Trim and drop an empty credential, so "unset" and "blank" behave identically.
fn normalize_token(raw: Option<String>) -> Option<String> {
    raw.map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
}

/// Asks a door-keeper over HTTP. The URL is the **full** decision endpoint and comes
/// from configuration — the path is a deployment fact, not a constant in this file
/// (DNA principle 11: 0 hardcoding).
///
/// The optional bearer credential is sent as `Authorization: Bearer <token>` when
/// configured and omitted otherwise (an old door-keeper ignores the header either
/// way). `Debug` is hand-written so the credential can never reach a log line.
pub struct HttpSecurityGate {
    url: String,
    bearer: Option<String>,
    transport: Box<dyn GateTransport>,
}

impl std::fmt::Debug for HttpSecurityGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpSecurityGate")
            .field("url", &self.url)
            .field("credential", &self.bearer.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

impl HttpSecurityGate {
    pub fn new(url: &str, timeout: Duration) -> Self {
        Self::with_token(url, timeout, None)
    }

    /// Same as [`new`](Self::new), with an optional bearer credential.
    pub fn with_token(url: &str, timeout: Duration, token: Option<String>) -> Self {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(timeout)
            .build()
            .expect("reqwest client build");
        Self {
            url: url.to_string(),
            bearer: normalize_token(token),
            transport: Box::new(ReqwestTransport(client)),
        }
    }

    /// Test seam: the same `check` with the socket replaced.
    #[cfg(test)]
    fn with_transport(url: &str, transport: Box<dyn GateTransport>) -> Self {
        Self {
            url: url.to_string(),
            bearer: None,
            transport,
        }
    }

    #[cfg(test)]
    fn with_transport_and_token(
        url: &str,
        transport: Box<dyn GateTransport>,
        token: Option<String>,
    ) -> Self {
        Self {
            url: url.to_string(),
            bearer: normalize_token(token),
            transport,
        }
    }
}

#[async_trait]
impl SecurityGate for HttpSecurityGate {
    async fn check(&self, check: &GateCheck) -> GateVerdict {
        let body = match serde_json::to_string(check) {
            Ok(b) => b,
            // Fail-closed even here: a check that cannot be put on the wire has not been
            // approved, and serialisation is the one failure that never reaches the
            // transport's own error path.
            Err(e) => return unreachable_verdict(&format!("cannot serialise the check: {e}")),
        };
        // A credential that cannot be a header value is refused before any socket is
        // touched; the message never echoes the value.
        if let Some(token) = self.bearer.as_deref() {
            if reqwest::header::HeaderValue::from_str(&bearer_header_value(token)).is_err() {
                return unreachable_verdict(
                    "bearer credential is not a valid HTTP header value",
                );
            }
        }
        match self.transport.post_json(&self.url, body, self.bearer.as_deref()).await {
            Ok((status, body)) => verdict_for(status, &body),
            Err(e) => unreachable_verdict(&e),
        }
    }
}

#[cfg(test)]
#[path = "security_gate_tests.rs"]
mod security_gate_tests;

#[cfg(test)]
#[path = "security_gate_observe_tests.rs"]
mod observe_contract_tests;
