//! Action port: the runtime's only path to "doing". The real implementation
//! is a thin contract wrapper over the existing Tentacle gRPC adapter; tests
//! use the same adapter against a local mock gRPC server (never a live one).

use crate::adapters::tentacle::GrpcTentacleAdapter;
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
    ) -> Result<ActionResponse, String>;
}

pub struct TentacleAction {
    inner: Arc<GrpcTentacleAdapter>,
}

impl TentacleAction {
    pub fn new(adapter: GrpcTentacleAdapter) -> Self {
        Self { inner: Arc::new(adapter) }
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
    ) -> Result<ActionResponse, String> {
        let labels: HashMap<String, String> = identity_labels.into_iter().collect();
        let resp = self.inner
            .execute_tool_with_labels(tool, params, trace_id, labels, seen_entropy_bloom)
            .await?;
        Ok(ActionResponse {
            ok: resp.ok,
            data: resp.data,
            error: resp.error,
            duration_ms: resp.duration_ms,
        })
    }
}