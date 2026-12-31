use super::ToolAdapter;
use crate::tentacle_api::tentacle_service_client::TentacleServiceClient;
use crate::tentacle_api::{ExecuteToolRequest, ExecuteToolResponse, ListManifestsRequest};
use async_trait::async_trait;
use std::collections::HashMap;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::service::interceptor::InterceptedService;
use tonic::service::Interceptor;
use tonic::transport::Channel;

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
            (Some(_), Some(_)) => Err(format!("tentacle_caller_key_ambiguous: set only one of {CALLER_KEY_ENV} or {CALLER_KEY_FILE_ENV}")),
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
        if raw.len() > MAX_CALLER_KEY_BYTES || raw.bytes().any(|b| !(0x21..=0x7e).contains(&b)) {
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
        let authorization = MetadataValue::try_from(format!("Bearer {raw}")).map_err(|_| Self::invalid_message())?;
        Ok(Self { authorization })
    }

    fn from_file(path: &std::path::Path) -> Result<Self, String> {
        let meta = std::fs::metadata(path).map_err(|e| format!("tentacle_caller_key_file_unreadable: {}: {e}", path.display()))?;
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
        let content = std::fs::read_to_string(path).map_err(|e| format!("tentacle_caller_key_file_unreadable: {}: {e}", path.display()))?;
        let trimmed = content.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return Err(Self::missing_message());
        }
        Self::from_value(trimmed)
    }

    fn missing_message() -> String {
        format!("tentacle_caller_key_missing: set {CALLER_KEY_ENV} or {CALLER_KEY_FILE_ENV}")
    }

    fn invalid_message() -> String {
        "tentacle_caller_key_invalid: expected <key_id>.<secret> with a single dot".to_string()
    }
}

fn env_source(name: &str) -> Result<Option<String>, String> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(format!("tentacle_caller_key_invalid: {name} is not valid UTF-8")),
    }
}

#[derive(Clone)]
struct CallerAuthInterceptor {
    authorization: MetadataValue<Ascii>,
}

impl Interceptor for CallerAuthInterceptor {
    fn call(&mut self, mut request: tonic::Request<()>) -> Result<tonic::Request<()>, tonic::Status> {
        request.metadata_mut().insert("authorization", self.authorization.clone());
        Ok(request)
    }
}

/// Tentacle metadata key for one-time approval continuation (SD-05).
/// Only an explicit continuation may attach it; caller auth is always required.
pub const APPROVAL_HANDLE_METADATA: &str = "x-tentacle-approval-handle";

const APPROVAL_PENDING_PREFIX: &str = "APPROVAL_PENDING: ";
const APPROVAL_DENIED_PREFIX: &str = "APPROVAL_DENIED: ";
const EXECUTION_FROZEN_PREFIX: &str = "EXECUTION_FROZEN: ";
const APPROVAL_UNAVAILABLE_PREFIX: &str = "APPROVAL_UNAVAILABLE: ";
const SECURITY_STATE_UNAVAILABLE_PREFIX: &str = "SECURITY_STATE_UNAVAILABLE: ";

/// One-time approval handle returned by Tentacle. It is intentionally
/// non-serializable and redacted in Debug/Display so it cannot leak through
/// journals, logs, error strings or HTTP responses.
#[derive(Clone, PartialEq, Eq)]
pub struct ApprovalHandle(String);

impl ApprovalHandle {
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for ApprovalHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApprovalHandle(<redacted>)")
    }
}

impl std::fmt::Display for ApprovalHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Strict wire shape of `APPROVAL_PENDING: <challenge JSON>`. Unknown or
/// missing fields are a protocol error, never treated as pending.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WireApprovalChallenge {
    request_id: String,
    handle: String,
    expires_at_ms: u64,
    action_fingerprint: String,
    tool: String,
    critical_reason: String,
}

/// A validated Tentacle approval challenge. The handle stays in process memory
/// and is never part of a public payload or journal record.
#[derive(Clone, PartialEq, Eq)]
pub struct ApprovalPending {
    pub request_id: String,
    pub handle: ApprovalHandle,
    pub expires_at_ms: u64,
    pub action_fingerprint: String,
    pub tool: String,
    pub critical_reason: String,
}

impl std::fmt::Debug for ApprovalPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalPending")
            .field("request_id", &self.request_id)
            .field("handle", &self.handle)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("action_fingerprint", &self.action_fingerprint)
            .field("tool", &self.tool)
            .field("critical_reason", &self.critical_reason)
            .finish()
    }
}

/// Named Tentacle execution outcomes. Approval states are distinct from
/// ordinary transport failures and from each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TentacleExecutionError {
    ApprovalPending(ApprovalPending),
    ApprovalDenied { detail: String },
    ExecutionFrozen { detail: String },
    ApprovalUnavailable { detail: String },
    SecurityStateUnavailable { detail: String },
    ApprovalProtocolError { detail: String },
    Other(String),
}

impl TentacleExecutionError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::ApprovalPending(_) => "approval_pending",
            Self::ApprovalDenied { .. } => "tentacle_approval_denied",
            Self::ExecutionFrozen { .. } => "tentacle_execution_frozen",
            Self::ApprovalUnavailable { .. } => "tentacle_approval_unavailable",
            Self::SecurityStateUnavailable { .. } => "tentacle_security_state_unavailable",
            Self::ApprovalProtocolError { .. } => "tentacle_approval_protocol_error",
            Self::Other(_) => "tentacle_execution_failed",
        }
    }

    pub fn detail_named(&self) -> String {
        match self {
            Self::ApprovalPending(p) => {
                format!("approval_pending: tool={} request_id={} expires_at_ms={}", p.tool, p.request_id, p.expires_at_ms)
            }
            Self::ApprovalDenied { detail } => format!("tentacle_approval_denied: {detail}"),
            Self::ExecutionFrozen { detail } => format!("tentacle_execution_frozen: {detail}"),
            Self::ApprovalUnavailable { detail } => {
                format!("tentacle_approval_unavailable: {detail}")
            }
            Self::SecurityStateUnavailable { detail } => {
                format!("tentacle_security_state_unavailable: {detail}")
            }
            Self::ApprovalProtocolError { detail } => {
                format!("tentacle_approval_protocol_error: {detail}")
            }
            Self::Other(detail) => detail.clone(),
        }
    }
}

impl std::fmt::Display for TentacleExecutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail_named())
    }
}

impl std::error::Error for TentacleExecutionError {}

/// Redact anything shaped like a Tentacle approval handle from free-form text.
/// Challenge messages are never echoed; this is defense-in-depth for details.
fn redact_handle_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(idx) = rest.find("apv_") {
        out.push_str(&rest[..idx]);
        let tail = &rest[idx..];
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')' | ']' | '}' | '<' | '>'))
            .unwrap_or(tail.len());
        out.push_str("<redacted>");
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn sanitize_detail(raw: &str) -> String {
    const MAX: usize = 512;
    let redacted = redact_handle_like(raw.trim());
    if redacted.chars().count() <= MAX {
        redacted
    } else {
        let mut out: String = redacted.chars().take(MAX).collect();
        out.push('…');
        out
    }
}

fn validate_challenge(raw: &str) -> Result<ApprovalPending, TentacleExecutionError> {
    let parsed: WireApprovalChallenge = serde_json::from_str(raw)
        .map_err(|_| TentacleExecutionError::ApprovalProtocolError { detail: "approval_challenge_invalid".to_string() })?;
    let invalid =
        |field: &str| TentacleExecutionError::ApprovalProtocolError { detail: format!("approval_challenge_invalid_field:{field}") };
    if parsed.request_id.trim().is_empty() || parsed.request_id.chars().any(|c| c.is_control()) || !parsed.request_id.starts_with("req_") {
        return Err(invalid("request_id"));
    }
    if parsed.handle.trim().is_empty()
        || parsed.handle.chars().any(|c| c.is_control() || c.is_whitespace())
        || !parsed.handle.starts_with("apv_")
    {
        return Err(invalid("handle"));
    }
    if parsed.action_fingerprint.trim().is_empty() || parsed.action_fingerprint.chars().any(|c| c.is_control()) {
        return Err(invalid("action_fingerprint"));
    }
    if parsed.tool.trim().is_empty() || parsed.tool.chars().any(|c| c.is_control()) {
        return Err(invalid("tool"));
    }
    if parsed.critical_reason.trim().is_empty() || parsed.critical_reason.chars().any(|c| c.is_control()) {
        return Err(invalid("critical_reason"));
    }
    Ok(ApprovalPending {
        request_id: parsed.request_id,
        handle: ApprovalHandle::new(parsed.handle),
        expires_at_ms: parsed.expires_at_ms,
        action_fingerprint: parsed.action_fingerprint,
        tool: parsed.tool,
        critical_reason: parsed.critical_reason,
    })
}

/// Classify a Tentacle gRPC status into named outcomes. Pending challenges
/// are fully parsed before any result is returned; raw status messages are
/// never echoed for pending/protocol failures.
pub fn map_rpc_status_typed(status: tonic::Status) -> TentacleExecutionError {
    let message = status.message();
    if let Some(rest) = message.strip_prefix(APPROVAL_PENDING_PREFIX) {
        return match validate_challenge(rest) {
            Ok(pending) => TentacleExecutionError::ApprovalPending(pending),
            Err(err) => err,
        };
    }
    if message.starts_with("APPROVAL_PENDING") {
        return TentacleExecutionError::ApprovalProtocolError { detail: "approval_challenge_malformed_status".to_string() };
    }
    if let Some(rest) = message.strip_prefix(APPROVAL_DENIED_PREFIX) {
        return TentacleExecutionError::ApprovalDenied { detail: sanitize_detail(rest) };
    }
    if let Some(rest) = message.strip_prefix(EXECUTION_FROZEN_PREFIX) {
        return TentacleExecutionError::ExecutionFrozen { detail: sanitize_detail(rest) };
    }
    if let Some(rest) = message.strip_prefix(APPROVAL_UNAVAILABLE_PREFIX) {
        return TentacleExecutionError::ApprovalUnavailable { detail: sanitize_detail(rest) };
    }
    if let Some(rest) = message.strip_prefix(SECURITY_STATE_UNAVAILABLE_PREFIX) {
        return TentacleExecutionError::SecurityStateUnavailable { detail: sanitize_detail(rest) };
    }
    let raw = format!("{:?}: {}", status.code(), message);
    TentacleExecutionError::Other(redact_handle_like(&raw))
}

fn map_rpc_status(status: tonic::Status) -> String {
    map_rpc_status_typed(status).to_string()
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
    pub async fn new(endpoint: &str, credential: TentacleCallerCredential) -> Result<Self, Box<dyn std::error::Error>> {
        // One interpretation for every endpoint (ADR-0045). tonic needs an
        // `http://` URI, so `grpc://host:port`, `http://host:port` and a bare
        // `host:port` all resolve to the same channel. Before this the FlowModus
        // adapter accepted both spellings while this one passed the raw string
        // through, so `grpc://…` wired the reasoning leg and silently failed the
        // execution leg — the same field meaning two different things.
        let uri = format!("http://{}", crate::health::endpoint_authority(endpoint));
        let channel = Channel::from_shared(uri)?.connect().await?;
        let client = TentacleServiceClient::with_interceptor(channel, CallerAuthInterceptor { authorization: credential.authorization });
        Ok(Self { client })
    }

    /// List registered tool manifests (name + description + parameter names +
    /// source tags) for L1 tool awareness injection — Helix must know what it
    /// can do and how to call each tool, on demand. Parameter names come from
    /// the tool schema (single source of truth, 2026-09-09: no guessing `city`
    /// vs `location`); tags classify the source tier (fixture / mcp).
    pub async fn list_tools(&mut self) -> Result<Vec<(String, String, Vec<String>, Vec<String>)>, String> {
        let resp = self.client.list_manifests(ListManifestsRequest {}).await.map_err(map_rpc_status)?;
        Ok(resp.into_inner().manifests.into_iter().map(|m| (m.name, m.description, m.parameter_names, m.tags)).collect())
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
    pub async fn execute_tool(&self, tool: &str, params: &str, trace_id: &str) -> Result<ExecuteToolResponse, String> {
        self.execute_tool_with_labels(tool, params, trace_id, HashMap::new(), String::new()).await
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
        self.execute_tool_classified(tool, params, trace_id, identity_labels, seen_entropy_bloom, None).await.map_err(|e| e.to_string())
    }

    /// Typed execution entry point. Approval challenges are parsed strictly;
    /// an approval handle is attached only when explicitly supplied for
    /// continuation (caller `Authorization` remains enforced by interceptor).
    pub async fn execute_tool_classified(
        &self,
        tool: &str,
        params: &str,
        trace_id: &str,
        identity_labels: HashMap<String, String>,
        seen_entropy_bloom: String,
        approval_handle: Option<&ApprovalHandle>,
    ) -> Result<ExecuteToolResponse, TentacleExecutionError> {
        let mut request = tonic::Request::new(ExecuteToolRequest {
            tool: tool.to_string(),
            params: params.to_string(),
            identity_labels,
            trace_id: trace_id.to_string(),
            seen_entropy_bloom,
        });
        if let Some(handle) = approval_handle {
            if handle.is_empty() {
                return Err(TentacleExecutionError::ApprovalProtocolError { detail: "approval_handle_empty".to_string() });
            }
            let value = MetadataValue::try_from(handle.as_str()).map_err(|_| TentacleExecutionError::ApprovalProtocolError {
                detail: "approval_handle_invalid_for_metadata".to_string(),
            })?;
            request.metadata_mut().insert(APPROVAL_HANDLE_METADATA, value);
        }
        let response = self.client.clone().execute_tool(request).await.map_err(map_rpc_status_typed)?.into_inner();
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

#[cfg(test)]
#[path = "tentacle_approval_tests.rs"]
mod approval_tests;
