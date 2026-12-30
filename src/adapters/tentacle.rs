use async_trait::async_trait;
use std::collections::HashMap;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::service::interceptor::InterceptedService;
use tonic::service::Interceptor;
use tonic::transport::Channel;
use crate::tentacle_api::tentacle_service_client::TentacleServiceClient;
use crate::tentacle_api::{
    ExecuteToolRequest, ExecuteToolResponse, ListManifestsRequest,
};
use super::ToolAdapter;

/// Environment variable carrying the SD-05 per-caller Tentacle credential.
pub const CALLER_KEY_ENV: &str = "ANAPHASE_TENTACLE_CALLER_KEY";
/// Optional protected-file source for the same credential (mode must deny group/other).
pub const CALLER_KEY_FILE_ENV: &str = "ANAPHASE_TENTACLE_CALLER_KEY_FILE";

const MAX_CALLER_KEY_BYTES: usize = 512;
const MAX_KEY_ID_BYTES: usize = 64;
const MAX_KEY_FILE_BYTES: u64 = 4096;

/// Per-caller Tentacle credential in SD-05 format `<key_id>.<secret>`.
///
/// The plaintext is consumed at construction and only the derived Authorization
/// metadata value is retained. `Debug` is redacted and there is no `Display` or
/// accessor, so the credential cannot leak through logs or error formatting.
#[derive(Clone)]
pub struct TentacleCallerCredential {
    authorization: MetadataValue<Ascii>,
}

impl std::fmt::Debug for TentacleCallerCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TentacleCallerCredential(<redacted>)")
    }
}

impl TentacleCallerCredential {
    /// Read the credential from the operator environment or a protected file.
    ///
    /// Setting both sources is an explicit configuration error rather than a
    /// precedence guess. Missing/empty/invalid values all fail closed without
    /// causing an adapter connection attempt.
    pub fn from_env() -> Result<Self, String> {
        let direct = env_source(CALLER_KEY_ENV)?;
        let file = env_source(CALLER_KEY_FILE_ENV)?;
        match (direct, file) {
            (Some(_), Some(_)) => Err(format!(
                "tentacle_caller_key_ambiguous: set only one of {CALLER_KEY_ENV} or {CALLER_KEY_FILE_ENV}"
            )),
            (Some(raw), None) => Self::from_value(&raw),
            (None, Some(path)) => {
                let path = path.trim();
                if path.is_empty() {
                    return Err(Self::missing_message());
                }
                Self::from_file(std::path::Path::new(path))
            }
            (None, None) => Err(Self::missing_message()),
        }
    }

    /// Build a credential from a supplied value (embedding / tests).
    pub fn from_value(raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Err(Self::missing_message());
        }
        if raw.len() > MAX_CALLER_KEY_BYTES
            || raw.bytes().any(|b| !(0x21..=0x7e).contains(&b))
        {
            return Err(Self::invalid_message());
        }
        let Some((key_id, secret)) = raw.split_once('.') else {
            return Err(Self::invalid_message());
        };
        if key_id.is_empty()
            || key_id.len() > MAX_KEY_ID_BYTES
            || !key_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || secret.is_empty()
            || secret.contains('.')
        {
            return Err(Self::invalid_message());
        }
        let authorization = MetadataValue::try_from(format!("Bearer {raw}"))
            .map_err(|_| Self::invalid_message())?;
        Ok(Self { authorization })
    }

    fn from_file(path: &std::path::Path) -> Result<Self, String> {
        let meta = std::fs::metadata(path).map_err(|e| {
            format!("tentacle_caller_key_file_unreadable: {}: {e}", path.display())
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(format!(
                    "tentacle_caller_key_file_insecure_permissions: {} must not be group/other accessible",
                    path.display()
                ));
            }
        }
        if meta.len() > MAX_KEY_FILE_BYTES {
            return Err("tentacle_caller_key_file_invalid: file exceeds 4096 bytes".to_string());
        }
        let content = std::fs::read_to_string(path).map_err(|e| {
            format!("tentacle_caller_key_file_unreadable: {}: {e}", path.display())
        })?;
        let trimmed = content.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return Err(Self::missing_message());
        }
        Self::from_value(trimmed)
    }

    fn missing_message() -> String {
        format!(
            "tentacle_caller_key_missing: set {CALLER_KEY_ENV} or {CALLER_KEY_FILE_ENV}"
        )
    }

    fn invalid_message() -> String {
        "tentacle_caller_key_invalid: expected <key_id>.<secret> with a single dot".to_string()
    }
}

fn env_source(name: &str) -> Result<Option<String>, String> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err(format!("tentacle_caller_key_invalid: {name} is not valid UTF-8"))
        }
    }
}

#[derive(Clone)]
struct CallerAuthInterceptor {
    authorization: MetadataValue<Ascii>,
}

impl Interceptor for CallerAuthInterceptor {
    fn call(&mut self, mut request: tonic::Request<()>) -> Result<tonic::Request<()>, tonic::Status> {
        request
            .metadata_mut()
            .insert("authorization", self.authorization.clone());
        Ok(request)
    }
}

fn map_rpc_status(status: tonic::Status) -> String {
    format!("{:?}: {}", status.code(), status.message())
}

/// gRPC adapter for the Helix-Tentacle execution layer (Tentacle v1 protocol).
///
/// M1 (ADR-0003 decision 11): the deterministic pipeline holds this adapter
/// directly via `execute_tool`; the `ToolAdapter` trait impl is retained as a
/// compatibility shim for run_cycle. identity_labels / seen_entropy_bloom
/// semantics are defined in M1.5 (ADR-0004) — see `execute_tool` docs.
///
/// Every RPC issued through this client carries the SD-05 caller credential via
/// a channel-level interceptor; there is no anonymous constructor.
pub struct GrpcTentacleAdapter {
    client: TentacleServiceClient<InterceptedService<Channel, CallerAuthInterceptor>>,
}

impl GrpcTentacleAdapter {
    pub async fn new(
        endpoint: &str,
        credential: TentacleCallerCredential,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        // One interpretation for every endpoint (ADR-0045). tonic needs an
        // `http://` URI, so `grpc://host:port`, `http://host:port` and a bare
        // `host:port` all resolve to the same channel. Before this the FlowModus
        // adapter accepted both spellings while this one passed the raw string
        // through, so `grpc://…` wired the reasoning leg and silently failed the
        // execution leg — the same field meaning two different things.
        let uri = format!("http://{}", crate::health::endpoint_authority(endpoint));
        let channel = Channel::from_shared(uri)?.connect().await?;
        let client = TentacleServiceClient::with_interceptor(
            channel,
            CallerAuthInterceptor { authorization: credential.authorization },
        );
        Ok(Self { client })
    }

    /// List registered tool manifests (name + description + parameter names +
    /// source tags) for L1 tool awareness injection — Helix must know what it
    /// can do and how to call each tool, on demand. Parameter names come from
    /// the tool schema (single source of truth, 2026-09-09: no guessing `city`
    /// vs `location`); tags classify the source tier (fixture / mcp).
    pub async fn list_tools(
        &mut self,
    ) -> Result<Vec<(String, String, Vec<String>, Vec<String>)>, String> {
        let resp = self
            .client
            .list_manifests(ListManifestsRequest {})
            .await
            .map_err(map_rpc_status)?;
        Ok(resp
            .into_inner()
            .manifests
            .into_iter()
            .map(|m| (m.name, m.description, m.parameter_names, m.tags))
            .collect())
    }

    /// Execute a tool with a raw JSON params string (M1 pipeline entry point).
    ///
    /// `trace_id` is forwarded verbatim (Anaphase is the trace root, DNA
    /// principle 9). Returns the full protocol response so the pipeline can
    /// inspect `ok` / `data` / `error` without lossy reshaping.
    ///
    /// M1.5 (ADR-0004): identity_labels / seen_entropy_bloom semantics.
    /// - identity_labels: caller identity for Tuck audit + progressive
    ///   disclosure (e.g. {"tenant":"...", "channel":"...", "app":"..."}).
    ///   Plain labels only — never credentials (Tentacle does not pass secrets).
    /// - seen_entropy_bloom: caller-side "already-seen entropy" Bloom filter,
    ///   used to detect duplicate / replayed tool calls (Callosum replay
    ///   defense). Optional: empty = no replay guard on this call.
    pub async fn execute_tool(
        &self,
        tool: &str,
        params: &str,
        trace_id: &str,
    ) -> Result<ExecuteToolResponse, String> {
        self.execute_tool_with_labels(tool, params, trace_id, HashMap::new(), String::new())
            .await
    }

    /// Execute a tool with explicit identity labels and replay-guard bloom.
    pub async fn execute_tool_with_labels(
        &self,
        tool: &str,
        params: &str,
        trace_id: &str,
        identity_labels: HashMap<String, String>,
        seen_entropy_bloom: String,
    ) -> Result<ExecuteToolResponse, String> {
        let request = tonic::Request::new(ExecuteToolRequest {
            tool: tool.to_string(),
            params: params.to_string(),
            identity_labels,
            trace_id: trace_id.to_string(),
            seen_entropy_bloom,
        });
        let response = self
            .client
            .clone()
            .execute_tool(request)
            .await
            .map_err(map_rpc_status)?
            .into_inner();
        Ok(response)
    }
}

#[async_trait]
impl ToolAdapter for GrpcTentacleAdapter {
    /// run_cycle compatibility shim: maps (command, args) onto ExecuteTool.
    /// Not consumed by M1; replaced by execute_tool wiring in M1.5.
    async fn execute(&self, command: &str, args: &[String]) -> Result<String, String> {
        let params = serde_json::to_string(args).unwrap_or_else(|_| "[]".to_string());
        let resp = self.execute_tool(command, &params, "").await?;
        if !resp.ok {
            return Err(format!("tool '{}' failed: {}", command, resp.error));
        }
        Ok(resp.data)
    }

    /// Perceive has no counterpart in the Tentacle v1 protocol (no Perceive RPC).
    /// Returns an explicit error instead of inventing a fake mapping
    /// (zero hardcoding, DNA principle 11).
    async fn perceive(&self, _query: &str) -> Result<String, String> {
        Err("perceive is not supported by the Tentacle v1 protocol".to_string())
    }
}
