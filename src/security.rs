//! Security gate wiring point (ADR-0008, candidate D'-2).
//!
//! Anaphase defines its own gate contract here and stays decoupled from any
//! concrete security implementation (Tuck included). A gate adapter lives in
//! the deployment/test layer — mirroring Tuck's own rule that transport is
//! handled by an adapter outside the core.
//!
//! Three-gate model (per Tuck P6-T3 / Anaphase hitl.rs):
//!   1. tool audit (registry gate)
//!   2. HITL (execution gate)
//!   3. Tuck (edge physical gate)  <-- this module's wiring point
//!
//! `None` gate = legacy behavior; the pipeline runs exactly as before
//! (110-test baseline untouched). Pass / HardOverride proceed; Observed proceeds
//! on the gate's explicit `observe_only`; Reject / HitlRequired block the call.
//! Identity-layer refusals (`AuthFailure`: 401/403) and infrastructure/protocol
//! failures (`GateUnavailable`: 5xx, timeout, unparseable) block as well, and stay
//! separate from `HitlRequired` so that "ask a human" only ever means an explicit
//! `hitl_required` decision (SD-01 contract, 2026-12-30).
//!
//! # ⚠️ MEASURED 2026-09-20: no gate is installed anywhere on the production path
//!
//! `with_security_gate` is called **only from `tests/`**; `PipelineConfig` defaults the
//! field to `None`; `src/main.rs` never calls the setter; and `tuck-core` is a
//! **dev-only** dependency. So in production **every tool call executes ungated**.
//!
//! "`None` = legacy behavior" is accurate but reads as benign. It means **there is no
//! door**, not "the old door still works" — a distinction this project keeps having to
//! relearn (a declaration standing in for a check).
//!
//! **Do not paper over this with `PermissiveGate`.** It permits everything, so the
//! pipeline would *look* gated while nothing is checked — worse than `None`, because the
//! absence would stop being visible.
//!
//! Installing a real gate needs a door-keeper surface. Measured: Tuck serves the gate as
//! a **library API** (`TuckSecurityGate::process` → `SecurityGateResponse`), and its
//! gateway exposes **no route** for a gate decision (`tuck-gateway` routes
//! `/v1/chat/completions` only). So an adapter needs either a Tuck-side endpoint or a
//! deployment-layer binary that links both — cross-organ work, tracked in the ledger.
//!
//! # ✅ UPDATED 2026-10-09: the door-keeper surface now exists (Tuck side)
//!
//! The paragraph above is kept as written (it was true on 2026-09-20, and a correction
//! here is a **new record, not a rewrite** — the same rule this project applies to
//! ledgers). What changed: **Tuck now serves the gate over HTTP.**
//!
//! * `POST /v1/security/gate` (Tuck `crates/tuck-gateway/src/lib.rs`, K16 M1a) —
//!   request/response shapes chosen to **mirror this module's contract exactly**
//!   (`GateCheck` / `GateResponse{decision, reason}`), so no mapping table is needed.
//! * It **obeys the rule above**: on the Tuck side the handler reports **`gate=none`
//!   when no admission table is installed** (Tuck's I7, `pipeline/mod.rs:171`). It does
//!   **not** paper over absence — so it is the opposite of the `PermissiveGate` failure
//!   mode this comment warns about.
//! * It lands **one audit row per verdict** on the Tuck side (K16 M1b-2b), using the
//!   same vocabulary it returns over HTTP (one name, one thing).
//!
//! ⇒ So the remaining work is **no longer cross-organ**: it is this repo's side only —
//! an adapter that POSTs `GateCheck` to that route, plus the wiring in `main.rs`
//! (**still observe mode first**: install the door, change no behavior, and only then
//! decide about flipping it to enforcing). Tracked as K16 M2.

use async_trait::async_trait;
use std::fmt;

/// One gate check for one tool call.
///
/// Carries only facts; the gate implementation decides policy. `job_id` +
/// `index` reproduce the deterministic trace id `{job_id}#{index}`
/// (ADR-0003) so gate decisions are replayable per call.
#[derive(Debug, Clone, serde::Serialize)]
pub struct GateCheck {
    pub job_id: String,
    pub index: u32,
    /// 调用方 scope（准入表的匹配维度，2026-12-03）。空串 = 不声明 ⇒ 门按自己的
    /// `default_action` 判（**严格**，不静默放行）。取值见 `PipelineConfig::caller_scope`。
    #[serde(default)]
    pub scope: String,
    pub tool: String,
    pub args_json: String,
    /// Caller-identity labels forwarded for audit (ADR-0004). Full facts —
    /// the gate implementation decides which label it needs.
    pub identity_labels: std::collections::BTreeMap<String, String>,
}

/// Which identity-layer refusal a security gate reported.
///
/// Both kinds block; they are kept apart because they call for different
/// responses: `Unauthenticated` means the credential is absent or unknown
/// (fix the caller's credential), `InsufficientScope` means the caller is known
/// but does not hold the scope it asked for (fix the grant or the request).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateAuthFailureKind {
    /// 401 — no credential, or the credential could not be verified.
    Unauthenticated,
    /// 403 — authenticated, but the principal does not hold the requested scope.
    InsufficientScope,
}

/// Decision returned by a security gate.
#[derive(Debug, Clone, PartialEq)]
pub enum GateVerdict {
    /// Proceed with execution.
    Pass,
    /// Block execution (policy rejection). Carries the reason.
    Reject(String),
    /// Block execution; escalate to the HITL gate. Carries the reason.
    HitlRequired(String),
    /// Observed: the gate returned a verdict, but it is in observe mode —
    /// the decision is **recorded, not enforced** (ADR-0005 H-6). Proceeds.
    Observed(String),
    /// Emergency pass. Proceeds on the same execution path as Pass.
    ///
    /// **This line used to say "(audited)". That was a self-certification with no check
    /// behind it** (corrected 2026-09-20). Anaphase produces no `HardOverride` at all —
    /// this variant is the mirror of the door-keeper's `GateDecision::HardOverride`, and
    /// the audit evidence lives on the far side of that contract
    /// (`SecurityGateResponse.audit_entry_id`). A label is an index; the criterion is the
    /// gate. With no gate installed, nothing here is audited by anything.
    HardOverride,
    /// Block execution: the gate refused at the identity layer (HTTP 401/403).
    /// Never produced by observe mode and never folded into `HitlRequired`.
    AuthFailure {
        kind: GateAuthFailureKind,
        reason: String,
    },
    /// Block execution: the gate could not deliver a usable verdict — 5xx/other
    /// non-2xx status, transport error, timeout, unparseable body, unknown decision.
    /// Fail-closed, and distinct from `HitlRequired`: this is an infrastructure or
    /// protocol failure, not a request for a human decision.
    GateUnavailable(String),
}

impl GateVerdict {
    /// Whether the call may proceed.
    pub fn permits(&self) -> bool {
        matches!(self, Self::Pass | Self::HardOverride | Self::Observed(_))
    }

    /// R2-C2 sole-gate permit (Foundation only): only an explicit `Pass`
    /// (Tuck `decision=pass` with `observe_only=false`) may execute a tool.
    /// Legacy `permits()` keeps its existing semantics for non-Foundation
    /// callers. `Observed`, `HardOverride`, `HitlRequired`, `Reject`,
    /// `AuthFailure` and `GateUnavailable` all refuse here.
    pub fn permits_as_sole_gate(&self) -> bool {
        matches!(self, Self::Pass)
    }

    /// Named refusal for the C2 sole-gate path (`None` only for `Pass`).
    /// Tuck `Reject` keeps its full rule/reason text (never a bare boolean).
    pub fn blocked_reason_as_sole_gate(&self) -> Option<String> {
        match self {
            Self::Pass => None,
            Self::Observed(reason) => Some(format!("gate_observed_not_enforcement: {reason}")),
            Self::HardOverride => Some("gate_hard_override_not_permitted".to_string()),
            other => Some(other.blocked_reason()),
        }
    }

    /// Stable short label for journal evidence (no policy decision is lost).
    pub fn label(&self) -> String {
        match self {
            Self::Pass => "pass".into(),
            Self::Reject(_) => "reject".into(),
            Self::HitlRequired(_) => "hitl_required".into(),
            Self::Observed(_) => "observed".into(),
            Self::HardOverride => "hard_override".into(),
            Self::AuthFailure { kind, .. } => match kind {
                GateAuthFailureKind::Unauthenticated => "auth_failed:unauthenticated".into(),
                GateAuthFailureKind::InsufficientScope => "auth_failed:insufficient_scope".into(),
            },
            Self::GateUnavailable(_) => "gate_unavailable".into(),
        }
    }

    /// The one shared SD-01 blocked-reason vocabulary: 401, 403, 503 and
    /// policy refusals stay distinct and are never collapsed into one error.
    pub fn blocked_reason(&self) -> String {
        match self {
            Self::Reject(reason) => format!("gate_reject: {reason}"),
            Self::HitlRequired(reason) => format!("gate_hitl_required: {reason}"),
            Self::AuthFailure { kind, reason } => match kind {
                GateAuthFailureKind::Unauthenticated => format!("gate_auth_failed: {reason}"),
                GateAuthFailureKind::InsufficientScope => format!("gate_insufficient_scope: {reason}"),
            },
            Self::GateUnavailable(reason) => format!("gate_unavailable: {reason}"),
            Self::Pass | Self::HardOverride | Self::Observed(_) => "blocked by security gate".into(),
        }
    }
}

/// Security gate contract — implemented by the deployment/test layer.
#[async_trait]
pub trait SecurityGate: Send + Sync {
    /// Check one call before execution.
    async fn check(&self, check: &GateCheck) -> GateVerdict;
}

impl fmt::Debug for dyn SecurityGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecurityGate(_)")
    }
}

/// A gate that permits everything.
///
/// Used by callers who want the wiring exercised without policy
/// (e.g. legacy behavior expressed explicitly). The pipeline's `None`
/// option remains the zero-cost default.
#[derive(Debug, Clone, Default)]
pub struct PermissiveGate;

#[async_trait]
impl SecurityGate for PermissiveGate {
    async fn check(&self, _check: &GateCheck) -> GateVerdict {
        GateVerdict::Pass
    }
}

/* THE DECLARATION WAS DELETED (Cellrix:ADR-0048 §212): the string it returned said "every tool call
 * executes UNGATED", and that is FALSE — measured, pipeline/mod.rs:198-212 blocks high-risk
 * calls when the gate is None ("absence is not approval (B7)") and writes a `blocked` ledger
 * record. Worse, the absence was ALREADY declared PER CALL by `gate_presence()`
 * (pipeline/mod.rs:173, I7 §13.3), so this was a THIRD host for one fact — and it had no
 * consumer. A false statement with zero consumers is the worst combination available:
 * 2 true states collapsed into 1 observation (H = 0.8595, I = 0.0000 bits).
 * The treatment had become the case. */

#[cfg(test)]
mod tests {
    #[test]
    fn hard_override_is_not_folded_into_pass_at_the_verdict_level() {
        /* §211 measured: `permits()` maps 4 verdicts to 2 values (I = 1.0000 of H = 2.0000, 50%
         * lost), so an EMERGENCY override is indistinguishable from an ordinary pass. The outlet
         * must exist at least as a label, so a caller can write it to the ledger. */
        assert!(GateVerdict::Pass.permits() && GateVerdict::HardOverride.permits());
        assert_ne!(format!("{:?}", GateVerdict::Pass), format!("{:?}", GateVerdict::HardOverride),
            "the two permitting verdicts must be distinguishable by name");
    }

    use super::*;

    #[tokio::test]
    async fn permissive_gate_permits() {
        let gate = PermissiveGate;
        let check = GateCheck {
            job_id: "job-1".to_string(),
            index: 0,
            tool: "numbers".to_string(),
            args_json: "{}".to_string(),
            scope: String::new(),
            identity_labels: std::collections::BTreeMap::new(),
        };
        assert_eq!(gate.check(&check).await, GateVerdict::Pass);
    }

    #[test]
    fn verdict_permission_semantics() {
        assert!(GateVerdict::Pass.permits());
        assert!(GateVerdict::HardOverride.permits());
        assert!(!GateVerdict::Reject("no".into()).permits());
        assert!(!GateVerdict::HitlRequired("ask".into()).permits());
        assert!(!GateVerdict::AuthFailure {
            kind: GateAuthFailureKind::Unauthenticated,
            reason: "HTTP 401".into(),
        }
        .permits());
        assert!(!GateVerdict::AuthFailure {
            kind: GateAuthFailureKind::InsufficientScope,
            reason: "HTTP 403".into(),
        }
        .permits());
        assert!(!GateVerdict::GateUnavailable("unreachable".into()).permits());
    }

    #[test]
    fn identity_refusals_stay_distinct_from_reject_and_hitl() {
        let unauthenticated = GateVerdict::AuthFailure {
            kind: GateAuthFailureKind::Unauthenticated,
            reason: "missing".into(),
        };
        let insufficient = GateVerdict::AuthFailure {
            kind: GateAuthFailureKind::InsufficientScope,
            reason: "missing".into(),
        };
        assert_ne!(unauthenticated, insufficient, "the two kinds must not collapse");
        assert_ne!(unauthenticated, GateVerdict::HitlRequired("missing".into()));
        assert_ne!(insufficient, GateVerdict::Reject("missing".into()));
        assert_ne!(
            GateVerdict::GateUnavailable("missing".into()),
            GateVerdict::HitlRequired("missing".into())
        );
    }
}
