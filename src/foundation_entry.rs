//! Foundation runtime switch and the real HTTP `/v1/chat` main-path assembly.
//! Foundation is the default (ADR-0062, R4-A). Legacy `run_cycle`/`pipeline`
//! stay untouched and require an explicit opt-in (`--runtime legacy` /
//! `ANAPHASE_RUNTIME=legacy|old`) with a deprecation warning; unknown values
//! still fail closed. Foundation failures never fall back to legacy.

use crate::adapters::http_reasoning::HttpReasoningAdapter;
use crate::adapters::mind::GrpcMindAdapter;
use crate::adapters::security_gate::{gate_url, HttpSecurityGate, DEFAULT_GATE_TIMEOUT, GATE_TOKEN_ENV};
use crate::adapters::tentacle::{GrpcTentacleAdapter, TentacleCallerCredential};
use crate::config::{AnaphaseConfig, Config};
use crate::kernel::{IdentityObservation, JobStatus, RouteObservation};
use crate::ledger::Clock;
use crate::model_preference;
use crate::model_routing::{resolve_turn_route, RouteAudit, RouteSlot};
use crate::runtime::approval::{resume_pending, ApprovalPresentation, ApprovalRegistry, ResumeOutcome};
use crate::runtime::{
    conversation_history, inspect_period, Continuation, ControlChain, FoundationRuntime, RoutePort, TaskReport, TaskRequest, TentacleAction,
};
use crate::trace::Redaction;
use async_trait::async_trait;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, OnceLock, RwLock};

/// Process-wide approval continuation memory. Restarting Anaphase starts from
/// an empty registry, so old handles/continuations cannot be resumed from disk.
fn global_approval_registry() -> Arc<ApprovalRegistry> {
    static REGISTRY: OnceLock<Arc<ApprovalRegistry>> = OnceLock::new();
    Arc::clone(REGISTRY.get_or_init(|| Arc::new(ApprovalRegistry::new())))
}
use std::time::{SystemTime, UNIX_EPOCH};

pub const RUNTIME_ENV: &str = "ANAPHASE_RUNTIME";
const LEGACY: &str = "legacy";
const FOUNDATION: &str = "foundation";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeKind {
    Legacy,
    Foundation,
}

pub fn parse_runtime_mode(raw: Option<&str>) -> Result<RuntimeKind, String> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("foundation") | Some("kernel") => Ok(RuntimeKind::Foundation),
        Some("legacy") | Some("old") => Ok(RuntimeKind::Legacy),
        Some(other) => Err(format!("unknown runtime mode {other:?}; expected foundation (default) or legacy")),
    }
}

pub fn validate_runtime_mode() -> Result<RuntimeKind, String> {
    parse_runtime_mode(std::env::var(RUNTIME_ENV).ok().as_deref())
}

pub fn runtime_kind() -> RuntimeKind {
    // Unknown values are rejected before use in main; on direct callers an
    // invalid selection never silently falls back into the deprecated legacy
    // runtime.
    validate_runtime_mode().unwrap_or(RuntimeKind::Foundation)
}

pub fn is_foundation_mode() -> bool {
    runtime_kind() == RuntimeKind::Foundation
}

pub fn runtime_info() -> Value {
    let kind = runtime_kind();
    json!({
        "runtime": if kind == RuntimeKind::Foundation { FOUNDATION } else { LEGACY },
        "modes": [FOUNDATION, LEGACY],
        "default": FOUNDATION,
        "legacy_deprecated": true,
        "switch": "default foundation | ANAPHASE_RUNTIME=legacy (deprecated, explicit opt-in)",
    })
}

pub fn period_info_response(events_dir: Option<&str>, id: &str) -> (StatusCode, Value) {
    let dir = match events_dir.map(str::trim).filter(|s| !s.is_empty()) {
        Some(d) => d,
        None => return (StatusCode::BAD_REQUEST, json!({"ok": false, "error": "session_events_path is not configured"})),
    };
    let id = id.trim();
    if id.is_empty() {
        return (StatusCode::BAD_REQUEST, json!({"ok": false, "error": "period id is required"}));
    }
    match inspect_period(Path::new(dir), id) {
        Ok(info) => {
            let legacy = info.status == "legacy_read_only";
            let mut out = serde_json::to_value(&info).unwrap_or_else(|_| json!({}));
            if let Some(obj) = out.as_object_mut() {
                obj.insert("ok".into(), json!(true));
                obj.insert("legacy_read_only".into(), json!(legacy));
                obj.insert(
                    "missing_kernel_payload".into(),
                    json!(info.reason.as_deref().map(|r| r.contains("MissingKernelPayload")).unwrap_or(false)),
                );
            }
            (StatusCode::OK, out)
        }
        Err(e) => (StatusCode::NOT_FOUND, json!({"ok": false, "error": e.to_string()})),
    }
}

enum ChatError {
    BadRequest(String),
    Conflict { code: String, detail: String, period_id: Option<String> },
    Unavailable(String),
    Internal(String),
}

impl ChatError {
    fn status(&self) -> StatusCode {
        match self {
            ChatError::BadRequest(_) => StatusCode::BAD_REQUEST,
            ChatError::Conflict { .. } => StatusCode::CONFLICT,
            ChatError::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            ChatError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    fn body(&self) -> Value {
        let mut out = json!({"runtime": FOUNDATION, "done": false, "success": false});
        match self {
            ChatError::BadRequest(d) => {
                out["error"] = json!("bad_request");
                out["detail"] = json!(d);
            }
            ChatError::Unavailable(d) => {
                out["error"] = json!("foundation_unavailable");
                out["detail"] = json!(d);
            }
            ChatError::Internal(d) => {
                out["error"] = json!("foundation_internal_error");
                out["detail"] = json!(d);
            }
            ChatError::Conflict { code, detail, period_id } => {
                out["error"] = json!(code);
                out["detail"] = json!(detail);
                out["legacy_read_only"] = json!(code == "legacy_read_only");
                if let Some(p) = period_id {
                    out["period_id"] = json!(p);
                }
            }
        }
        out
    }
}

struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
    }
}

struct ConfigRoutePort {
    cfg: AnaphaseConfig,
    events_dir: std::path::PathBuf,
    slot: RouteSlot,
    /// For continuation turns: the conversation root whose persisted preference
    /// applies. `None` means a new conversation, which adopts the `_new` draft.
    preference_root: Option<String>,
}

#[async_trait]
impl RoutePort for ConfigRoutePort {
    async fn resolve(&self, input: &str, period_id: &str) -> RouteObservation {
        let pref = match &self.preference_root {
            Some(root) => model_preference::load(&self.events_dir, Some(root)),
            None => model_preference::adopt_draft(&self.events_dir, period_id),
        };
        let pref = match pref {
            Ok(p) => p,
            Err(e) => return failure_observation("error", "preference_error", format!("model_preference_failed: {e}")),
        };
        let outcome = resolve_turn_route(&self.cfg, pref.as_ref(), input).await;
        match outcome.decision {
            Ok(route) => {
                *self.slot.write().unwrap() = Some(route.active);
                observation_from_audit(outcome.audit)
            }
            Err(e) => {
                let mut obs = observation_from_audit(outcome.audit);
                obs.ok = false;
                obs.error = Some(e);
                obs
            }
        }
    }
}

fn observation_from_audit(audit: RouteAudit) -> RouteObservation {
    RouteObservation {
        mode: audit.mode,
        policy: audit.policy,
        supplier_id: audit.supplier_id.or(audit.target_supplier_id),
        model_id: audit.model_id.or(audit.target_model_id),
        endpoint: audit.endpoint_url,
        ok: audit.ok,
        error: audit.error,
        reason: audit.reason,
        upstream_endpoint_url: audit.upstream_endpoint_url,
        route_binding: audit.route_binding,
        allowlist_version: audit.allowlist_version,
        route_call: Some(audit.route_call),
    }
}

fn failure_observation(mode: &str, policy: &str, error: String) -> RouteObservation {
    RouteObservation {
        mode: mode.into(),
        policy: policy.into(),
        supplier_id: None,
        model_id: None,
        endpoint: None,
        ok: false,
        error: Some(error),
        reason: None,
        upstream_endpoint_url: None,
        route_binding: None,
        allowlist_version: None,
        route_call: None,
    }
}

fn required<'a>(value: &'a Option<String>, name: &str) -> Result<&'a str, ChatError> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ChatError::Unavailable(format!("foundation runtime requires {name}")))
}

fn parse_labels(raw: Option<Value>) -> Result<BTreeMap<String, String>, ChatError> {
    match raw {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(Value::Object(map)) => {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                let s = v.as_str().ok_or_else(|| ChatError::BadRequest(format!("identity_labels.{k} must be a string")))?;
                out.insert(k, s.to_string());
            }
            Ok(out)
        }
        Some(_) => Err(ChatError::BadRequest("identity_labels must be a JSON object of strings".into())),
    }
}

fn resolve_parent_period(events_dir: &str, key: &str) -> Result<String, ChatError> {
    use crate::session_events::{ambiguous_error, not_found_error, resolve_period, PeriodRef, Resolved};
    match resolve_period(Path::new(events_dir), &PeriodRef::parse(key)) {
        Ok(Resolved::One(period_id)) => Ok(period_id),
        Ok(Resolved::Ambiguous(candidates)) => Err(ChatError::Conflict {
            code: "parent_ambiguous".into(),
            detail: ambiguous_error(key, &candidates).to_string(),
            period_id: None,
        }),
        Ok(Resolved::None) => {
            Err(ChatError::Conflict { code: "parent_not_found".into(), detail: not_found_error(key).to_string(), period_id: None })
        }
        Err(e) => Err(ChatError::Conflict {
            code: "parent_resolution_failed".into(),
            detail: format!("resolve parent job_id {key:?}: {e}"),
            period_id: None,
        }),
    }
}

/// Resolve the conversation root a continuation period belongs to. Full
/// listing guarantees `group_into_conversations` fills `conversation_id`.
fn conversation_root_for_period(events_dir: &str, period_id: &str) -> Result<String, ChatError> {
    let rows = crate::session_events::list_periods(Path::new(events_dir), usize::MAX)
        .map_err(|e| ChatError::Internal(format!("list session periods for preference root: {e}")))?;
    Ok(rows
        .iter()
        .find(|r| r.period_id == period_id)
        .and_then(|r| r.conversation_id.clone())
        .unwrap_or_else(|| period_id.to_string()))
}

async fn run_chat(cfg: &Config, input: &str, parent_job: Option<&str>, labels: BTreeMap<String, String>) -> Result<TaskReport, ChatError> {
    let acfg = &cfg.anaphase;
    let events_dir = required(&acfg.session_events_path, "session_events_path")?;
    let mind_ep = required(&acfg.mind_endpoint, "mind_endpoint")?;
    let tentacle_ep = required(&acfg.tentacle_endpoint, "tentacle_endpoint")?;
    let reasoning_ep = required(&acfg.reasoning_endpoint, "reasoning_endpoint")?;
    let tuck_ep = required(&acfg.tuck_endpoint, "tuck_endpoint")?;
    let _ = reasoning_ep;
    let tentacle_credential =
        TentacleCallerCredential::from_env().map_err(|e| ChatError::Unavailable(format!("tentacle_unavailable: {e}")))?;

    let mut continuation: Option<Continuation> = None;
    let mut preference_root: Option<String> = None;
    if let Some(key) = parent_job.map(str::trim).filter(|s| !s.is_empty()) {
        let period_id = resolve_parent_period(events_dir, key)?;
        preference_root = Some(conversation_root_for_period(events_dir, &period_id)?);
        let info = match inspect_period(Path::new(events_dir), &period_id) {
            Ok(info) => info,
            Err(e) => {
                return Err(ChatError::Conflict {
                    code: "parent_unreadable".into(),
                    detail: format!("inspect referenced period {period_id}: {e}"),
                    period_id: Some(period_id),
                });
            }
        };
        if info.status == "legacy_read_only" {
            return Err(ChatError::Conflict {
                code: "legacy_read_only".into(),
                detail: info.reason.unwrap_or_else(|| "legacy_read_only: MissingKernelPayload".into()),
                period_id: Some(period_id),
            });
        }
        let history = match conversation_history(Path::new(events_dir), &period_id) {
            Ok(history) => history,
            Err(e) => {
                return Err(ChatError::Conflict {
                    code: "parent_unreadable".into(),
                    detail: format!("inspect referenced period {period_id}: {e}"),
                    period_id: Some(period_id),
                });
            }
        };
        continuation = Some(Continuation { parent_period_id: period_id, history });
    }
    // Shared legacy identity/tool prompt assembly (single source of truth).
    // Probe failures degrade and are recorded explicitly; a caller-auth
    // rejection is fatal here, before Tuck, Mind, LLM or any
    // tool side effect (parent validation above stays side-effect free).
    let identity = crate::identity_prompt::build_identity_block(cfg).await;
    if let Some(err) = identity.tentacle_auth_failure.as_deref() {
        return Err(ChatError::Unavailable(format!("tentacle_unavailable: tentacle_caller_key_rejected: {err}")));
    }
    let identity_observation = IdentityObservation {
        degraded: identity.degraded.clone(),
        identity_chars: identity.text.chars().count(),
        tool_count: identity.tools.len(),
        tools: identity.tools.clone(),
    };

    crate::health::gate_ok(acfg).map_err(|e| ChatError::Unavailable(format!("tuck_unreachable: {e}")))?;

    let mind =
        GrpcMindAdapter::new(mind_ep, Default::default()).await.map_err(|e| ChatError::Unavailable(format!("mind_unavailable: {e}")))?;
    let tentacle = GrpcTentacleAdapter::new(tentacle_ep, tentacle_credential)
        .await
        .map_err(|e| ChatError::Unavailable(format!("tentacle_unavailable: {e}")))?;
    let slot: RouteSlot = Arc::new(RwLock::new(None));
    let reason = HttpReasoningAdapter::new(acfg, Some(identity.text.clone())).with_route_slot(slot.clone());
    let gate_u = gate_url(Some(tuck_ep), std::env::var("ANAPHASE_SECURITY_GATE_URL").ok().as_deref())
        .ok_or_else(|| ChatError::Unavailable("security gate URL is not configured".into()))?;
    let gate = HttpSecurityGate::with_token(&gate_u, DEFAULT_GATE_TIMEOUT, std::env::var(GATE_TOKEN_ENV).ok());
    let control = ControlChain {
        route: Some(Arc::new(ConfigRoutePort {
            cfg: acfg.clone(),
            events_dir: events_dir.into(),
            slot,
            preference_root,
        })),
        hitl: crate::hitl::HITLApprover::default(),
        gate: Some(Arc::new(gate)),
        scope: env!("CARGO_PKG_NAME").to_string(),
        max_rounds: acfg.run_cycle.cycle_cap.max(1),
    };
    let runtime = FoundationRuntime::new(
        Arc::new(mind),
        Arc::new(reason),
        Arc::new(TentacleAction::new(tentacle)),
        events_dir.into(),
        Redaction::new(acfg.reasoning_redact_patterns.clone().unwrap_or_default()),
        Arc::new(SystemClock),
        labels,
    )
    .with_control(control)
    .with_identity_observation(identity_observation)
    .with_approval_registry(global_approval_registry());
    runtime.run_task_with_continuation(TaskRequest { input: input.to_string() }, continuation).await.map_err(|e| match e {
        crate::runtime::RuntimeError::InvalidTask(m) => ChatError::BadRequest(m),
        other => ChatError::Internal(other.to_string()),
    })
}

fn report_payload(report: &TaskReport, cfg: &Config) -> Value {
    let pending = report.status == JobStatus::ApprovalPending;
    let done = report.status == JobStatus::Completed;
    let status = match report.status {
        JobStatus::New => "new",
        JobStatus::Running => "running",
        JobStatus::Completed => "completed",
        JobStatus::Failed => "failed",
        JobStatus::ApprovalPending => "approval_pending",
    };
    let route = report.route.clone();
    let model = route.as_ref().and_then(|r| r.model_id.clone()).or_else(|| cfg.anaphase.reasoning_model.clone());
    let memory = report.memory_summary.clone().unwrap_or_else(|| crate::run_cycle::memory_summary(&[], &[]));
    let period_id = report.period_id.clone();
    let reason =
        if pending { "approval_pending".to_string() } else { report.failure_reason.clone().unwrap_or_else(|| "completed".to_string()) };
    let mut payload = json!({
        "runtime": FOUNDATION,
        "status": status,
        "done": done,
        "success": done,
        "pending": pending,
        "impasse": false,
        "reason": reason,
        "failure_reason": report.failure_reason,
        "reply": report.reply.clone().unwrap_or_default(),
        "delta": report.reply.clone().unwrap_or_default(),
        // Real consumer (Cellrix/live-agent) echoes `job_id` as the next turn
        // anchor; the allocated period id is unique even for repeated inputs.
        "job_id": period_id,
        "replay_job_id": report.job_id,
        "period_id": report.period_id,
        "parent_period_id": report.parent_period_id,
        "model": model,
        "route": route,
        "memory": memory,
        "identity_degraded": report.identity_degraded,
        "evidence_ids": report.evidence_ids,
        "memory_node_ids": report.memory_node_ids,
        "memory_degraded": report.memory_degraded,
        "checkpoints": report.checkpoints.iter().map(|c| c.label.clone()).collect::<Vec<_>>(),
        "journal_path": report.journal_path,
    });
    if let Some(approval) = &report.approval {
        attach_approval_fields(&mut payload, approval);
    }
    payload
}

fn attach_approval_fields(payload: &mut Value, approval: &ApprovalPresentation) {
    payload["approval"] = json!(approval);
    payload["request_id"] = json!(approval.request_id);
    payload["tool"] = json!(approval.tool);
    payload["expires_at_ms"] = json!(approval.expires_at_ms);
    payload["action_fingerprint"] = json!(approval.action_fingerprint);
    payload["critical_reason"] = json!(approval.critical_reason);
    payload["operator_hint"] = json!(approval.operator_hint);
    payload["resume"] = json!({
        "method": "POST",
        "path": "/v1/approvals/resume",
        "body": { "request_id": approval.request_id },
    });
}

fn pending_response_payload(approval: &ApprovalPresentation) -> Value {
    let mut payload = json!({
        "runtime": FOUNDATION,
        "status": "approval_pending",
        "done": false,
        "success": false,
        "pending": true,
        "error": "approval_pending",
        "reason": "approval_pending",
    });
    attach_approval_fields(&mut payload, approval);
    payload
}

const PREF_KEYS: [&str; 5] = ["mode", "conversation_id", "supplier_id", "model_id", "group_id"];

fn pref_error(status: StatusCode, code: &str, detail: impl Into<String>) -> (StatusCode, Value) {
    (status, json!({"ok": false, "error": code, "detail": detail.into()}))
}

fn pref_clean_string(value: &Value, key: &str) -> Result<Option<String>, String> {
    let raw = value.as_str().ok_or_else(|| format!("{key} must be a string"))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 256 {
        return Err(format!("{key} is too long (max 256 bytes)"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(format!("{key} must not contain control characters"));
    }
    Ok(Some(trimmed.to_string()))
}

fn pref_validate_root(events_dir: &str, root: &str) -> Result<(), (StatusCode, Value)> {
    let rows = crate::session_events::list_periods(Path::new(events_dir), usize::MAX)
        .map_err(|e| pref_error(StatusCode::SERVICE_UNAVAILABLE, "model_preference_unavailable", format!("list session periods: {e}")))?;
    let exists = crate::session_events::group_into_conversations(rows)
        .iter()
        .any(|g| g.root.as_deref() == Some(root));
    if !exists {
        return Err(pref_error(StatusCode::NOT_FOUND, "unknown_conversation", format!("conversation_id {root:?} does not exist")));
    }
    Ok(())
}

fn pref_events_dir(cfg: &Config) -> Result<&str, (StatusCode, Value)> {
    cfg.anaphase
        .session_events_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| pref_error(StatusCode::SERVICE_UNAVAILABLE, "model_preference_unavailable", "session_events_path is not configured"))
}

/// `GET /v1/model-preference?conversation_id=<root>` — read the real persisted
/// preference for an existing conversation root, or the `_new` draft when
/// `conversation_id` is empty/absent.
pub fn http_model_preference_get(cfg: &Config, conversation_id: Option<&str>) -> (StatusCode, Value) {
    let dir = match pref_events_dir(cfg) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let root = match conversation_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            if raw.len() > 256 || raw.chars().any(char::is_control) {
                return pref_error(StatusCode::BAD_REQUEST, "invalid_conversation_id", "conversation_id must be <=256 bytes and have no control characters");
            }
            if let Err(e) = pref_validate_root(dir, raw) {
                return e;
            }
            Some(raw.to_string())
        }
        None => None,
    };
    match model_preference::load(Path::new(dir), root.as_deref()) {
        Ok(pref) => (
            StatusCode::OK,
            json!({
                "ok": true,
                "conversation_id": root.unwrap_or_default(),
                "preference": pref,
            }),
        ),
        Err(e) => pref_error(StatusCode::INTERNAL_SERVER_ERROR, "model_preference_invalid", e),
    }
}

/// `POST /v1/model-preference` — minimal HTTP carrier equivalent to the stdio
/// `set_model_preference` action. Writes the same preference file; the next
/// turn resolves through the existing routing path.
pub fn http_model_preference_set(cfg: &Config, body: Value) -> (StatusCode, Value) {
    let dir = match pref_events_dir(cfg) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let obj = match body.as_object() {
        Some(o) => o,
        None => return pref_error(StatusCode::BAD_REQUEST, "bad_request", "model preference expects a JSON object"),
    };
    for key in obj.keys() {
        if !PREF_KEYS.contains(&key.as_str()) {
            return pref_error(StatusCode::BAD_REQUEST, "bad_request", format!("unknown field `{key}`"));
        }
    }
    let mode = match obj.get("mode") {
        Some(v) => match pref_clean_string(v, "mode") {
            Ok(Some(m)) => m,
            Ok(None) => return pref_error(StatusCode::BAD_REQUEST, "invalid_mode", "mode is required"),
            Err(e) => return pref_error(StatusCode::BAD_REQUEST, "invalid_mode", e),
        },
        None => return pref_error(StatusCode::BAD_REQUEST, "invalid_mode", "mode is required"),
    };
    let field = |key: &str| -> Result<Option<String>, (StatusCode, Value)> {
        match obj.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => pref_clean_string(v, key).map_err(|e| pref_error(StatusCode::BAD_REQUEST, "bad_request", e)),
        }
    };
    let root_raw = match field("conversation_id") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let supplier_id = match field("supplier_id") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let model_id = match field("model_id") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let group_id = match field("group_id") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let root = match root_raw {
        Some(raw) => {
            if let Err(e) = pref_validate_root(dir, &raw) {
                return e;
            }
            Some(raw)
        }
        None => None,
    };
    let pref = match mode.as_str() {
        "default" | "auto" => {
            if supplier_id.is_some() || model_id.is_some() || group_id.is_some() {
                return pref_error(StatusCode::BAD_REQUEST, "invalid_parameters", format!("mode `{mode}` must not include supplier_id, model_id or group_id"));
            }
            if mode == "auto" { Some(model_preference::ModelPreference::Auto) } else { None }
        }
        "manual" => {
            if supplier_id.is_none() || model_id.is_none() || group_id.is_some() {
                return pref_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_parameters",
                    "manual mode requires supplier_id and model_id (and no group_id)",
                );
            }
            Some(model_preference::ModelPreference::Manual {
                supplier_id: supplier_id.unwrap_or_default(),
                model_id: model_id.unwrap_or_default(),
            })
        }
        "group" => {
            if group_id.is_none() || supplier_id.is_some() || model_id.is_some() {
                return pref_error(StatusCode::BAD_REQUEST, "invalid_parameters", "group mode requires group_id (and no supplier_id/model_id)");
            }
            Some(model_preference::ModelPreference::Group { group_id: group_id.unwrap_or_default() })
        }
        other => {
            return pref_error(StatusCode::BAD_REQUEST, "invalid_mode", format!("unknown mode `{other}` (expected default|auto|group|manual)"));
        }
    };
    let saved = match pref {
        None => {
            if let Err(e) = model_preference::clear(Path::new(dir), root.as_deref()) {
                return pref_error(StatusCode::INTERNAL_SERVER_ERROR, "model_preference_write_failed", e);
            }
            None
        }
        Some(p) => match model_preference::save(Path::new(dir), root.as_deref(), p, &model_preference::now_rfc3339()) {
            Ok(rec) => Some(rec),
            Err(e) => return pref_error(StatusCode::INTERNAL_SERVER_ERROR, "model_preference_write_failed", e),
        },
    };
    let message = match &saved {
        None => "模型偏好已设为默认（已清除偏好）".to_string(),
        Some(rec) => format!("模型偏好已保存：{}", rec.summary()),
    };
    (
        StatusCode::OK,
        json!({
            "ok": true,
            "conversation_id": root.unwrap_or_default(),
            "preference": saved,
            "message": message,
        }),
    )
}

pub async fn http_chat(cfg: &Config, input: &str, parent_job: Option<&str>, labels: Option<Value>, headers: &HeaderMap) -> Response {
    let wants_sse = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_ascii_lowercase().contains("text/event-stream"))
        .unwrap_or(false);
    let labels = match parse_labels(labels) {
        Ok(l) => l,
        Err(e) => return (e.status(), Json(e.body())).into_response(),
    };
    match run_chat(cfg, input, parent_job, labels).await {
        Ok(report) => {
            if report.status == JobStatus::ApprovalPending {
                let payload = match &report.approval {
                    Some(approval) => pending_response_payload(approval),
                    None => json!({
                        "runtime": FOUNDATION,
                        "status": "approval_pending",
                        "done": false,
                        "success": false,
                        "pending": true,
                        "error": "approval_pending",
                        "reason": "approval_pending",
                    }),
                };
                return (StatusCode::PRECONDITION_REQUIRED, Json(payload)).into_response();
            }
            let payload = report_payload(&report, cfg);
            if wants_sse {
                let line = format!("data: {}\n\n", serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into()));
                return Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .header(header::CACHE_CONTROL, "no-cache")
                    .body(axum::body::Body::from(line))
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            }
            (StatusCode::OK, Json(payload)).into_response()
        }
        Err(e) => (e.status(), Json(e.body())).into_response(),
    }
}

/// Explicit continuation of exactly one pending Critical tool call. Only
/// `request_id` is accepted from the caller; the original tool, normalized
/// params, caller credential and handle remain in Anaphase process memory.
pub async fn http_approval_resume(_cfg: &Config, body: Value) -> Response {
    let obj = match body.as_object() {
        Some(obj) => obj,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "runtime": FOUNDATION,
                    "done": false,
                    "success": false,
                    "resumed": false,
                    "executed": false,
                    "error": "bad_request",
                    "detail": "approval resume expects a JSON object with only request_id",
                })),
            )
                .into_response();
        }
    };
    if obj.len() != 1 || !obj.contains_key("request_id") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "runtime": FOUNDATION,
                "done": false,
                "success": false,
                "resumed": false,
                "executed": false,
                "error": "bad_request",
                "detail": "approval resume accepts only request_id; tool, params and handle are retained in memory",
            })),
        )
            .into_response();
    }
    let request_id = match obj.get("request_id").and_then(Value::as_str) {
        Some(id) => id.trim(),
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "runtime": FOUNDATION,
                    "done": false,
                    "success": false,
                    "resumed": false,
                    "executed": false,
                    "error": "bad_request",
                    "detail": "request_id must be a non-empty string",
                })),
            )
                .into_response();
        }
    };
    if request_id.is_empty() || request_id.len() > 256 || request_id.chars().any(|c| c.is_control()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "runtime": FOUNDATION,
                "done": false,
                "success": false,
                "resumed": false,
                "executed": false,
                "error": "bad_request",
                "detail": "request_id is invalid",
            })),
        )
            .into_response();
    }
    let registry = global_approval_registry();
    approval_resume_response(resume_pending(&registry, request_id).await)
}

/// Map a resume outcome to its HTTP contract. A tool execution whose journal
/// write failed is not a success: it stays `executed=true` with the tool
/// result intact, but returns HTTP 500 and `success=false` so an unrecorded
/// local audit trail can never look like a green completion.
fn approval_resume_response(outcome: ResumeOutcome) -> Response {
    match outcome {
        ResumeOutcome::Pending { presentation } => {
            (StatusCode::PRECONDITION_REQUIRED, Json(pending_response_payload(&presentation))).into_response()
        }
        ResumeOutcome::Executed { tool, request_id, response, period_id, journal_path, journal_error } => {
            let tool_ok = response.ok;
            let journal_failed = journal_error.is_some();
            let success = tool_ok && !journal_failed;
            let status = if journal_failed { "approval_resume_journal_failed" } else if tool_ok { "tool_completed" } else { "tool_failed" };
            let mut payload = json!({
                "runtime": FOUNDATION,
                "status": status,
                "done": false,
                "success": success,
                "ok": success,
                "resumed": true,
                "executed": true,
                "pending": false,
                "tool": tool,
                "request_id": request_id,
                "period_id": period_id,
                "journal_path": journal_path,
                "result": {
                    "ok": response.ok,
                    "data": response.data,
                    "error": response.error,
                    "duration_ms": response.duration_ms,
                },
            });
            if journal_failed {
                if let Some(err) = journal_error {
                    payload["journal_error"] = json!(err);
                }
                payload["error"] = json!("approval_resume_journal_failed");
            } else if !tool_ok {
                payload["error"] = json!("tool_failed");
            }
            let http_status = if journal_failed { StatusCode::INTERNAL_SERVER_ERROR } else { StatusCode::OK };
            (http_status, Json(payload)).into_response()
        }
        ResumeOutcome::Failed { error_code, detail, tool, request_id, executed } => {
            let status = match error_code.as_str() {
                "tentacle_approval_denied" | "tentacle_execution_frozen" => StatusCode::FORBIDDEN,
                "tentacle_approval_unavailable" | "tentacle_security_state_unavailable" => StatusCode::SERVICE_UNAVAILABLE,
                "tentacle_approval_protocol_error" => StatusCode::BAD_GATEWAY,
                "approval_resume_journal_failed" => StatusCode::INTERNAL_SERVER_ERROR,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            let mut payload = json!({
                "runtime": FOUNDATION,
                "status": error_code,
                "done": false,
                "success": false,
                "ok": false,
                "resumed": true,
                "executed": executed,
                "pending": false,
                "error": error_code,
                "detail": detail,
                "request_id": request_id,
            });
            if let Some(tool) = tool {
                payload["tool"] = json!(tool);
            }
            (status, Json(payload)).into_response()
        }
        ResumeOutcome::NotResumable { error_code, detail, request_id } => {
            let status = if error_code == "approval_continuation_unknown" { StatusCode::NOT_FOUND } else { StatusCode::CONFLICT };
            (
                status,
                Json(json!({
                    "runtime": FOUNDATION,
                    "status": error_code,
                    "done": false,
                    "success": false,
                    "ok": false,
                    "resumed": false,
                    "executed": false,
                    "pending": false,
                    "error": error_code,
                    "detail": detail,
                    "request_id": request_id,
                })),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod approval_hint_tests {
    use super::{approval_resume_response, ResumeOutcome};
    use crate::runtime::action::ActionResponse;
    use crate::runtime::approval::operator_command;
    use axum::http::StatusCode;
    use axum::response::Response;
    use serde_json::{json, Value};

    async fn response_parts(resp: Response) -> (u16, Value) {
        let status = resp.status().as_u16();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[test]
    fn operator_command_quotes_unsafe_paths_and_matches_plain_paths() {
        assert_eq!(
            operator_command("/opt/helix/tentacle-operator", Some("/tmp/security-state")),
            "/opt/helix/tentacle-operator --security-state-dir /tmp/security-state"
        );
        assert_eq!(
            operator_command("/opt/helix/tentacle-operator", Some("/tmp/space dir")),
            "/opt/helix/tentacle-operator --security-state-dir '/tmp/space dir'"
        );
        assert_eq!(
            operator_command("/opt/helix tools/tentacle-operator", Some("/tmp/space dir")),
            "'/opt/helix tools/tentacle-operator' --security-state-dir '/tmp/space dir'"
        );
        assert!(operator_command("/opt/helix/tentacle-operator", None).contains("<security-state-dir>"));
    }

    #[tokio::test]
    async fn post_execution_journal_failure_is_http_500_but_preserves_executed_result() {
        let resp = ActionResponse { ok: true, data: r#"{"applied":"alpha"}"#.into(), error: String::new(), duration_ms: 7 };
        let outcome = ResumeOutcome::Executed {
            tool: "approval_probe".into(),
            request_id: "req_alpha".into(),
            response: resp,
            period_id: "run-test".into(),
            journal_path: "/tmp/run-test.events.jsonl".into(),
            journal_error: Some("approval_resumed_event: journal opened read-only".into()),
        };
        let (status, body) = response_parts(approval_resume_response(outcome)).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR.as_u16(), "{body}");
        assert_eq!(body["executed"], true, "{body}");
        assert_eq!(body["success"], false, "{body}");
        assert_eq!(body["ok"], false, "{body}");
        assert_eq!(body["status"], "approval_resume_journal_failed", "{body}");
        assert_eq!(body["error"], "approval_resume_journal_failed", "{body}");
        assert_eq!(body["result"]["ok"], true, "{body}");
        assert_eq!(body["result"]["data"], json!(r#"{"applied":"alpha"}"#), "{body}");
        assert!(body["journal_error"].as_str().unwrap_or("").contains("journal opened read-only"), "{body}");
    }

    #[tokio::test]
    async fn executed_without_journal_error_remains_http_200_success() {
        let resp = ActionResponse { ok: true, data: r#"{"applied":"alpha"}"#.into(), error: String::new(), duration_ms: 7 };
        let outcome = ResumeOutcome::Executed {
            tool: "approval_probe".into(),
            request_id: "req_alpha".into(),
            response: resp,
            period_id: "run-test".into(),
            journal_path: "/tmp/run-test.events.jsonl".into(),
            journal_error: None,
        };
        let (status, body) = response_parts(approval_resume_response(outcome)).await;
        assert_eq!(status, StatusCode::OK.as_u16(), "{body}");
        assert_eq!(body["executed"], true, "{body}");
        assert_eq!(body["success"], true, "{body}");
        assert_eq!(body["status"], "tool_completed", "{body}");
    }
}
#[cfg(test)]
mod selector_tests {
    use super::{parse_runtime_mode, RuntimeKind};

    #[test]
    fn runtime_switch_defaults_to_foundation_and_rejects_unknown_values() {
        assert_eq!(parse_runtime_mode(None), Ok(RuntimeKind::Foundation));
        assert_eq!(parse_runtime_mode(Some("")), Ok(RuntimeKind::Foundation));
        assert_eq!(parse_runtime_mode(Some("  ")), Ok(RuntimeKind::Foundation));
        assert_eq!(parse_runtime_mode(Some("legacy")), Ok(RuntimeKind::Legacy));
        assert_eq!(parse_runtime_mode(Some("old")), Ok(RuntimeKind::Legacy));
        assert_eq!(parse_runtime_mode(Some("foundation")), Ok(RuntimeKind::Foundation));
        assert_eq!(parse_runtime_mode(Some("kernel")), Ok(RuntimeKind::Foundation));
        assert!(parse_runtime_mode(Some("auto")).is_err());
    }
}
