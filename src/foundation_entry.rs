//! Explicit Foundation runtime switch and the real HTTP `/v1/chat` main-path
//! assembly. Legacy `run_cycle`/`pipeline` stay untouched and remain the
//! default; `--runtime foundation` or `ANAPHASE_RUNTIME=foundation` opts in.
//! When opted in, every failure returns on the foundation path (no fallback).

use crate::adapters::http_reasoning::HttpReasoningAdapter;
use crate::adapters::mind::GrpcMindAdapter;
use crate::adapters::safety_audit::HttpSafetyAudit;
use crate::adapters::security_gate::{gate_url, HttpSecurityGate, DEFAULT_GATE_TIMEOUT, GATE_TOKEN_ENV};
use crate::adapters::tentacle::{GrpcTentacleAdapter, TentacleCallerCredential};
use crate::config::{AnaphaseConfig, Config};
use crate::kernel::{IdentityObservation, JobStatus, RouteObservation};
use crate::ledger::Clock;
use crate::model_preference;
use crate::model_routing::{resolve_turn_route, RouteAudit, RouteSlot};
use crate::runtime::{conversation_history, inspect_period, Continuation, ControlChain, FoundationRuntime, RoutePort, TentacleAction, TaskRequest, TaskReport};
use crate::trace::Redaction;
use async_trait::async_trait;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const RUNTIME_ENV: &str = "ANAPHASE_RUNTIME";
const LEGACY: &str = "legacy";
const FOUNDATION: &str = "foundation";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeKind { Legacy, Foundation }

pub fn parse_runtime_mode(raw: Option<&str>) -> Result<RuntimeKind, String> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("legacy") | Some("old") => Ok(RuntimeKind::Legacy),
        Some("foundation") | Some("kernel") => Ok(RuntimeKind::Foundation),
        Some(other) => Err(format!("unknown runtime mode {other:?}; expected legacy or foundation")),
    }
}

pub fn validate_runtime_mode() -> Result<RuntimeKind, String> {
    parse_runtime_mode(std::env::var(RUNTIME_ENV).ok().as_deref())
}

pub fn runtime_kind() -> RuntimeKind {
    validate_runtime_mode().unwrap_or(RuntimeKind::Legacy)
}

pub fn is_foundation_mode() -> bool {
    runtime_kind() == RuntimeKind::Foundation
}

pub fn runtime_info() -> Value {
    let kind = runtime_kind();
    json!({
        "runtime": if kind == RuntimeKind::Foundation { FOUNDATION } else { LEGACY },
        "modes": [LEGACY, FOUNDATION],
        "switch": "--runtime foundation | ANAPHASE_RUNTIME=foundation",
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
                obj.insert("missing_kernel_payload".into(), json!(info.reason.as_deref().map(|r| r.contains("MissingKernelPayload")).unwrap_or(false)));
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
            ChatError::BadRequest(d) => { out["error"] = json!("bad_request"); out["detail"] = json!(d); }
            ChatError::Unavailable(d) => { out["error"] = json!("foundation_unavailable"); out["detail"] = json!(d); }
            ChatError::Internal(d) => { out["error"] = json!("foundation_internal_error"); out["detail"] = json!(d); }
            ChatError::Conflict { code, detail, period_id } => {
                out["error"] = json!(code);
                out["detail"] = json!(detail);
                out["legacy_read_only"] = json!(code == "legacy_read_only");
                if let Some(p) = period_id { out["period_id"] = json!(p); }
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
}

#[async_trait]
impl RoutePort for ConfigRoutePort {
    async fn resolve(&self, input: &str, period_id: &str) -> RouteObservation {
        let pref = match model_preference::adopt_draft(&self.events_dir, period_id) {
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
    }
}

fn failure_observation(mode: &str, policy: &str, error: String) -> RouteObservation {
    RouteObservation { mode: mode.into(), policy: policy.into(), supplier_id: None, model_id: None, endpoint: None, ok: false, error: Some(error), reason: None }
}

fn required<'a>(value: &'a Option<String>, name: &str) -> Result<&'a str, ChatError> {
    value.as_deref().map(str::trim).filter(|s| !s.is_empty())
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
        Ok(Resolved::None) => Err(ChatError::Conflict {
            code: "parent_not_found".into(),
            detail: not_found_error(key).to_string(),
            period_id: None,
        }),
        Err(e) => Err(ChatError::Conflict {
            code: "parent_resolution_failed".into(),
            detail: format!("resolve parent job_id {key:?}: {e}"),
            period_id: None,
        }),
    }
}

async fn run_chat(cfg: &Config, input: &str, parent_job: Option<&str>, labels: BTreeMap<String, String>) -> Result<TaskReport, ChatError> {
    let acfg = &cfg.anaphase;
    let events_dir = required(&acfg.session_events_path, "session_events_path")?;
    let mind_ep = required(&acfg.mind_endpoint, "mind_endpoint")?;
    let tentacle_ep = required(&acfg.tentacle_endpoint, "tentacle_endpoint")?;
    let reasoning_ep = required(&acfg.reasoning_endpoint, "reasoning_endpoint")?;
    let tuck_ep = required(&acfg.tuck_endpoint, "tuck_endpoint")?;
    let _ = reasoning_ep;
    let tentacle_credential = TentacleCallerCredential::from_env()
        .map_err(|e| ChatError::Unavailable(format!("tentacle_unavailable: {e}")))?;

    let mut continuation: Option<Continuation> = None;
    if let Some(key) = parent_job.map(str::trim).filter(|s| !s.is_empty()) {
        let period_id = resolve_parent_period(events_dir, key)?;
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
    // rejection is fatal here, before Tuck, Mind, LLM, safety audit or any
    // tool side effect (parent validation above stays side-effect free).
    let identity = crate::identity_prompt::build_identity_block(cfg).await;
    if let Some(err) = identity.tentacle_auth_failure.as_deref() {
        return Err(ChatError::Unavailable(format!(
            "tentacle_unavailable: tentacle_caller_key_rejected: {err}"
        )));
    }
    let identity_observation = IdentityObservation {
        degraded: identity.degraded.clone(),
        identity_chars: identity.text.chars().count(),
        tool_count: identity.tools.len(),
        tools: identity.tools.clone(),
    };

    crate::health::gate_ok(acfg).map_err(|e| ChatError::Unavailable(format!("tuck_unreachable: {e}")))?;

    let mind = GrpcMindAdapter::new(mind_ep, Default::default()).await
        .map_err(|e| ChatError::Unavailable(format!("mind_unavailable: {e}")))?;
    let tentacle = GrpcTentacleAdapter::new(tentacle_ep, tentacle_credential).await
        .map_err(|e| ChatError::Unavailable(format!("tentacle_unavailable: {e}")))?;
    let slot: RouteSlot = Arc::new(RwLock::new(None));
    let reason = HttpReasoningAdapter::new(acfg, Some(identity.text.clone())).with_route_slot(slot.clone());
    let gate_u = gate_url(Some(tuck_ep), std::env::var("ANAPHASE_SECURITY_GATE_URL").ok().as_deref())
        .ok_or_else(|| ChatError::Unavailable("security gate URL is not configured".into()))?;
    let gate = HttpSecurityGate::with_token(&gate_u, DEFAULT_GATE_TIMEOUT, std::env::var(GATE_TOKEN_ENV).ok());
    let control = ControlChain {
        route: Some(Arc::new(ConfigRoutePort { cfg: acfg.clone(), events_dir: events_dir.into(), slot })),
        hitl: crate::hitl::HITLApprover::default(),
        safety: Arc::new(HttpSafetyAudit::from_env()),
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
    ).with_control(control).with_identity_observation(identity_observation);
    runtime.run_task_with_continuation(TaskRequest { input: input.to_string() }, continuation).await.map_err(|e| match e {
        crate::runtime::RuntimeError::InvalidTask(m) => ChatError::BadRequest(m),
        other => ChatError::Internal(other.to_string()),
    })
}

fn report_payload(report: &TaskReport, cfg: &Config) -> Value {
    let done = report.status == JobStatus::Completed;
    let route = report.route.clone();
    let model = route.as_ref().and_then(|r| r.model_id.clone()).or_else(|| cfg.anaphase.reasoning_model.clone());
    let memory = report.memory_summary.clone().unwrap_or_else(|| crate::run_cycle::memory_summary(&[], &[]));
    let period_id = report.period_id.clone();
    json!({
        "runtime": FOUNDATION,
        "done": done,
        "success": done,
        "impasse": false,
        "reason": report.failure_reason.clone().unwrap_or_else(|| "completed".to_string()),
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
    })
}

pub async fn http_chat(cfg: &Config, input: &str, parent_job: Option<&str>, labels: Option<Value>, headers: &HeaderMap) -> Response {
    let wants_sse = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok())
        .map(|v| v.to_ascii_lowercase().contains("text/event-stream")).unwrap_or(false);
    let labels = match parse_labels(labels) {
        Ok(l) => l,
        Err(e) => return (e.status(), Json(e.body())).into_response(),
    };
    match run_chat(cfg, input, parent_job, labels).await {
        Ok(report) => {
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
#[cfg(test)]
mod selector_tests {
    use super::{parse_runtime_mode, RuntimeKind};

    #[test]
    fn runtime_switch_defaults_to_legacy_and_rejects_unknown_values() {
        assert_eq!(parse_runtime_mode(None), Ok(RuntimeKind::Legacy));
        assert_eq!(parse_runtime_mode(Some("")), Ok(RuntimeKind::Legacy));
        assert_eq!(parse_runtime_mode(Some("legacy")), Ok(RuntimeKind::Legacy));
        assert_eq!(parse_runtime_mode(Some("foundation")), Ok(RuntimeKind::Foundation));
        assert_eq!(parse_runtime_mode(Some("kernel")), Ok(RuntimeKind::Foundation));
        assert!(parse_runtime_mode(Some("auto")).is_err());
    }
}
