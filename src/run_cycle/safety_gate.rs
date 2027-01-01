//! The safety gate: HITL approval and the safety audit, in one place.
//!
//! **Pure move (ADR-0042).** Both call sites lived in the `Execution` arm — one
//! in the legacy string path, one in `execute_structured` — about 350 lines
//! apart.
//!
//! K-033 (resolved 2026-12-29): the two paths used to answer an audit `Err`
//! oppositely. They now both fail closed, and the `OnAuditError` policy parameter
//! that made the direction a caller choice has been removed.

use super::TransitionCondition;
use crate::adapters::SafetyAdapter;
use crate::hitl::HITLApprover;
use tracing::warn;

/// The gate's verdict for one action.
///
/// Not `Copy`: `TransitionCondition` carries `Clone` only, and it is the thing a
/// refusal hands back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ToolGateOutcome {
    /// Both checks cleared. The caller may run the tool.
    Cleared,
    /// Do not run the tool, and report this transition.
    Refused(TransitionCondition),
}

/// Detailed admission result used by the kernel runtime so HITL's four-value
/// closed set, the audit outcome, and the named refusal reason all reach the
/// single session journal instead of collapsing into one boolean.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateAdmission {
    pub cleared: bool,
    pub high_risk: bool,
    pub hitl_outcome: crate::hitl::ApprovalOutcome,
    pub audit: Option<Result<bool, String>>,
    pub refusal_reason: Option<String>,
}

impl GateAdmission {
    pub fn hitl_label(&self) -> &'static str {
        match self.hitl_outcome {
            crate::hitl::ApprovalOutcome::AllowedOnce => "allowed_once",
            crate::hitl::ApprovalOutcome::Rejected => "rejected",
            crate::hitl::ApprovalOutcome::Cancelled => "cancelled",
            crate::hitl::ApprovalOutcome::Unavailable => "unavailable",
        }
    }

    pub fn audit_label(&self) -> Option<String> {
        match &self.audit {
            None => None,
            Some(Ok(true)) => Some("allow".to_string()),
            Some(Ok(false)) => Some("reject".to_string()),
            Some(Err(e)) => Some(format!("unavailable: {e}")),
        }
    }
}

/// HITL approval, then the safety audit.
///
/// HITL blocking — including its `Err` — is `Failure` at **both** sites, so it is
/// not a parameter. An audit which cannot run is also `Failure` (K-033 resolved);
/// there is no policy switch that can turn it into a success.
///
/// Each refusal names its cause in the log; the `Refused` payload carries only
/// the state-machine condition (P13).
pub(super) async fn admit(
    hitl: &HITLApprover,
    safety: &dyn SafetyAdapter,
    tool: &str,
    actions: &[String],
) -> ToolGateOutcome {
    let detail = admit_detailed(hitl, safety, tool, actions).await;
    if detail.cleared {
        ToolGateOutcome::Cleared
    } else {
        ToolGateOutcome::Refused(TransitionCondition::Failure)
    }
}

/// One shared admission path for legacy `run_cycle` and the kernel runtime.
pub async fn admit_detailed(
    hitl: &HITLApprover,
    safety: &dyn SafetyAdapter,
    tool: &str,
    actions: &[String],
) -> GateAdmission {
    let args = actions.first().map(String::as_str).unwrap_or("");
    let high_risk = HITLApprover::is_high_risk(tool) || HITLApprover::is_high_risk_call(tool, args);
    match hitl.check_approval(tool, actions) {
        /* THE FOUR ANSWERS KEEP FOUR NAMES (Cellrix:ADR-0048 §226) — in the LOG and
         * in GateAdmission so the kernel journal can carry the named outcome. */
        crate::hitl::ApprovalOutcome::AllowedOnce => {}
        crate::hitl::ApprovalOutcome::Rejected => {
            warn!("[SafetyGate] HITL rejected {tool:?} (hitl-rejected: a human refused)");
            return GateAdmission { cleared: false, high_risk, hitl_outcome: crate::hitl::ApprovalOutcome::Rejected, audit: None, refusal_reason: Some("hitl_rejected: a human refused".to_string()) };
        }
        crate::hitl::ApprovalOutcome::Cancelled => {
            warn!("[SafetyGate] HITL cancelled {tool:?} (hitl-cancelled: withdrawn mid-question)");
            return GateAdmission { cleared: false, high_risk, hitl_outcome: crate::hitl::ApprovalOutcome::Cancelled, audit: None, refusal_reason: Some("hitl_cancelled: withdrawn mid-question".to_string()) };
        }
        crate::hitl::ApprovalOutcome::Unavailable => {
            warn!("[SafetyGate] HITL unavailable for {tool:?}, blocked (fail-closed) (hitl-unavailable: no channel could answer)");
            return GateAdmission { cleared: false, high_risk, hitl_outcome: crate::hitl::ApprovalOutcome::Unavailable, audit: None, refusal_reason: Some("hitl_unavailable: no channel could answer".to_string()) };
        }
    }
    match safety.audit("execute", tool).await {
        Ok(true) => GateAdmission { cleared: true, high_risk, hitl_outcome: crate::hitl::ApprovalOutcome::AllowedOnce, audit: Some(Ok(true)), refusal_reason: None },
        Ok(false) => {
            warn!("[SafetyGate] Safety audit rejected {tool:?}");
            GateAdmission { cleared: false, high_risk, hitl_outcome: crate::hitl::ApprovalOutcome::AllowedOnce, audit: Some(Ok(false)), refusal_reason: Some("audit_rejected: safety audit rejected".to_string()) }
        }
        Err(e) => {
            warn!("[SafetyGate] Safety audit unavailable for {tool:?}, blocked (fail-closed): {e}");
            GateAdmission { cleared: false, high_risk, hitl_outcome: crate::hitl::ApprovalOutcome::AllowedOnce, audit: Some(Err(e.clone())), refusal_reason: Some(format!("audit_unavailable: {e}")) }
        }
    }
}

/// R2-C2 Foundation admission: HITL only.
///
/// The Tuck `/v1/security/gate` call is the single policy/audit gate after
/// this step; no local `SafetyAdapter` is consulted. HITL keeps its four-value
/// closed set and fail-closed direction. `audit` stays `None`: Foundation
/// records the named `moved_to_tuck_gate` outcome instead of faking allow.
pub async fn admit_hitl_only(
    hitl: &HITLApprover,
    tool: &str,
    actions: &[String],
) -> GateAdmission {
    let args = actions.first().map(String::as_str).unwrap_or("");
    let high_risk = HITLApprover::is_high_risk(tool) || HITLApprover::is_high_risk_call(tool, args);
    match hitl.check_approval(tool, actions) {
        crate::hitl::ApprovalOutcome::AllowedOnce => GateAdmission {
            cleared: true,
            high_risk,
            hitl_outcome: crate::hitl::ApprovalOutcome::AllowedOnce,
            audit: None,
            refusal_reason: None,
        },
        crate::hitl::ApprovalOutcome::Rejected => {
            warn!("[SafetyGate] HITL rejected {tool:?} (hitl-rejected: a human refused)");
            GateAdmission {
                cleared: false,
                high_risk,
                hitl_outcome: crate::hitl::ApprovalOutcome::Rejected,
                audit: None,
                refusal_reason: Some("hitl_rejected: a human refused".to_string()),
            }
        }
        crate::hitl::ApprovalOutcome::Cancelled => {
            warn!("[SafetyGate] HITL cancelled {tool:?} (hitl-cancelled: withdrawn mid-question)");
            GateAdmission {
                cleared: false,
                high_risk,
                hitl_outcome: crate::hitl::ApprovalOutcome::Cancelled,
                audit: None,
                refusal_reason: Some("hitl_cancelled: withdrawn mid-question".to_string()),
            }
        }
        crate::hitl::ApprovalOutcome::Unavailable => {
            warn!("[SafetyGate] HITL unavailable for {tool:?}, blocked (fail-closed) (hitl-unavailable: no channel could answer)");
            GateAdmission {
                cleared: false,
                high_risk,
                hitl_outcome: crate::hitl::ApprovalOutcome::Unavailable,
                audit: None,
                refusal_reason: Some("hitl_unavailable: no channel could answer".to_string()),
            }
        }
    }
}
