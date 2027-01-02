//! R3/R4 (anaphase:ADR-0061/ADR-0062): explicit Tuck route binding + startup
//! preflight.
//!
//! The allowlist is declared once in Anaphase config; FlowModus is the routing
//! directory; Tuck's `[[gateway.upstreams]]` is the physical endpoint/key
//! authority. R3 reconciles the routing directory against Tuck's non-secret
//! endpoint fields; R4-A makes deployment binding explicit (missing/empty is
//! red; direct is an explicit dev/compat warning; tuck is the production path)
//! and adds Tuck access-table + gate-auth deployment checks.
//!
//! Secret boundary: the Tuck config reader below skips every line containing
//! `upstream_key` before parsing; it never stores, returns, or prints key
//! material or gate secret/hash values. Only `[gateway]` strict/access fields,
//! `[[gateway.upstreams]]` tier/base_url, and non-secret gate-key metadata are
//! observed (the gate hash is validated and reduced to an internal fingerprint
//! for duplicate detection only).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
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

#[derive(Clone, Default, PartialEq, Eq)]
struct TuckSecretlessConfig {
    route_tier_strict: bool,
    access_rules_path: Option<String>,
    access_observe_only: Option<bool>,
    access_default_action: Option<String>,
    upstreams: Vec<TuckEndpoint>,
    gate_auth_keys: Vec<GateAuthDraft>,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct GateAuthDraft {
    key_id: String,
    principal: String,
    key_sha256_fp: Option<[u8; 32]>,
    allowed_scopes: Vec<String>,
    not_after: Option<String>,
    revoked: bool,
}

#[derive(Debug, Clone, Default)]
struct GateDraft {
    key_id: String,
    principal: String,
    key_sha256_fp: Option<[u8; 32]>,
    allowed_scopes: Option<Vec<String>>,
    not_after: Option<String>,
    revoked: bool,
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

fn strip_toml_comment(raw: &str) -> String {
    let mut out = String::new();
    let mut quote: Option<char> = None;
    for ch in raw.chars() {
        if let Some(q) = quote {
            out.push(ch);
            if ch == q {
                quote = None;
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
            out.push(ch);
        } else if ch == '#' {
            break;
        } else {
            out.push(ch);
        }
    }
    out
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
                } else {
                    out.push(ch);
                }
            }
        }
    }
    out.trim().to_string()
}

fn parse_bool(raw: &str, field: &str, line_no: usize) -> Result<bool, String> {
    match raw.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(format!(
            "tuck_config_malformed: line {line_no} {field} must be a boolean, got `{other}`"
        )),
    }
}

fn parse_string_array(raw: &str, field: &str, line_no: usize) -> Result<Vec<String>, String> {
    let t = raw.trim();
    if !t.starts_with('[') || !t.ends_with(']') {
        return Err(format!(
            "tuck_config_malformed: line {line_no} {field} must be a single-line string array"
        ));
    }
    let inner = &t[1..t.len() - 1];
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in inner.chars() {
        if let Some(q) = quote {
            cur.push(ch);
            if ch == q {
                quote = None;
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
            cur.push(ch);
        } else if ch == ',' {
            items.push(parse_scalar(&cur));
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    if quote.is_some() {
        return Err(format!(
            "tuck_config_malformed: line {line_no} {field} has an unterminated string"
        ));
    }
    if !cur.trim().is_empty() {
        items.push(parse_scalar(&cur));
    }
    Ok(items)
}

fn valid_utc_timestamp(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'Z'
    {
        return false;
    }
    let num = |range: std::ops::Range<usize>| -> Option<u32> {
        let mut v = 0u32;
        for &byte in &b[range] {
            if !byte.is_ascii_digit() {
                return None;
            }
            v = v * 10 + u32::from(byte - b'0');
        }
        Some(v)
    };
    let (Some(year), Some(month), Some(day), Some(hour), Some(min), Some(sec)) = (
        num(0..4),
        num(5..7),
        num(8..10),
        num(11..13),
        num(14..16),
        num(17..19),
    ) else {
        return false;
    };
    if year < 1970 || !(1..=12).contains(&month) || hour > 23 || min > 59 || sec > 59 {
        return false;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    };
    day >= 1 && day <= max_day
}

/// Secret-safe Tuck config extraction. Lines containing `upstream_key` are
/// skipped before any parsing. Only `[gateway]` non-secret policy fields,
/// `[[gateway.upstreams]]` `tier`/`base_url`, and non-secret
/// `[[gateway.gate_auth_keys]]` metadata are observed. `key_sha256` is
/// validated then reduced to an internal fingerprint; no key/hash value is
/// stored or surfaced.
fn read_tuck_non_secret(path: &str) -> Result<TuckSecretlessConfig, String> {
    let file =
        std::fs::File::open(path).map_err(|e| format!("tuck_config_unreadable: {path}: {e}"))?;
    let reader = BufReader::new(file);
    let mut out = TuckSecretlessConfig::default();
    let mut section = String::new();
    let mut current_entry: Option<EntryDraft> = None;
    let mut current_gate: Option<GateDraft> = None;
    let flush_upstream = |slot: &mut Option<EntryDraft>, out: &mut TuckSecretlessConfig| {
        if let Some(draft) = slot.take() {
            out.upstreams.push(TuckEndpoint {
                tier: draft.tier.unwrap_or_default().trim().to_string(),
                base_url: draft.base_url.unwrap_or_default().trim().to_string(),
            });
        }
    };
    let flush_gate = |slot: &mut Option<GateDraft>, out: &mut TuckSecretlessConfig| {
        if let Some(draft) = slot.take() {
            out.gate_auth_keys.push(GateAuthDraft {
                key_id: draft.key_id.trim().to_string(),
                principal: draft.principal.trim().to_string(),
                key_sha256_fp: draft.key_sha256_fp,
                allowed_scopes: draft.allowed_scopes.unwrap_or_default(),
                not_after: draft.not_after,
                revoked: draft.revoked,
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
            flush_upstream(&mut current_entry, &mut out);
            flush_gate(&mut current_gate, &mut out);
            let inner = trimmed.trim_matches(|c| c == '[' || c == ']').trim();
            section = inner.to_string();
            if inner == "gateway.upstreams" {
                current_entry = Some(EntryDraft::default());
            } else if inner == "gateway.gate_auth_keys" {
                current_gate = Some(GateDraft::default());
            }
            continue;
        }
        let Some((key, raw_value)) = trimmed.split_once('=') else {
            return Err(format!(
                "tuck_config_malformed: line {line_no} is not key = value"
            ));
        };
        let key = key.trim();
        let cleaned = strip_toml_comment(raw_value);
        let value = parse_scalar(&cleaned);
        if section == "gateway" {
            if key == "route_tier_strict" {
                out.route_tier_strict =
                    parse_bool(&value, "route_tier_strict", line_no)?;
            } else if key == "access_rules_path" {
                out.access_rules_path = Some(value);
            } else if key == "access_observe_only" {
                out.access_observe_only =
                    Some(parse_bool(&value, "access_observe_only", line_no)?);
            }
        } else if section == "access" && key == "default_action" {
            out.access_default_action = Some(value);
        } else if section == "gateway.upstreams" {
            if let Some(draft) = current_entry.as_mut() {
                match key {
                    "tier" => draft.tier = Some(value),
                    "base_url" => draft.base_url = Some(value),
                    _ => {}
                }
            }
        } else if section == "gateway.gate_auth_keys" {
            if let Some(draft) = current_gate.as_mut() {
                match key {
                    "key_id" => draft.key_id = value,
                    "principal" => draft.principal = value,
                    "key_sha256" => {
                        if value.len() != 64
                            || !value
                                .bytes()
                                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                        {
                            return Err(format!(
                                "tuck_config_malformed: line {line_no} gateway.gate_auth_keys key_sha256 must be exactly 64 lowercase hex chars"
                            ));
                        }
                        let digest = Sha256::digest(value.as_bytes());
                        let mut fp = [0u8; 32];
                        fp.copy_from_slice(&digest);
                        draft.key_sha256_fp = Some(fp);
                    }
                    "allowed_scopes" => {
                        draft.allowed_scopes = Some(parse_string_array(
                            &cleaned,
                            "gateway.gate_auth_keys allowed_scopes",
                            line_no,
                        )?);
                    }
                    "not_after" => draft.not_after = Some(value),
                    "revoked" => {
                        draft.revoked = parse_bool(&value, "gateway.gate_auth_keys revoked", line_no)?;
                    }
                    _ => {}
                }
            }
        }
    }
    flush_upstream(&mut current_entry, &mut out);
    flush_gate(&mut current_gate, &mut out);
    Ok(out)
}

fn valid_key_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn valid_principal(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'@' | b'/' | b'-')
        })
}

fn valid_scope(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'-')
        })
}

fn validate_gate_auth_keys(entries: &[GateAuthDraft]) -> Result<(), String> {
    if entries.is_empty() {
        return Err(
            "tuck_gate_auth_keys_missing: [[gateway.gate_auth_keys]] must be non-empty when gateway is enabled"
                .into(),
        );
    }
    let mut seen_ids = BTreeSet::new();
    let mut seen_fps = BTreeSet::new();
    for (i, key) in entries.iter().enumerate() {
        let label = if key.key_id.is_empty() {
            format!("entry #{}", i + 1)
        } else {
            format!("key_id `{}`", key.key_id)
        };
        if !valid_key_id(&key.key_id) {
            return Err(format!(
                "tuck_gate_auth_key_invalid: {label} key_id must be 1..=64 chars of [A-Za-z0-9_-]"
            ));
        }
        if !valid_principal(&key.principal) {
            return Err(format!(
                "tuck_gate_auth_key_invalid: {label} principal must be 1..=128 chars of [A-Za-z0-9._:@/-]"
            ));
        }
        let Some(fp) = key.key_sha256_fp else {
            return Err(format!(
                "tuck_gate_auth_key_invalid: {label} key_sha256 must be exactly 64 lowercase hex chars"
            ));
        };
        if key.allowed_scopes.is_empty() {
            return Err(format!(
                "tuck_gate_auth_key_invalid: {label} allowed_scopes must not be empty"
            ));
        }
        let mut seen_scopes = BTreeSet::new();
        for scope in &key.allowed_scopes {
            if !valid_scope(scope) {
                return Err(format!(
                    "tuck_gate_auth_key_invalid: {label} allowed scope must be 1..=128 chars of [A-Za-z0-9._:/-]"
                ));
            }
            if !seen_scopes.insert(scope.as_str()) {
                return Err(format!(
                    "tuck_gate_auth_key_invalid: {label} duplicate allowed scope `{scope}`"
                ));
            }
        }
        if let Some(ts) = key.not_after.as_deref() {
            if !valid_utc_timestamp(ts) {
                return Err(format!(
                    "tuck_gate_auth_key_invalid: {label} not_after must be RFC3339 UTC YYYY-MM-DDThh:mm:ssZ"
                ));
            }
        }
        if !seen_ids.insert(key.key_id.as_str()) {
            return Err(format!(
                "tuck_gate_auth_key_duplicate: duplicate key_id `{}`",
                key.key_id
            ));
        }
        if !seen_fps.insert(fp) {
            return Err(format!(
                "tuck_gate_auth_key_duplicate: duplicate key_sha256 for {label}"
            ));
        }
    }
    Ok(())
}

fn validate_access_table(cfg: &TuckSecretlessConfig) -> Result<(), String> {
    let path = cfg
        .access_rules_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "tuck_access_rules_path_required: [gateway] access_rules_path must not be empty".to_string()
        })?;
    if cfg
        .access_default_action
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "deny")
        .is_some()
    {
        return Err(
            "tuck_access_default_action_not_deny: access default_action must be absent or deny"
                .into(),
        );
    }
    if cfg.access_observe_only != Some(false) {
        return Err(
            "tuck_access_observe_only_must_be_false: [gateway] access_observe_only = false is required for production tuck binding"
                .into(),
        );
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("tuck_access_rules_unreadable: {path}: {e}"))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| format!("tuck_access_table_invalid: {path} is not valid JSON"))?;
    let rules = match &value {
        Value::Array(rules) => rules,
        Value::Object(obj) => {
            if let Some(d) = obj.get("default_action") {
                if d.as_str() != Some("deny") {
                    return Err(format!(
                        "tuck_access_default_action_not_deny: {path}: default_action must be absent or deny"
                    ));
                }
            }
            return Err(format!(
                "tuck_access_table_invalid: {path} must be a JSON array of AccessRule (Tuck's access file schema)"
            ));
        }
        _ => {
            return Err(format!(
                "tuck_access_table_invalid: {path} must be a JSON array of AccessRule"
            ))
        }
    };
    if rules.is_empty() {
        return Err(format!(
            "tuck_access_table_empty: {path} must contain at least one AccessRule"
        ));
    }
    let mut ids = BTreeSet::new();
    for (i, rule) in rules.iter().enumerate() {
        let Some(obj) = rule.as_object() else {
            return Err(format!(
                "tuck_access_table_invalid: {path} rule #{} must be an object",
                i + 1
            ));
        };
        let field = |name: &str| obj.get(name).and_then(Value::as_str).map(str::trim).unwrap_or("");
        let id = field("id");
        if id.is_empty() || field("scope").is_empty() || field("capability").is_empty() {
            return Err(format!(
                "tuck_access_table_invalid: {path} rule #{} requires non-empty id/scope/capability",
                i + 1
            ));
        }
        let effect = field("effect");
        if effect != "allow" && effect != "deny" {
            return Err(format!(
                "tuck_access_table_invalid: {path} rule `{id}` effect must be allow or deny"
            ));
        }
        if !ids.insert(id.to_string()) {
            return Err(format!(
                "tuck_access_table_invalid: {path} has duplicate rule id `{id}`"
            ));
        }
    }
    Ok(())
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalBindingDecision {
    DirectCompat,
    Tuck(TuckBindingPlan),
}

fn validate_tuck_local(
    cfg: &AnaphaseConfig,
) -> Result<(TuckBindingPlan, TuckSecretlessConfig), String> {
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
    validate_access_table(&tuck_cfg)?;
    validate_gate_auth_keys(&tuck_cfg.gate_auth_keys)?;
    Ok((plan, tuck_cfg))
}

fn explicit_binding_raw(cfg: &AnaphaseConfig) -> &str {
    cfg.reasoning_route_binding
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
}

/// Deployment-level binding validation (ADR-0062): unlike `binding_plan`
/// (whose code default stays direct), Foundation startup/up preflight requires
/// an explicit binding. Missing/empty is a named failure; explicit direct is
/// returned as `DirectCompat` so the caller can warn; tuck runs all local Tuck
/// checks without network access.
pub fn local_preflight(cfg: &AnaphaseConfig) -> Result<LocalBindingDecision, String> {
    let raw = explicit_binding_raw(cfg);
    match raw {
        "" => Err(
            "reasoning_route_binding_required: set reasoning_route_binding explicitly to `tuck` (production) or `direct` (development/compatibility)"
                .into(),
        ),
        BINDING_DIRECT => Ok(LocalBindingDecision::DirectCompat),
        BINDING_TUCK => validate_tuck_local(cfg)
            .map(|(plan, _)| LocalBindingDecision::Tuck(plan))
            .map_err(|e| format!("tuck_binding_preflight_failed: {e}")),
        other => Err(format!(
            "route_binding_config_invalid: unknown reasoning_route_binding `{other}` (expected direct or tuck)"
        )),
    }
}

async fn preflight_inner(cfg: &AnaphaseConfig) -> Result<TuckBindingPlan, String> {
    let (plan, tuck_cfg) = validate_tuck_local(cfg)?;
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

/// Mechanical reconciliation preflight (Tuck:ADR-0010 + anaphase:ADR-0061/0062).
/// Returns a single named error prefixed `tuck_binding_preflight_failed:` on
/// any config/strict/access/gate-auth/secretless-parse/unreachable/reconciliation failure.
pub async fn preflight_tuck_binding(cfg: &AnaphaseConfig) -> Result<TuckBindingPlan, String> {
    preflight_inner(cfg)
        .await
        .map_err(|e| format!("tuck_binding_preflight_failed: {e}"))
}

/// Startup hook for Foundation mode: missing/empty binding fails closed;
/// explicit direct is allowed for development/compatibility with a warning;
/// explicit tuck runs the full preflight before building the agent or binding
/// any listener.
pub async fn startup_preflight(cfg: &AnaphaseConfig) -> Result<(), String> {
    match local_preflight(cfg)? {
        LocalBindingDecision::DirectCompat => {
            eprintln!(
                "[warn] reasoning_route_binding=direct is for development/compatibility only; production requires explicit reasoning_route_binding = \"tuck\" (ADR-0062)"
            );
            Ok(())
        }
        LocalBindingDecision::Tuck(_) => preflight_tuck_binding(cfg).await.map(|_| ()),
    }
}
