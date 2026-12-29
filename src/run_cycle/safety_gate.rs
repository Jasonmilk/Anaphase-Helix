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
    match hitl.check_approval(tool, actions) {
        /* THE FOUR ANSWERS KEEP FOUR NAMES (Cellrix:ADR-0048 §226) — in the LOG, because the verdict's
         * payload type cannot carry them yet: `ToolGateOutcome::Refused(TransitionCondition)` holds a
         * state-machine condition, not a reason. So the folding is one layer deeper than the
         * boolean was: the closed set now flows out of the approver, and the next pipe to widen is
         * this payload (a third `ToolGateOutcome` variant carrying a reason). Recorded, not papered. */
        crate::hitl::ApprovalOutcome::AllowedOnce => {}
        crate::hitl::ApprovalOutcome::Rejected => {
            warn!("[SafetyGate] HITL rejected {tool:?} (hitl-rejected: a human refused)");
            return ToolGateOutcome::Refused(TransitionCondition::Failure);
        }
        crate::hitl::ApprovalOutcome::Cancelled => {
            warn!("[SafetyGate] HITL cancelled {tool:?} (hitl-cancelled: withdrawn mid-question)");
            return ToolGateOutcome::Refused(TransitionCondition::Failure);
        }
        crate::hitl::ApprovalOutcome::Unavailable => {
            warn!("[SafetyGate] HITL unavailable for {tool:?}, blocked (fail-closed) (hitl-unavailable: no channel could answer)");
            return ToolGateOutcome::Refused(TransitionCondition::Failure);
        }
    }
    match safety.audit("execute", tool).await {
        Ok(true) => ToolGateOutcome::Cleared,
        Ok(false) => {
            warn!("[SafetyGate] Safety audit rejected {tool:?}");
            ToolGateOutcome::Refused(TransitionCondition::Failure)
        }
        Err(e) => {
            warn!("[SafetyGate] Safety audit unavailable for {tool:?}, blocked (fail-closed): {e}");
            ToolGateOutcome::Refused(TransitionCondition::Failure)
        }
    }
}
