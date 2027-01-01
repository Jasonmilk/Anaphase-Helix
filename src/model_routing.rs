//! Turn-level model routing: FlowModus makes the pure route decision; Anaphase
//! keeps the single configured credential and pins the chosen endpoint/model
//! for one Turn (all Steps in that cognitive period reuse it).
//!
//! Boundary facts:
//! - FlowModus is a pure decision surface (`GET /api/contract`, `POST /api/route`).
//! - Anaphase never sends `reasoning_api_key` to FlowModus and never calls a
//!   supplier endpoint that differs from the configured credential endpoint.
//! - Any failure is named and stops the Turn; there is no silent fallback to the
//!   previous/default model when a preference exists.

use serde::{Deserialize, Serialize};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use crate::config::AnaphaseConfig;
use crate::model_preference::{ModelPreference, PreferenceRecord};

/// The route the HTTP reasoning adapter must use for the pinned Turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveModel {
    pub endpoint: String,
    pub model: String,
    pub supplier_id: Option<String>,
    pub policy: String,
    pub contract_digest: Option<String>,
}

pub type RouteSlot = Arc<RwLock<Option<ActiveModel>>>;

/// Auditable per-Turn route record (`assistant/model_route` uploads this).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RouteAudit {
    pub mode: String,
    pub group_id: Option<String>,
    pub target_supplier_id: Option<String>,
    pub target_model_id: Option<String>,
    pub policy: String,
    pub contract_digest: Option<String>,
    pub supplier_id: Option<String>,
    pub model_id: Option<String>,
    pub allowed_supplier_ids: Vec<String>,
    pub endpoint_url: Option<String>,
    pub preference_updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_endpoint_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_binding: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowlist_version: Option<String>,
    #[serde(default)]
    pub route_call: bool,
    pub ok: bool,
    pub error: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedRoute {
    pub active: ActiveModel,
    pub audit: RouteAudit,
    pub model_window_tokens: Option<u32>,
    pub model_output_reserve_tokens: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct TurnRouteOutcome {
    pub decision: Result<ResolvedRoute, String>,
    pub audit: RouteAudit,
}

#[derive(Debug, Clone, Deserialize)]
struct ContractResponse {
    #[serde(default)]
    registry_digest: String,
    #[serde(default)]
    models: Vec<ContractModel>,
}

#[derive(Debug, Clone, Deserialize)]
struct ContractModel {
    supplier_id: String,
    model_id: String,
    #[serde(default)]
    supplier_base_url: Option<String>,
    #[serde(default)]
    capabilities: Option<ContractCapabilities>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct ContractCapabilities {
    #[serde(default)]
    context_window: Option<u64>,
    #[serde(default)]
    max_output_tokens: Option<u64>,
}

/// FlowModus returns `group: null` for manual/auto, a string in v1 mocks, or
/// an object `{id, display_name}` for group routes. Accept all three; only the
/// stable id is carried into the audit.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum RouteGroupRef {
    Name(String),
    Info { id: String },
}

impl RouteGroupRef {
    fn id(&self) -> &str {
        match self {
            RouteGroupRef::Name(s) => s,
            RouteGroupRef::Info { id } => id,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct RouteResponse {
    #[serde(default)]
    contract_digest: String,
    supplier_id: String,
    model_id: String,
    #[serde(default)]
    endpoint_url: String,
    #[serde(default)]
    policy: String,
    #[serde(default)]
    group: Option<RouteGroupRef>,
    #[serde(default)]
    reason: Option<String>,
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(4))
        .pool_max_idle_per_host(0)
        // FlowModus is local infrastructure; never send its loopback/admin
        // requests through an ambient proxy.
        .no_proxy()
        .build()
        .map_err(|e| format!("build route client: {e}"))
}

fn normalize_endpoint(s: &str) -> &str {
    s.trim().trim_end_matches('/')
}

async fn fetch_contract(client: &reqwest::Client, base: &str) -> Result<ContractResponse, String> {
    let url = format!("{}/api/contract", normalize_endpoint(base));
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("flowmodus_unreachable: GET {url}: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| format!("read contract response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "flowmodus_contract_error: HTTP {} from {url}",
            status.as_u16()
        ));
    }
    serde_json::from_str(&text).map_err(|e| format!("flowmodus_contract_invalid: {e}"))
}

/// Resolve the single supplier whose endpoint matches the configured credential.
fn available_supplier(
    cfg: &AnaphaseConfig,
    contract: &ContractResponse,
) -> Result<String, String> {
    let has_key = cfg
        .reasoning_api_key
        .as_deref()
        .map(|k| !k.trim().is_empty())
        .unwrap_or(false);
    if !has_key {
        return Err("reasoning_credential_missing: reasoning_api_key is not configured".into());
    }
    let endpoint = cfg
        .reasoning_endpoint
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "reasoning_endpoint is not configured".to_string())?;
    let endpoint_norm = normalize_endpoint(endpoint);

    if let Some(declared) = cfg.reasoning_supplier_id.as_deref().filter(|s| !s.trim().is_empty()) {
        let matches = contract.models.iter().any(|m| {
            m.supplier_id == declared
                && m.supplier_base_url
                    .as_deref()
                    .map(|u| normalize_endpoint(u) == endpoint_norm)
                    .unwrap_or(false)
        });
        if !matches {
            return Err(format!(
                "supplier_endpoint_mismatch: reasoning_supplier_id `{declared}` is not declared at the configured reasoning_endpoint in the FlowModus contract"
            ));
        }
        return Ok(declared.to_string());
    }

    let mut suppliers: Vec<String> = contract
        .models
        .iter()
        .filter(|m| {
            m.supplier_base_url
                .as_deref()
                .map(|u| normalize_endpoint(u) == endpoint_norm)
                .unwrap_or(false)
        })
        .map(|m| m.supplier_id.clone())
        .collect();
    suppliers.sort();
    suppliers.dedup();
    match suppliers.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(format!(
            "supplier_unavailable: no supplier in the FlowModus contract matches reasoning_endpoint {endpoint_norm}"
        )),
        many => Err(format!(
            "supplier_ambiguous: endpoint {endpoint_norm} matches multiple suppliers {many:?}; set reasoning_supplier_id"
        )),
    }
}

fn capabilities_for(
    contract: &ContractResponse,
    supplier_id: &str,
    model_id: &str,
) -> (Option<u32>, Option<u32>, bool) {
    let mut found = false;
    let mut window = None;
    let mut reserve = None;
    for m in contract
        .models
        .iter()
        .filter(|m| m.supplier_id == supplier_id && m.model_id == model_id)
    {
        found = true;
        if let Some(caps) = &m.capabilities {
            if window.is_none() {
                window = caps.context_window.and_then(|v| {
                    if v > 0 { u32::try_from(v).ok() } else { None }
                });
            }
            if reserve.is_none() {
                reserve = caps.max_output_tokens.and_then(|v| {
                    if v > 0 { u32::try_from(v).ok() } else { None }
                });
            }
        }
    }
    (window, reserve, found)
}

fn build_route_body(
    pref: &ModelPreference,
    user_input: &str,
    allowed_supplier_ids: &[String],
) -> Result<serde_json::Value, String> {
    let requirements = serde_json::json!({
        "allowed_supplier_ids": allowed_supplier_ids,
    });
    match pref {
        ModelPreference::Auto => {
            if user_input.trim().is_empty() {
                return Err("auto route requires a non-empty real user query".into());
            }
            Ok(serde_json::json!({
                "mode": "auto",
                "query": user_input,
                "requirements": requirements,
            }))
        }
        ModelPreference::Manual { supplier_id, model_id } => {
            if supplier_id.trim().is_empty() || model_id.trim().is_empty() {
                return Err("manual route requires supplier_id and model_id".into());
            }
            Ok(serde_json::json!({
                "mode": "manual",
                "manual": { "supplier_id": supplier_id, "model_id": model_id },
                "requirements": requirements,
            }))
        }
        ModelPreference::Group { group_id } => {
            if group_id.trim().is_empty() {
                return Err("group route requires a non-empty group_id".into());
            }
            Ok(serde_json::json!({
                "mode": "group",
                "group_id": group_id,
                "requirements": requirements,
            }))
        }
    }
}

fn parse_route_error(status: reqwest::StatusCode, text: &str) -> String {
    let parsed = serde_json::from_str::<serde_json::Value>(text).ok();
    let err = parsed.as_ref().and_then(|v| v.get("error"));
    let ty = err
        .and_then(|e| e.get("type"))
        .and_then(|v| v.as_str())
        .unwrap_or("route_error");
    let msg = err
        .and_then(|e| e.get("message"))
        .and_then(|v| v.as_str())
        .unwrap_or(text.trim());
    format!("route_failed (HTTP {}): {ty}: {msg}", status.as_u16())
}

fn failure_audit(
    pref: Option<&PreferenceRecord>,
    mode: &str,
    policy: &str,
    allowed: Vec<String>,
    error: String,
) -> TurnRouteOutcome {
    let (group_id, target_supplier_id, target_model_id) = match pref {
        Some(p) => (
            p.group_id.clone(),
            p.supplier_id.clone(),
            p.model_id.clone(),
        ),
        None => (None, None, None),
    };
    let audit = RouteAudit {
        mode: mode.to_string(),
        group_id,
        target_supplier_id,
        target_model_id,
        policy: policy.to_string(),
        contract_digest: None,
        supplier_id: None,
        model_id: None,
        allowed_supplier_ids: allowed,
        endpoint_url: None,
        preference_updated_at: pref.map(|p| p.updated_at.clone()),
        upstream_endpoint_url: None,
        route_binding: None,
        allowlist_version: None,
        route_call: false,
        ok: false,
        error: Some(error.clone()),
        reason: None,
    };
    TurnRouteOutcome {
        decision: Err(error),
        audit,
    }
}

fn preference_mode(pref: &ModelPreference) -> (&'static str, &'static str) {
    match pref {
        ModelPreference::Auto => ("auto", "auto_text_pipeline"),
        ModelPreference::Manual { .. } => ("manual", "manual_exact"),
        ModelPreference::Group { .. } => ("group", "group_priority_weight"),
    }
}

/// Resolve the decision for one Turn. Binding dispatch:
/// - `direct` (default/empty): existing ADR-0056 behavior, unchanged.
/// - `tuck`: per-Turn FlowModus route inside the declared allowlist + strict
///   Tuck endpoint binding (anaphase:ADR-0061).
pub async fn resolve_turn_route(
    cfg: &AnaphaseConfig,
    pref: Option<&PreferenceRecord>,
    user_input: &str,
) -> TurnRouteOutcome {
    match crate::route_binding::binding_plan(cfg) {
        Ok(Some(plan)) => resolve_turn_route_tuck_with_plan(cfg, &plan, pref, user_input).await,
        Ok(None) => resolve_turn_route_direct(cfg, pref, user_input).await,
        Err(e) => {
            let mut out = failure_audit(pref, "unknown", "none", vec![], e);
            out.audit.route_binding = Some(crate::route_binding::BINDING_TUCK.to_string());
            out
        }
    }
}

/// Tuck-bound per-Turn resolution entry point (public for targeted tests).
pub async fn resolve_turn_route_tuck(
    cfg: &AnaphaseConfig,
    pref: Option<&PreferenceRecord>,
    user_input: &str,
) -> TurnRouteOutcome {
    match crate::route_binding::binding_plan(cfg) {
        Ok(Some(plan)) => resolve_turn_route_tuck_with_plan(cfg, &plan, pref, user_input).await,
        Ok(None) => failure_audit(
            pref,
            "unknown",
            "none",
            vec![],
            "route_binding_not_tuck: reasoning_route_binding is direct".into(),
        ),
        Err(e) => {
            let mut out = failure_audit(pref, "unknown", "none", vec![], e);
            out.audit.route_binding = Some(crate::route_binding::BINDING_TUCK.to_string());
            out
        }
    }
}

fn stamp_tuck_binding(
    mut outcome: TurnRouteOutcome,
    plan: &crate::route_binding::TuckBindingPlan,
    route_call: bool,
) -> TurnRouteOutcome {
    outcome.audit.route_binding = Some(crate::route_binding::BINDING_TUCK.to_string());
    outcome.audit.allowlist_version = Some(plan.allowlist_version.clone());
    outcome.audit.allowed_supplier_ids = plan.allowlist.clone();
    outcome.audit.route_call = route_call;
    outcome
}

async fn resolve_turn_route_direct(
    cfg: &AnaphaseConfig,
    pref: Option<&PreferenceRecord>,
    user_input: &str,
) -> TurnRouteOutcome {
    let model = cfg.reasoning_model.clone().unwrap_or_default();
    let endpoint = cfg.reasoning_endpoint.clone().unwrap_or_default();

    let Some(record) = pref else {
        // Default path: fixed model from config, no FlowModus route call.
        let mut audit = RouteAudit {
            mode: "default".into(),
            group_id: None,
            target_supplier_id: None,
            target_model_id: Some(model.clone()),
            policy: "config_default".into(),
            contract_digest: None,
            supplier_id: None,
            model_id: Some(model.clone()),
            allowed_supplier_ids: Vec::new(),
            endpoint_url: if endpoint.trim().is_empty() { None } else { Some(endpoint.clone()) },
            preference_updated_at: None,
            upstream_endpoint_url: None,
            route_binding: None,
            allowlist_version: None,
            route_call: false,
            ok: true,
            error: None,
            reason: Some("no model preference; configured default model".into()),
        };
        let mut window = None;
        let mut reserve = None;
        if let Some(base) = cfg.flowmodus_contract_endpoint.as_deref().filter(|s| !s.trim().is_empty()) {
            match client() {
                Ok(c) => match fetch_contract(&c, base).await {
                    Ok(contract) => {
                        if let Ok(supplier) = available_supplier(cfg, &contract) {
                            let (w, r, found) = capabilities_for(&contract, &supplier, &model);
                            if found {
                                audit.supplier_id = Some(supplier);
                                audit.allowed_supplier_ids = vec![audit.supplier_id.clone().unwrap_or_default()];
                                if !contract.registry_digest.is_empty() {
                                    audit.contract_digest = Some(contract.registry_digest.clone());
                                }
                                window = w;
                                reserve = r;
                            } else {
                                audit.reason = Some(format!(
                                    "no model preference; configured default model `{model}` not found for supplier `{supplier}` in contract"
                                ));
                            }
                        } else {
                            audit.reason = Some("no model preference; configured default model (supplier credentials/endpoint not resolvable from contract)".into());
                        }
                    }
                    Err(e) => {
                        audit.reason = Some(format!(
                            "no model preference; configured default model (FlowModus contract unavailable: {e})"
                        ));
                    }
                },
                Err(e) => audit.reason = Some(format!("no model preference; configured default model ({e})")),
            }
        }
        let active = ActiveModel {
            endpoint,
            model: model.clone(),
            supplier_id: audit.supplier_id.clone(),
            policy: "config_default".into(),
            contract_digest: audit.contract_digest.clone(),
        };
        return TurnRouteOutcome {
            decision: Ok(ResolvedRoute {
                active,
                audit: audit.clone(),
                model_window_tokens: window,
                model_output_reserve_tokens: reserve,
            }),
            audit,
        };
    };

    // A preference exists: every failure below is explicit — never fall back.
    let pref = match record.to_preference() {
        Ok(p) => p,
        Err(e) => return failure_audit(Some(record), "unknown", "none", vec![], format!("model_preference_invalid: {e}")),
    };
    let (mode, policy) = preference_mode(&pref);
    let Some(base) = cfg.flowmodus_contract_endpoint.as_deref().filter(|s| !s.trim().is_empty()) else {
        return failure_audit(
            Some(record),
            mode,
            policy,
            vec![],
            "flowmodus_contract_endpoint_not_configured: cannot validate model preference".into(),
        );
    };
    let c = match client() {
        Ok(c) => c,
        Err(e) => return failure_audit(Some(record), mode, policy, vec![], e),
    };
    let contract = match fetch_contract(&c, base).await {
        Ok(v) => v,
        Err(e) => return failure_audit(Some(record), mode, policy, vec![], e),
    };
    let supplier = match available_supplier(cfg, &contract) {
        Ok(s) => s,
        Err(e) => return failure_audit(Some(record), mode, policy, vec![], e),
    };
    let allowed = vec![supplier.clone()];

    if let ModelPreference::Manual { supplier_id, .. } = &pref {
        if supplier_id != &supplier {
            return failure_audit(
                Some(record),
                mode,
                policy,
                allowed,
                format!(
                    "manual_model_ineligible: supplier `{supplier_id}` has no credential/endpoint in this Anaphase instance (available: `{supplier}`)"
                ),
            );
        }
    }

    let body = match build_route_body(&pref, user_input, &allowed) {
        Ok(b) => b,
        Err(e) => return failure_audit(Some(record), mode, policy, allowed, format!("invalid_route_request: {e}")),
    };
    let url = format!("{}/api/route", normalize_endpoint(base));
    let resp = match c.post(&url).json(&body).send().await {
        Ok(r) => r,
        Err(e) => {
            return failure_audit(
                Some(record),
                mode,
                policy,
                allowed,
                format!("flowmodus_unreachable: POST {url}: {e}"),
            )
        }
    };
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let err = parse_route_error(status, &text);
        return failure_audit(Some(record), mode, policy, allowed, err);
    }
    let route: RouteResponse = match serde_json::from_str(&text) {
        Ok(r) => r,
        Err(e) => {
            return failure_audit(
                Some(record),
                mode,
                policy,
                allowed,
                format!("route_response_invalid: {e}"),
            )
        }
    };

    // Bind capability lookup to the exact contract snapshot named by the route.
    let mut contract = contract;
    if route.contract_digest != contract.registry_digest {
        match fetch_contract(&c, base).await {
            Ok(fresh) if fresh.registry_digest == route.contract_digest => contract = fresh,
            Ok(_) => {
                return failure_audit(
                    Some(record),
                    mode,
                    policy,
                    allowed,
                    format!(
                        "contract_digest_mismatch: route returned {} but contract changed during resolution",
                        route.contract_digest
                    ),
                )
            }
            Err(e) => {
                return failure_audit(
                    Some(record),
                    mode,
                    policy,
                    allowed,
                    format!("contract_digest_refresh_failed: {e}"),
                )
            }
        }
    }

    if route.supplier_id != supplier {
        return failure_audit(
            Some(record),
            mode,
            policy,
            allowed.clone(),
            format!(
                "route_violated_supplier_constraint: route returned `{}` but only `{supplier}` is credentialed",
                route.supplier_id
            ),
        );
    }
    let endpoint_norm = normalize_endpoint(&endpoint);
    if endpoint_norm.is_empty() || normalize_endpoint(&route.endpoint_url) != endpoint_norm {
        return failure_audit(
            Some(record),
            mode,
            policy,
            allowed,
            format!(
                "endpoint_mismatch: route selected `{}` for supplier `{}`, but this Anaphase credential is bound to `{endpoint_norm}`",
                route.endpoint_url, route.supplier_id
            ),
        );
    }

    let (window, reserve, found) = capabilities_for(&contract, &route.supplier_id, &route.model_id);
    let _ = found;
    let resolved = ResolvedRoute {
        active: ActiveModel {
            endpoint: route.endpoint_url.clone(),
            model: route.model_id.clone(),
            supplier_id: Some(route.supplier_id.clone()),
            policy: route.policy.clone(),
            contract_digest: Some(route.contract_digest.clone()),
        },
        audit: RouteAudit {
            mode: mode.to_string(),
            group_id: route.group.as_ref().map(|g| g.id().to_string()).or_else(|| match &pref {
                ModelPreference::Group { group_id } => Some(group_id.clone()),
                _ => None,
            }),
            target_supplier_id: match &pref {
                ModelPreference::Manual { supplier_id, .. } => Some(supplier_id.clone()),
                _ => None,
            },
            target_model_id: match &pref {
                ModelPreference::Manual { model_id, .. } => Some(model_id.clone()),
                _ => None,
            },
            policy: route.policy.clone(),
            contract_digest: Some(route.contract_digest.clone()),
            supplier_id: Some(route.supplier_id.clone()),
            model_id: Some(route.model_id.clone()),
            allowed_supplier_ids: allowed,
            endpoint_url: Some(route.endpoint_url.clone()),
            preference_updated_at: Some(record.updated_at.clone()),
            upstream_endpoint_url: None,
            route_binding: None,
            allowlist_version: None,
            route_call: true,
            ok: true,
            error: None,
            reason: route.reason.clone(),
        },
        model_window_tokens: window,
        model_output_reserve_tokens: reserve,
    };
    TurnRouteOutcome {
        decision: Ok(resolved.clone()),
        audit: resolved.audit,
    }
}

/// Tuck binding resolution (anaphase:ADR-0061).
async fn resolve_turn_route_tuck_with_plan(
    cfg: &AnaphaseConfig,
    plan: &crate::route_binding::TuckBindingPlan,
    pref: Option<&PreferenceRecord>,
    user_input: &str,
) -> TurnRouteOutcome {
    let model = cfg.reasoning_model.clone().unwrap_or_default();
    let tuck_endpoint = cfg.reasoning_endpoint.clone().unwrap_or_default();

    let Some(record) = pref else {
        // Q1: no preference => never call /api/route. Fixed configured model +
        // default tier through Tuck; contract is read for capability facts and
        // the declared default supplier base_url only.
        if model.trim().is_empty() {
            let out = failure_audit(
                None,
                "default",
                "config_default",
                plan.allowlist.clone(),
                "reasoning_model_missing: tuck default path requires reasoning_model".into(),
            );
            return stamp_tuck_binding(out, plan, false);
        }
        let mut audit = RouteAudit {
            mode: "default".into(),
            group_id: None,
            target_supplier_id: None,
            target_model_id: Some(model.clone()),
            policy: "config_default".into(),
            contract_digest: None,
            supplier_id: Some(plan.default_tier.clone()),
            model_id: Some(model.clone()),
            allowed_supplier_ids: plan.allowlist.clone(),
            endpoint_url: Some(tuck_endpoint.clone()),
            preference_updated_at: None,
            upstream_endpoint_url: None,
            route_binding: Some(crate::route_binding::BINDING_TUCK.to_string()),
            allowlist_version: Some(plan.allowlist_version.clone()),
            route_call: false,
            ok: true,
            error: None,
            reason: Some("no model preference; configured default model via Tuck default tier".into()),
        };
        let mut window = None;
        let mut reserve = None;
        if let Some(base) = cfg.flowmodus_contract_endpoint.as_deref().filter(|s| !s.trim().is_empty()) {
            match client() {
                Ok(c) => match fetch_contract(&c, base).await {
                    Ok(contract) => {
                        if !contract.registry_digest.is_empty() {
                            audit.contract_digest = Some(contract.registry_digest.clone());
                        }
                        let (w, r, found) = capabilities_for(&contract, &plan.default_tier, &model);
                        if found {
                            window = w;
                            reserve = r;
                        } else {
                            audit.reason = Some(format!(
                                "no model preference; configured default model `{model}` not found for default tier `{}` in contract",
                                plan.default_tier
                            ));
                        }
                        // Declared default supplier base_url (routing metadata only).
                        let declared = contract
                            .models
                            .iter()
                            .filter(|m| m.supplier_id == plan.default_tier)
                            .filter_map(|m| m.supplier_base_url.as_deref())
                            .map(crate::route_binding::normalize_base_url)
                            .find(|s| !s.is_empty());
                        audit.upstream_endpoint_url = declared.map(str::to_string);
                    }
                    Err(e) => {
                        audit.reason = Some(format!(
                            "no model preference; configured default model via Tuck (FlowModus contract unavailable: {e})"
                        ));
                    }
                },
                Err(e) => audit.reason = Some(format!("no model preference; configured default model ({e})")),
            }
        }
        let active = ActiveModel {
            endpoint: tuck_endpoint,
            model: model.clone(),
            supplier_id: Some(plan.default_tier.clone()),
            policy: "config_default".into(),
            contract_digest: audit.contract_digest.clone(),
        };
        return TurnRouteOutcome {
            decision: Ok(ResolvedRoute {
                active,
                audit: audit.clone(),
                model_window_tokens: window,
                model_output_reserve_tokens: reserve,
            }),
            audit,
        };
    };

    // A preference exists: every failure below is explicit — never fall back.
    let pref = match record.to_preference() {
        Ok(p) => p,
        Err(e) => {
            let out = failure_audit(Some(record), "unknown", "none", plan.allowlist.clone(), format!("model_preference_invalid: {e}"));
            return stamp_tuck_binding(out, plan, false);
        }
    };
    let (mode, policy) = preference_mode(&pref);
    let allowed = plan.allowlist.clone();
    let Some(base) = cfg.flowmodus_contract_endpoint.as_deref().filter(|s| !s.trim().is_empty()) else {
        let out = failure_audit(
            Some(record),
            mode,
            policy,
            allowed,
            "flowmodus_contract_endpoint_not_configured: cannot resolve tuck route".into(),
        );
        return stamp_tuck_binding(out, plan, false);
    };
    let c = match client() {
        Ok(c) => c,
        Err(e) => return stamp_tuck_binding(failure_audit(Some(record), mode, policy, allowed, e), plan, false),
    };
    let contract = match fetch_contract(&c, base).await {
        Ok(v) => v,
        Err(e) => return stamp_tuck_binding(failure_audit(Some(record), mode, policy, allowed, e), plan, false),
    };

    if let ModelPreference::Manual { supplier_id, model_id } = &pref {
        if !allowed.iter().any(|s| s == supplier_id) {
            let out = failure_audit(
                Some(record),
                mode,
                policy,
                allowed.clone(),
                format!("manual_model_ineligible: supplier `{supplier_id}` is not in reasoning_allowed_supplier_ids"),
            );
            return stamp_tuck_binding(out, plan, false);
        }
        if !contract.models.iter().any(|m| m.supplier_id == *supplier_id && m.model_id == *model_id) {
            let out = failure_audit(
                Some(record),
                mode,
                policy,
                allowed.clone(),
                format!("manual_model_ineligible: model `{model_id}` for supplier `{supplier_id}` is not declared in the FlowModus contract"),
            );
            return stamp_tuck_binding(out, plan, false);
        }
    }

    let body = match build_route_body(&pref, user_input, &allowed) {
        Ok(b) => b,
        Err(e) => {
            let out = failure_audit(Some(record), mode, policy, allowed, format!("invalid_route_request: {e}"));
            return stamp_tuck_binding(out, plan, false);
        }
    };
    let url = format!("{}/api/route", normalize_endpoint(base));
    let resp = match c.post(&url).json(&body).send().await {
        Ok(r) => r,
        Err(e) => {
            let out = failure_audit(
                Some(record),
                mode,
                policy,
                allowed,
                format!("flowmodus_unreachable: POST {url}: {e}"),
            );
            return stamp_tuck_binding(out, plan, true);
        }
    };
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let err = parse_route_error(status, &text);
        return stamp_tuck_binding(failure_audit(Some(record), mode, policy, allowed, err), plan, true);
    }
    let route: RouteResponse = match serde_json::from_str(&text) {
        Ok(r) => r,
        Err(e) => {
            let out = failure_audit(Some(record), mode, policy, allowed, format!("route_response_invalid: {e}"));
            return stamp_tuck_binding(out, plan, true);
        }
    };

    let mut contract = contract;
    if route.contract_digest != contract.registry_digest {
        match fetch_contract(&c, base).await {
            Ok(fresh) if fresh.registry_digest == route.contract_digest => contract = fresh,
            Ok(_) => {
                let out = failure_audit(
                    Some(record),
                    mode,
                    policy,
                    allowed,
                    format!(
                        "contract_digest_mismatch: route returned {} but contract changed during resolution",
                        route.contract_digest
                    ),
                );
                return stamp_tuck_binding(out, plan, true);
            }
            Err(e) => {
                let out = failure_audit(
                    Some(record),
                    mode,
                    policy,
                    allowed,
                    format!("contract_digest_refresh_failed: {e}"),
                );
                return stamp_tuck_binding(out, plan, true);
            }
        }
    }

    if !allowed.iter().any(|s| s == &route.supplier_id) {
        let out = failure_audit(
            Some(record),
            mode,
            policy,
            allowed.clone(),
            format!(
                "route_violated_supplier_constraint: route returned `{}` outside reasoning_allowed_supplier_ids {allowed:?}",
                route.supplier_id
            ),
        );
        return stamp_tuck_binding(out, plan, true);
    }
    let supplier_models: Vec<&ContractModel> = contract
        .models
        .iter()
        .filter(|m| m.supplier_id == route.supplier_id)
        .collect();
    if supplier_models.is_empty() {
        let out = failure_audit(
            Some(record),
            mode,
            policy,
            allowed.clone(),
            format!(
                "route_violated_supplier_constraint: supplier_not_in_contract: route returned `{}` which the FlowModus contract does not declare",
                route.supplier_id
            ),
        );
        return stamp_tuck_binding(out, plan, true);
    }
    if let ModelPreference::Manual { supplier_id, .. } = &pref {
        if supplier_id != &route.supplier_id {
            let out = failure_audit(
                Some(record),
                mode,
                policy,
                allowed.clone(),
                format!(
                    "route_violated_supplier_constraint: route returned `{}` but manual target is `{supplier_id}`",
                    route.supplier_id
                ),
            );
            return stamp_tuck_binding(out, plan, true);
        }
    }
    let Some(model_entry) = supplier_models.iter().find(|m| m.model_id == route.model_id) else {
        let out = failure_audit(
            Some(record),
            mode,
            policy,
            allowed.clone(),
            format!(
                "route_violated_model_constraint: model_not_in_contract: model `{}` is not declared for supplier `{}` in the FlowModus contract",
                route.model_id, route.supplier_id
            ),
        );
        return stamp_tuck_binding(out, plan, true);
    };
    if let ModelPreference::Manual { model_id, .. } = &pref {
        if model_id != &route.model_id {
            let out = failure_audit(
                Some(record),
                mode,
                policy,
                allowed.clone(),
                format!(
                    "route_violated_model_constraint: route returned `{}` but manual target is `{model_id}`",
                    route.model_id
                ),
            );
            return stamp_tuck_binding(out, plan, true);
        }
    }
    let declared_base = model_entry
        .supplier_base_url
        .as_deref()
        .map(crate::route_binding::normalize_base_url)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            supplier_models
                .iter()
                .filter_map(|m| m.supplier_base_url.as_deref())
                .map(crate::route_binding::normalize_base_url)
                .find(|s| !s.is_empty())
        });
    let route_base = crate::route_binding::normalize_base_url(&route.endpoint_url);
    let Some(declared_base) = declared_base else {
        let out = failure_audit(
            Some(record),
            mode,
            policy,
            allowed.clone(),
            format!(
                "endpoint_mismatch: FlowModus contract declares no supplier_base_url for supplier `{}`",
                route.supplier_id
            ),
        );
        return stamp_tuck_binding(out, plan, true);
    };
    if route_base.is_empty() || route_base != declared_base {
        let out = failure_audit(
            Some(record),
            mode,
            policy,
            allowed.clone(),
            format!(
                "endpoint_mismatch: route selected `{}` for supplier `{}`, but contract declares `{declared_base}`",
                route.endpoint_url, route.supplier_id
            ),
        );
        return stamp_tuck_binding(out, plan, true);
    }

    let (window, reserve, _found) = capabilities_for(&contract, &route.supplier_id, &route.model_id);
    let audit = RouteAudit {
        mode: mode.to_string(),
        group_id: route.group.as_ref().map(|g| g.id().to_string()).or_else(|| match &pref {
            ModelPreference::Group { group_id } => Some(group_id.clone()),
            _ => None,
        }),
        target_supplier_id: match &pref {
            ModelPreference::Manual { supplier_id, .. } => Some(supplier_id.clone()),
            _ => None,
        },
        target_model_id: match &pref {
            ModelPreference::Manual { model_id, .. } => Some(model_id.clone()),
            _ => None,
        },
        policy: route.policy.clone(),
        contract_digest: Some(route.contract_digest.clone()),
        supplier_id: Some(route.supplier_id.clone()),
        model_id: Some(route.model_id.clone()),
        allowed_supplier_ids: allowed,
        endpoint_url: Some(tuck_endpoint.clone()),
        preference_updated_at: Some(record.updated_at.clone()),
        upstream_endpoint_url: Some(route.endpoint_url.clone()),
        route_binding: Some(crate::route_binding::BINDING_TUCK.to_string()),
        allowlist_version: Some(plan.allowlist_version.clone()),
        route_call: true,
        ok: true,
        error: None,
        reason: route.reason.clone(),
    };
    let resolved = ResolvedRoute {
        active: ActiveModel {
            endpoint: tuck_endpoint,
            model: route.model_id.clone(),
            supplier_id: Some(route.supplier_id.clone()),
            policy: route.policy.clone(),
            contract_digest: Some(route.contract_digest.clone()),
        },
        audit: audit.clone(),
        model_window_tokens: window,
        model_output_reserve_tokens: reserve,
    };
    TurnRouteOutcome {
        decision: Ok(resolved),
        audit,
    }
}

/// Attach the on-disk preference to a captured snapshot so a just-saved
/// selection is visible even when the running Turn still holds the agent lock.
pub fn attach_preference_to_snapshot(
    snap: &mut crate::run_cycle::AgentSnapshot,
    events_dir: Option<&std::path::Path>,
) {
    let Some(dir) = events_dir else { return };
    match crate::model_preference::load(dir, snap.conversation_root.as_deref()) {
        Ok(rec) => snap.model_preference = rec,
        Err(_) => {
            // Keep the captured value; a corrupt sidecar is surfaced as a named
            // route failure on the next Turn, never silently replaced.
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> AnaphaseConfig {
        AnaphaseConfig {
            reasoning_endpoint: Some("https://apihub.agnes-ai.com/v1/".into()),
            reasoning_model: Some("agnes-2.5-flash".into()),
            reasoning_api_key: Some("test-key".into()),
            reasoning_supplier_id: None,
            ..AnaphaseConfig::default()
        }
    }

    fn contract_with(models: Vec<(&str, &str, Option<u64>, Option<u64>)>) -> ContractResponse {
        ContractResponse {
            registry_digest: "sha256:test".into(),
            models: models
                .into_iter()
                .map(|(supplier_id, model_id, window, reserve)| ContractModel {
                    supplier_id: supplier_id.into(),
                    model_id: model_id.into(),
                    supplier_base_url: Some(
                        if supplier_id == "agnes-ai" {
                            "https://apihub.agnes-ai.com/v1"
                        } else {
                            "http://127.0.0.1:11434/v1"
                        }
                        .into(),
                    ),
                    capabilities: if window.is_none() && reserve.is_none() {
                        None
                    } else {
                        Some(ContractCapabilities {
                            context_window: window,
                            max_output_tokens: reserve,
                        })
                    },
                })
                .collect(),
        }
    }

    #[test]
    fn supplier_matches_endpoint_and_rejects_missing_key() {
        let contract = contract_with(vec![
            ("agnes-ai", "agnes-3.0-flash", Some(524288), Some(65536)),
            ("local-llama", "coder-3b", Some(32768), Some(4096)),
        ]);
        assert_eq!(available_supplier(&cfg(), &contract).unwrap(), "agnes-ai");
        let mut no_key = cfg();
        no_key.reasoning_api_key = None;
        assert!(available_supplier(&no_key, &contract).unwrap_err().contains("reasoning_credential_missing"));
    }

    #[test]
    fn explicit_supplier_must_match_endpoint() {
        let contract = contract_with(vec![("agnes-ai", "agnes-3.0-flash", Some(524288), Some(65536))]);
        let mut c = cfg();
        c.reasoning_supplier_id = Some("local-llama".into());
        let err = available_supplier(&c, &contract).unwrap_err();
        assert!(err.contains("supplier_endpoint_mismatch"), "{err}");
        c.reasoning_supplier_id = Some("agnes-ai".into());
        assert_eq!(available_supplier(&c, &contract).unwrap(), "agnes-ai");
    }

    #[test]
    fn capabilities_preserve_unknown_as_none() {
        let contract = contract_with(vec![
            ("agnes-ai", "agnes-2.5-flash", None, None),
            ("agnes-ai", "agnes-3.0-flash", Some(524288), Some(65536)),
        ]);
        assert_eq!(capabilities_for(&contract, "agnes-ai", "agnes-2.5-flash"), (None, None, true));
        assert_eq!(capabilities_for(&contract, "agnes-ai", "agnes-3.0-flash"), (Some(524288), Some(65536), true));
        assert_eq!(capabilities_for(&contract, "agnes-ai", "missing"), (None, None, false));
    }

    #[test]
    fn route_bodies_carry_allowed_supplier_constraint_and_real_query() {
        let allowed = vec!["agnes-ai".to_string()];
        let auto = build_route_body(&ModelPreference::Auto, "真实问题", &allowed).unwrap();
        assert_eq!(auto["mode"], "auto");
        assert_eq!(auto["query"], "真实问题");
        assert_eq!(auto["requirements"]["allowed_supplier_ids"][0], "agnes-ai");
        assert!(build_route_body(&ModelPreference::Auto, "   ", &allowed).is_err());

        let manual = build_route_body(
            &ModelPreference::Manual {
                supplier_id: "agnes-ai".into(),
                model_id: "agnes-3.0-flash".into(),
            },
            "",
            &allowed,
        )
        .unwrap();
        assert_eq!(manual["mode"], "manual");
        assert_eq!(manual["manual"]["model_id"], "agnes-3.0-flash");

        let group = build_route_body(
            &ModelPreference::Group { group_id: "all-text".into() },
            "",
            &allowed,
        )
        .unwrap();
        assert_eq!(group["mode"], "group");
        assert_eq!(group["group_id"], "all-text");
        assert!(build_route_body(&ModelPreference::Group { group_id: " ".into() }, "", &allowed).is_err());
    }

    #[test]
    fn route_error_is_named_without_response_secrets() {
        let body = r#"{"error":{"type":"group_not_found","message":"routing group \"nope\" not found"}}"#;
        let msg = parse_route_error(reqwest::StatusCode::NOT_FOUND, body);
        assert_eq!(msg, "route_failed (HTTP 404): group_not_found: routing group \"nope\" not found");
    }
    #[test]
    fn route_group_accepts_object_and_string() {
        let obj: RouteResponse = serde_json::from_str(r#"{"contract_digest":"sha256:x","supplier_id":"agnes-ai","model_id":"agnes-2.5-pro-beta","endpoint_url":"https://e/v1","policy":"group_priority_weight","group":{"id":"all-text","display_name":"全部文本模型"},"reason":"ok"}"#).unwrap();
        assert_eq!(obj.group.as_ref().map(|g| g.id()), Some("all-text"));
        let name: RouteResponse = serde_json::from_str(r#"{"supplier_id":"s","model_id":"m","group":"all-text"}"#).unwrap();
        assert_eq!(name.group.as_ref().map(|g| g.id()), Some("all-text"));
        let none: RouteResponse = serde_json::from_str(r#"{"supplier_id":"s","model_id":"m","group":null}"#).unwrap();
        assert!(none.group.is_none());
    }

}