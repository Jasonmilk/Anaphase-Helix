//! Optional control chain for the Foundation runtime main path. Nothing here
//! replaces the adapters: routing is the existing FlowModus resolver, HITL is
//! the existing `safety_gate` control, and the Tuck gate is the existing
//! `SecurityGate` contract and the single policy/audit gate (R2-C2). The chain
//! only lets the runtime call them at the right points and journal what they
//! answered.
use crate::hitl::HITLApprover;
use crate::kernel::RouteObservation;
use crate::security::SecurityGate;
use async_trait::async_trait;
use std::sync::Arc;

/// Model routing port. The production implementation calls
/// `model_routing::resolve_turn_route` and pins the resulting `RouteSlot`.
#[async_trait]
pub trait RoutePort: Send + Sync {
    async fn resolve(&self, input: &str, period_id: &str) -> RouteObservation;
}

/// Control checks applied to every planned tool step before Tentacle runs it.
pub struct ControlChain {
    pub route: Option<Arc<dyn RoutePort>>,
    pub hitl: HITLApprover,
    /// Single Tuck policy/audit gate. `None` = no gate installed; C2
    /// Foundation blocks every tool (no local safety-audit fallback).
    pub gate: Option<Arc<dyn SecurityGate>>,
    /// Admission scope sent to Tuck `/v1/security/gate` (same source as the
    /// pipeline's `PipelineConfig.caller_scope`: the package name).
    pub scope: String,
    /// Bounded multi-round planning; equal to the configured `cycle_cap`.
    pub max_rounds: usize,
}
