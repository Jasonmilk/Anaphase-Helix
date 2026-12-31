//! Action port: the runtime's only path to "doing". The real implementation
//! is a thin contract wrapper over the existing Tentacle gRPC adapter; tests
//! use the same adapter against a local mock gRPC server (never a live one).

use crate::adapters::tentacle::{ApprovalHandle, GrpcTentacleAdapter, TentacleExecutionError};
use async_trait::async_trait;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionResponse {
    pub ok: bool,
    pub data: String,
    pub error: String,
    pub duration_ms: u64,
}

#[async_trait]
pub trait ActionPort: Send + Sync {
    async fn execute(
        &self,
        tool: &str,
        params: &str,
        trace_id: &str,
        identity_labels: BTreeMap<String, String>,
        seen_entropy_bloom: String,
    ) -> Result<ActionResponse, TentacleExecutionError>;

    /// Explicit continuation for one previously pending approval invocation.
    /// Default fails closed; only the Tentacle adapter may attach a handle.
    async fn execute_with_approval(
        &self,
        _tool: &str,
        _params: &str,
        _trace_id: &str,
        _identity_labels: BTreeMap<String, String>,
        _seen_entropy_bloom: String,
        _approval_handle: &ApprovalHandle,
    ) -> Result<ActionResponse, TentacleExecutionError> {
        Err(TentacleExecutionError::ApprovalProtocolError { detail: "approval_resume_not_supported".to_string() })
    }
}

pub struct TentacleAction {
    inner: Arc<GrpcTentacleAdapter>,
}

impl TentacleAction {
    pub fn new(adapter: GrpcTentacleAdapter) -> Self {
        Self { inner: Arc::new(adapter) }
    }

    fn map_response(resp: crate::tentacle_api::ExecuteToolResponse) -> ActionResponse {
        ActionResponse { ok: resp.ok, data: resp.data, error: resp.error, duration_ms: resp.duration_ms }
    }
}

#[async_trait]
impl ActionPort for TentacleAction {
    async fn execute(
        &self,
        tool: &str,
        params: &str,
        trace_id: &str,
        identity_labels: BTreeMap<String, String>,
        seen_entropy_bloom: String,
    ) -> Result<ActionResponse, TentacleExecutionError> {
        let labels: HashMap<String, String> = identity_labels.into_iter().collect();
        let resp = self.inner.execute_tool_classified(tool, params, trace_id, labels, seen_entropy_bloom, None).await?;
        Ok(Self::map_response(resp))
    }

    async fn execute_with_approval(
        &self,
        tool: &str,
        params: &str,
        trace_id: &str,
        identity_labels: BTreeMap<String, String>,
        seen_entropy_bloom: String,
        approval_handle: &ApprovalHandle,
    ) -> Result<ActionResponse, TentacleExecutionError> {
        let labels: HashMap<String, String> = identity_labels.into_iter().collect();
        let resp = self.inner.execute_tool_classified(tool, params, trace_id, labels, seen_entropy_bloom, Some(approval_handle)).await?;
        Ok(Self::map_response(resp))
    }
}
