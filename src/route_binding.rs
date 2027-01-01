//! R3 (anaphase:ADR-0061): explicit Tuck route binding + startup preflight.
//!
//! The allowlist is declared once in Anaphase config; FlowModus is the routing
//! directory; Tuck's `[[gateway.upstreams]]` is the physical endpoint/key
//! authority. Preflight mechanically reconciles a *copy* of the routing
//! directory against Tuck's non-secret endpoint fields and refuses to enter
//! `tuck` binding on any missing/duplicate/mismatch/unreachable condition.
//!
//! Secret boundary: the Tuck config reader below skips every line containing
//! `upstream_key` before parsing; it never stores, returns, or prints key
//! material. Only `[gateway] route_tier_strict` and
//! `[[gateway.upstreams]] tier/base_url` are extracted.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::config::AnaphaseConfig;

pub const BINDING_DIRECT: &str = "direct";
pub const BINDING_TUCK: &str = "tuck";

/// Validated, normalized tuck binding inputs. `allowlist` is sorted + deduped
/// (the one declared allowlist); `allowlist_version` is the stable digest of
/// its compact JSON array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuckBindingPlan {
    pub default_tier: String,
    pub allowlist: Vec<String>,
    pub allowlist_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TuckEndpoint {
    tier: String,
    base_url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct TuckSecretlessConfig {
    route_tier_strict: bool,
    upstreams: Vec<TuckEndpoint>,
}

#[derive(Debug, Deserialize)]
struct ContractView {
    #[serde(default)]
    models: Vec<ContractModelView>,
}

#[derive(Debug, Deserialize)]
struct ContractModelView {
    supplier_id: String,
    #[allow(dead_code)]
    #[serde(default)]
    model_id: String,
    #[serde(default)]
    supplier_base_url: Option<String>,
}

#[derive(Debug, Default)]
struct EntryDraft {
    tier: Option<String>,
    base_url: Option<String>,
}

/// Normalize a supplier base URL for reconciliation: trim + strip trailing `/`.
pub fn normalize_base_url(s: &str) -> &str {
    s.trim().trim_end_matches('/')
}

/// Stable allowlist version: `sha256:<hex>` over the compact JSON array of the
/// normalized (trim + dedup + sorted) supplier ids.
pub fn allowlist_version(allowlist: &[String]) -> String {
    let mut ids: Vec<String> = allowlist.iter().map(|s| s.trim().to_string()).collect();
    ids.sort();
    ids.dedup();
    let canonical = serde_json::to_string(&ids).unwrap_or_else(|_| "[]".to_string());
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    format!("sha256:{:x}", hasher.finalize())
}

fn nonempty(value: &Option<String>) -> bool {
    value
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

/// Resolve the configured binding. `direct` (default/empty) returns `Ok(None)`;
/// `tuck` returns the validated plan; unknown/malformed values and missing or
/// conflicting tuck fields are named failures (never a silent switch to
/// direct).
pub fn binding_plan(cfg: &AnaphaseConfig) -> Result<Option<TuckBindingPlan>, String> {
    let raw = cfg
        .reasoning_route_binding
        .as_deref()
        .map(str::trim)
        .unwrap_or("");
    if raw.is_empty() || raw == BINDING_DIRECT {
        return Ok(None);
    }
    if raw != BINDING_TUCK {
        return Err(format!(
            "route_binding_config_invalid: unknown reasoning_route_binding `{raw}` (expected direct or tuck)"
        ));
    }
    let invalid = |reason: &str| format!("tuck_binding_config_invalid: {reason}");
    if !nonempty(&cfg.reasoning_endpoint) {
        return Err(invalid("reasoning_endpoint_required"));
    }
    if !nonempty(&cfg.reasoning_api_key) {
        return Err(invalid("reasoning_api_key_required"));
    }
    if !nonempty(&cfg.flowmodus_contract_endpoint) {
        return Err(invalid("flowmodus_contract_endpoint_required"));
    }
    if !nonempty(&cfg.tuck_config_path) {
        return Err(invalid("tuck_config_path_required"));
    }
    let default_tier = cfg
        .reasoning_route_tier
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("reasoning_route_tier_required"))?
        .to_string();
    if let Some(declared) = cfg
        .reasoning_supplier_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if declared != default_tier {
            return Err(invalid(
                "reasoning_supplier_id_must_equal_default_tier (double-source default supplier/tier is forbidden)",
            ));
        }
    }
    let allowlist = match &cfg.reasoning_allowed_supplier_ids {
        None => vec![default_tier.clone()],
        Some(items) => {
            if items.iter().any(|s| s.trim().is_empty()) {
                return Err(invalid("allowlist_empty_entry"));
            }
            let mut normalized: Vec<String> = items.iter().map(|s| s.trim().to_string()).collect();
            normalized.sort();
            normalized.dedup();
            if normalized.is_empty() {
                return Err(invalid("allowlist_empty"));
            }
            normalized
        }
    };
    if !allowlist.iter().any(|s| s == &default_tier) {
        return Err(invalid("default_tier_not_in_allowlist"));
    }
    let version = allowlist_version(&allowlist);
    Ok(Some(TuckBindingPlan {
        default_tier,
        allowlist,
        allowlist_version: version,
    }))
}

fn parse_scalar(raw: &str) -> String {
    let mut out = String::new();
    let mut quote: Option<char> = None;
    for ch in raw.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    out.push(ch);
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                } else if ch == '#' {
                    break;
                } else {
                    out.push(ch);
                }
            }
        }
    }
    out.trim().to_string()
}

/// Secret-safe Tuck config extraction. Lines containing `upstream_key` are
/// skipped before any parsing; only `[gateway] route_tier_strict` and
/// `[[gateway.upstreams]]` `tier`/`base_url` fields are observed.
fn read_tuck_non_secret(path: &str) -> Result<TuckSecretlessConfig, String> {
    let file =
        std::fs::File::open(path).map_err(|e| format!("tuck_config_unreadable: {path}: {e}"))?;
    let reader = BufReader::new(file);
    let mut out = TuckSecretlessConfig::default();
    let mut section = String::new();
    let mut current_entry: Option<EntryDraft> = None;
    let flush = |slot: &mut Option<EntryDraft>, out: &mut TuckSecretlessConfig| {
        if let Some(draft) = slot.take() {
            out.upstreams.push(TuckEndpoint {
                tier: draft.tier.unwrap_or_default().trim().to_string(),
                base_url: draft.base_url.unwrap_or_default().trim().to_string(),
            });
        }
    };
    for (idx, line) in reader.lines().enumerate() {
        let line_no = idx + 1;
        let raw =
            line.map_err(|e| format!("tuck_config_unreadable: {path}: line {line_no}: {e}"))?;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // Never parse or store the secret field (even if embedded in a line).
        if trimmed.contains("upstream_key") {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            flush(&mut current_entry, &mut out);
            let inner = trimmed.trim_matches(|c| c == '[' || c == ']').trim();
            section = inner.to_string();
            if inner == "gateway.upstreams" {
                current_entry = Some(EntryDraft::default());
            }
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            return Err(format!(
                "tuck_config_malformed: line {line_no} is not key = value"
            ));
        };
        let key = key.trim();
        let value = parse_scalar(value);
        if section == "gateway" {
            if key == "route_tier_strict" {
                out.route_tier_strict = match value.as_str() {
                    "true" => true,
                    "false" => false,
                    other => {
                        return Err(format!(
                            "tuck_config_malformed: line {line_no} route_tier_strict must be a boolean, got `{other}`"
                        ))
                    }
                };
            }
        } else if section == "gateway.upstreams" {
            if let Some(draft) = current_entry.as_mut() {
                match key {
                    "tier" => draft.tier = Some(value),
                    "base_url" => draft.base_url = Some(value),
                    _ => {}
                }
            }
        }
    }
    flush(&mut current_entry, &mut out);
    Ok(out)
}

fn preflight_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(4))
        .pool_max_idle_per_host(0)
        .no_proxy()
        .build()
        .map_err(|e| format!("flowmodus_unreachable: build preflight client: {e}"))
}

async fn fetch_contract_models(base: &str) -> Result<Vec<ContractModelView>, String> {
    let url = format!("{}/api/contract", normalize_base_url(base));
    let client = preflight_client()?;
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("flowmodus_unreachable: GET {url}: {e}"))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| format!("flowmodus_unreachable: read contract: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "flowmodus_unreachable: HTTP {} from {url}",
            status.as_u16()
        ));
    }
    let parsed: ContractView =
        serde_json::from_str(&text).map_err(|e| format!("flowmodus_contract_invalid: {e}"))?;
    Ok(parsed.models)
}

fn contract_supplier_base(models: &[ContractModelView], supplier: &str) -> Result<String, String> {
    let mut urls = BTreeSet::new();
    let mut declared = false;
    for m in models.iter().filter(|m| m.supplier_id == supplier) {
        declared = true;
        if let Some(url) = m
            .supplier_base_url
            .as_deref()
            .map(normalize_base_url)
            .filter(|s| !s.is_empty())
        {
            urls.insert(url.to_string());
        }
    }
    if !declared {
        return Err(format!(
            "contract_supplier_missing: `{supplier}` is not declared in the FlowModus contract"
        ));
    }
    if urls.is_empty() {
        return Err(format!(
            "contract_supplier_missing: `{supplier}` declares no supplier_base_url in the FlowModus contract"
        ));
    }
    if urls.len() > 1 {
        return Err(format!(
            "contract_supplier_base_url_ambiguous: `{supplier}` declares multiple supplier_base_url values"
        ));
    }
    Ok(urls.into_iter().next().unwrap_or_default())
}

fn reconcile(
    plan: &TuckBindingPlan,
    cfg: &TuckSecretlessConfig,
    contract: &[ContractModelView],
) -> Result<(), String> {
    let mut by_tier: BTreeMap<&str, Vec<&TuckEndpoint>> = BTreeMap::new();
    for entry in &cfg.upstreams {
        if entry.tier.is_empty() || normalize_base_url(&entry.base_url).is_empty() {
            return Err(
                "tuck_upstream_invalid: an upstream entry has an empty tier or base_url".into(),
            );
        }
        by_tier.entry(entry.tier.as_str()).or_default().push(entry);
    }
    if let Some((tier, entries)) = by_tier.iter().find(|(_, entries)| entries.len() > 1) {
        return Err(format!(
            "tuck_upstream_duplicate: tier `{tier}` appears {} times in Tuck [[gateway.upstreams]]",
            entries.len()
        ));
    }
    for supplier in &plan.allowlist {
        let contract_base = contract_supplier_base(contract, supplier)?;
        let Some(entries) = by_tier.get(supplier.as_str()) else {
            return Err(format!(
                "tuck_upstream_missing: allowlisted supplier `{supplier}` has no matching tier in Tuck [[gateway.upstreams]]"
            ));
        };
        if entries.len() != 1 {
            return Err(format!(
                "tuck_upstream_duplicate: allowlisted supplier `{supplier}` must have exactly one Tuck upstream (found {})",
                entries.len()
            ));
        }
        let tuck_base = normalize_base_url(&entries[0].base_url);
        if tuck_base != contract_base {
            return Err(format!(
                "base_url_mismatch: supplier `{supplier}` contract supplier_base_url `{contract_base}` != Tuck base_url `{tuck_base}`"
            ));
        }
    }
    let _ = &plan.default_tier;
    Ok(())
}

async fn preflight_inner(cfg: &AnaphaseConfig) -> Result<TuckBindingPlan, String> {
    let Some(plan) = binding_plan(cfg)? else {
        return Err(
            "route_binding_not_tuck: preflight requires reasoning_route_binding = tuck".into(),
        );
    };
    let path = cfg
        .tuck_config_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "tuck_binding_config_invalid: tuck_config_path_required".to_string())?;
    let tuck_cfg = read_tuck_non_secret(path)?;
    if !tuck_cfg.route_tier_strict {
        return Err(
            "route_tier_strict_required: [gateway] route_tier_strict must be true in Tuck config"
                .into(),
        );
    }
    if tuck_cfg.upstreams.is_empty() {
        return Err("tuck_upstream_missing: Tuck [[gateway.upstreams]] is empty".into());
    }
    let base = cfg
        .flowmodus_contract_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "tuck_binding_config_invalid: flowmodus_contract_endpoint_required".to_string()
        })?;
    let models = fetch_contract_models(base).await?;
    reconcile(&plan, &tuck_cfg, &models)?;
    Ok(plan)
}

/// Mechanical reconciliation preflight (Tuck:ADR-0010 + anaphase:ADR-0061).
/// Returns a single named error prefixed `tuck_binding_preflight_failed:` on
/// any config/strict/secretless-parse/unreachable/reconciliation failure.
pub async fn preflight_tuck_binding(cfg: &AnaphaseConfig) -> Result<TuckBindingPlan, String> {
    preflight_inner(cfg)
        .await
        .map_err(|e| format!("tuck_binding_preflight_failed: {e}"))
}

/// Startup hook for Foundation mode: direct is a no-op; tuck runs preflight
/// before building the agent or binding any listener; unknown/invalid config
/// fails closed.
pub async fn startup_preflight(cfg: &AnaphaseConfig) -> Result<(), String> {
    match binding_plan(cfg) {
        Ok(None) => Ok(()),
        Ok(Some(_)) => preflight_tuck_binding(cfg).await.map(|_| ()),
        Err(e) => Err(format!("tuck_binding_preflight_failed: {e}")),
    }
}
