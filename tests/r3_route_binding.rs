//! R3 (anaphase:ADR-0061) targeted tests: allowlist/config validation,
//! preflight red matrix (secretless Tuck extraction), tuck per-Turn route
//! matrix, criterion-3 named tests, audit fields and per-Turn slot lock.
//! All servers are local loopback mocks; keys are synthetic.

mod r3_support;

use std::sync::{Arc, RwLock};

use anaphase::adapters::http_reasoning::HttpReasoningAdapter;
use anaphase::adapters::ReasoningAdapter;
use anaphase::config::AnaphaseConfig;
use anaphase::model_preference::PreferenceRecord;
use anaphase::model_routing::{resolve_turn_route, ActiveModel, RouteSlot};
use anaphase::route_binding::{
    allowlist_version, binding_plan, preflight_tuck_binding, startup_preflight,
};
use r3_support::{free_loopback_port, temp_dir_guard, FlowMock, ModelSpec, RouteReply, UpstreamMock};
use serde_json::json;

const SECRET_A: &str = "synthetic-r3-upstream-key-a";
const SECRET_B: &str = "synthetic-r3-upstream-key-b";
const TUCK_CALLER_KEY: &str = "synthetic-r3-tuck-caller-key";

fn lv(ids: &[&str]) -> String {
    allowlist_version(&ids.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

fn auto_pref() -> PreferenceRecord {
    PreferenceRecord {
        mode: "auto".into(),
        supplier_id: None,
        model_id: None,
        group_id: None,
        updated_at: "2027-01-02T00:00:00Z".into(),
    }
}

fn manual_pref(supplier: &str, model: &str) -> PreferenceRecord {
    PreferenceRecord {
        mode: "manual".into(),
        supplier_id: Some(supplier.into()),
        model_id: Some(model.into()),
        group_id: None,
        updated_at: "2027-01-02T00:00:00Z".into(),
    }
}

fn group_pref(group: &str) -> PreferenceRecord {
    PreferenceRecord {
        mode: "group".into(),
        supplier_id: None,
        model_id: None,
        group_id: Some(group.into()),
        updated_at: "2027-01-02T00:00:00Z".into(),
    }
}

const GATE_KEY_HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// Write a Tuck config containing `upstream_key` secret lines plus the R4-A
/// non-secret access-table and gate-auth deployment fields; preflight must
/// never read/return/log key or hash values.
fn write_tuck_config_impl(
    path: &std::path::Path,
    strict: Option<bool>,
    entries: &[(&str, &str, &str)],
    include_keys: bool,
) {
    let rules = path.with_file_name("tuck-access-rules.json");
    std::fs::write(
        &rules,
        r#"[{"id":"r3-test-allow","scope":"anaphase","capability":"numbers","effect":"allow"}]"#,
    )
    .unwrap();
    let mut s = String::from("[gateway]\nenabled = true\n");
    if let Some(strict) = strict {
        s.push_str(&format!("route_tier_strict = {strict}\n"));
    }
    s.push_str(&format!(
        "access_rules_path = \"{}\"\naccess_observe_only = false\n",
        rules.display()
    ));
    for (tier, base_url, key) in entries {
        s.push_str(&format!(
            "[[gateway.upstreams]]\ntier = \"{tier}\"\nbase_url = \"{base_url}\"\n"
        ));
        if include_keys {
            s.push_str(&format!("upstream_key = \"{key}\"\n"));
        }
    }
    s.push_str(&format!(
        "[[gateway.gate_auth_keys]]\nkey_id = \"r3-test-gate\"\nprincipal = \"r3-test\"\nkey_sha256 = \"{GATE_KEY_HASH}\"\nallowed_scopes = [\"anaphase\"]\nrevoked = false\n"
    ));
    std::fs::write(path, s).unwrap();
}

fn write_tuck_config(path: &std::path::Path, strict: Option<bool>, entries: &[(&str, &str, &str)]) {
    write_tuck_config_impl(path, strict, entries, true);
}

fn tuck_cfg(
    flow: &FlowMock,
    tuck_config_path: &std::path::Path,
    default_tier: &str,
    allowlist: &[&str],
    model: &str,
) -> AnaphaseConfig {
    let mut cfg = AnaphaseConfig::default();
    cfg.reasoning_route_binding = Some("tuck".into());
    cfg.reasoning_endpoint = Some("http://127.0.0.1:9/v1".into());
    cfg.reasoning_api_key = Some(TUCK_CALLER_KEY.into());
    cfg.flowmodus_contract_endpoint = Some(flow.base.clone());
    cfg.tuck_config_path = Some(tuck_config_path.to_string_lossy().to_string());
    cfg.reasoning_route_tier = Some(default_tier.into());
    cfg.reasoning_allowed_supplier_ids = Some(allowlist.iter().map(|s| s.to_string()).collect());
    cfg.reasoning_model = Some(model.into());
    cfg
}

async fn two_supplier_mock() -> (FlowMock, UpstreamMock, UpstreamMock) {
    let up_a = UpstreamMock::start("a").await;
    let up_b = UpstreamMock::start("b").await;
    let flow = FlowMock::start(
        vec![
            ModelSpec::new("supplier-a", "model-a", &up_a.base),
            ModelSpec::new("supplier-b", "model-b", &up_b.base),
            ModelSpec::new("supplier-a", "model-a2", &up_a.base),
        ],
        "sha256:r3-contract",
    )
    .await;
    (flow, up_a, up_b)
}

fn valid_tuck_file(
    tag: &str,
    up_a: &UpstreamMock,
    up_b: &UpstreamMock,
) -> (r3_support::TempDir, std::path::PathBuf) {
    let dir = temp_dir_guard(tag);
    let tuck = dir.join("tuck.toml");
    write_tuck_config(
        &tuck,
        Some(true),
        &[
            ("supplier-a", &format!("{}/", up_a.base), SECRET_A),
            ("supplier-b", &up_b.base, SECRET_B),
        ],
    );
    (dir, tuck)
}

// ── Config / allowlist validation ──────────────────────────────────────────

#[test]
fn binding_plan_defaults_direct_and_rejects_unknown_binding() {
    let mut cfg = AnaphaseConfig::default();
    assert_eq!(binding_plan(&cfg).unwrap(), None, "default is direct");
    cfg.reasoning_route_binding = Some("  ".into());
    assert_eq!(binding_plan(&cfg).unwrap(), None, "empty is direct");
    cfg.reasoning_route_binding = Some("direct".into());
    assert_eq!(binding_plan(&cfg).unwrap(), None);
    cfg.reasoning_route_binding = Some("auto".into());
    let err = binding_plan(&cfg).unwrap_err();
    assert!(
        err.contains("route_binding_config_invalid") && err.contains("auto"),
        "{err}"
    );
}

#[test]
fn binding_plan_validates_tuck_required_fields_and_allowlist() {
    let flow = FlowMock {
        base: "http://127.0.0.1:1".into(),
        state: Default::default(),
    };
    let p = std::path::Path::new("/tmp/unused-r3-tuck.toml");
    let base = tuck_cfg(
        &flow,
        p,
        "supplier-a",
        &["supplier-b", "supplier-a", "supplier-b"],
        "model-a",
    );
    let plan = binding_plan(&base).unwrap().expect("tuck plan");
    assert_eq!(
        plan.allowlist,
        vec!["supplier-a", "supplier-b"],
        "normalized sorted+dedup"
    );
    assert_eq!(plan.default_tier, "supplier-a");
    assert_eq!(plan.allowlist_version, lv(&["supplier-a", "supplier-b"]));
    assert!(
        plan.allowlist_version.starts_with("sha256:") && plan.allowlist_version.len() == 7 + 64
    );

    // omitted allowlist defaults to [default_tier]
    let mut omitted = base.clone();
    omitted.reasoning_allowed_supplier_ids = None;
    let p2 = binding_plan(&omitted).unwrap().unwrap();
    assert_eq!(p2.allowlist, vec!["supplier-a"]);
    assert_eq!(p2.allowlist_version, lv(&["supplier-a"]));

    for (field, needle) in [
        ("reasoning_endpoint", "reasoning_endpoint_required"),
        ("reasoning_api_key", "reasoning_api_key_required"),
        (
            "flowmodus_contract_endpoint",
            "flowmodus_contract_endpoint_required",
        ),
        ("tuck_config_path", "tuck_config_path_required"),
        ("reasoning_route_tier", "reasoning_route_tier_required"),
    ] {
        let mut c = base.clone();
        match field {
            "reasoning_endpoint" => c.reasoning_endpoint = None,
            "reasoning_api_key" => c.reasoning_api_key = Some("   ".into()),
            "flowmodus_contract_endpoint" => c.flowmodus_contract_endpoint = None,
            "tuck_config_path" => c.tuck_config_path = None,
            "reasoning_route_tier" => c.reasoning_route_tier = None,
            _ => unreachable!(),
        }
        let err = binding_plan(&c).unwrap_err();
        assert!(
            err.contains("tuck_binding_config_invalid") && err.contains(needle),
            "{err}"
        );
    }

    let mut empty = base.clone();
    empty.reasoning_allowed_supplier_ids = Some(vec![]);
    assert!(binding_plan(&empty)
        .unwrap_err()
        .contains("allowlist_empty"));
    let mut empty_entry = base.clone();
    empty_entry.reasoning_allowed_supplier_ids = Some(vec!["supplier-a".into(), "  ".into()]);
    assert!(binding_plan(&empty_entry)
        .unwrap_err()
        .contains("allowlist_empty_entry"));
    let mut no_default = base.clone();
    no_default.reasoning_allowed_supplier_ids = Some(vec!["supplier-b".into()]);
    assert!(binding_plan(&no_default)
        .unwrap_err()
        .contains("default_tier_not_in_allowlist"));
    let mut double_source = base.clone();
    double_source.reasoning_supplier_id = Some("supplier-b".into());
    assert!(binding_plan(&double_source)
        .unwrap_err()
        .contains("reasoning_supplier_id_must_equal_default_tier"));
    double_source.reasoning_supplier_id = Some("supplier-a".into());
    assert!(
        binding_plan(&double_source).unwrap().is_some(),
        "same default tier/supplier id is allowed"
    );
}

#[test]
fn allowlist_version_is_stable_sorted_digest_and_changes_with_content() {
    let a = allowlist_version(&["b".into(), "a".into()]);
    let b = allowlist_version(&[" a ".into(), "b".into(), "a".into(), "b".into()]);
    assert_eq!(a, b, "trim/dedup/sort produce one stable digest");
    assert_ne!(a, allowlist_version(&["a".into(), "c".into()]));
    assert_ne!(a, allowlist_version(&["a".into()]));
    assert!(
        a.starts_with("sha256:")
            && a.len() == 71
            && a[7..]
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
}

#[test]
fn config_toml_parses_r3_fields_and_defaults() {
    let raw = "cap_http_enabled = false\ncap_http_port = 50061\nreasoning_route_binding = \"tuck\"\nreasoning_route_tier = \"supplier-a\"\nreasoning_allowed_supplier_ids = [\"supplier-b\", \"supplier-a\"]\n";
    let cfg: AnaphaseConfig = toml::from_str(raw).unwrap();
    assert_eq!(cfg.reasoning_route_binding.as_deref(), Some("tuck"));
    assert_eq!(cfg.reasoning_route_tier.as_deref(), Some("supplier-a"));
    assert_eq!(
        cfg.reasoning_allowed_supplier_ids,
        Some(vec!["supplier-b".into(), "supplier-a".into()])
    );
    let defaulted: AnaphaseConfig =
        toml::from_str("cap_http_enabled = false\ncap_http_port = 50061\n").unwrap();
    assert_eq!(defaulted.reasoning_route_binding, None);
    assert_eq!(defaulted.reasoning_route_tier, None);
    assert_eq!(defaulted.reasoning_allowed_supplier_ids, None);
}

// ── Preflight red/green matrix ─────────────────────────────────────────────

#[tokio::test]
async fn preflight_passes_with_normalized_base_url_and_never_exposes_upstream_keys() {
    let (flow, up_a, up_b) = two_supplier_mock().await;
    let (_dir, tuck) = valid_tuck_file("preflight-ok", &up_a, &up_b);
    let cfg = tuck_cfg(
        &flow,
        &tuck,
        "supplier-a",
        &["supplier-b", "supplier-a"],
        "model-a",
    );
    let plan = preflight_tuck_binding(&cfg).await.expect("preflight green");
    assert_eq!(plan.allowlist, vec!["supplier-a", "supplier-b"]);
    assert_eq!(plan.allowlist_version, allowlist_version(&plan.allowlist));
    let debug = format!("{plan:?}");
    assert!(
        !debug.contains(SECRET_A) && !debug.contains(SECRET_B),
        "plan leaked key: {debug}"
    );
    assert_eq!(
        up_a.hit_count() + up_b.hit_count(),
        0,
        "preflight must not call any upstream"
    );
    assert_eq!(
        flow.route_calls(),
        0,
        "preflight only GETs contract, never /api/route"
    );
    assert_eq!(flow.contract_calls(), 1);
    assert!(startup_preflight(&cfg).await.is_ok());
}

#[tokio::test]
async fn preflight_rejects_route_tier_strict_false_and_missing() {
    let (flow, up_a, up_b) = two_supplier_mock().await;
    let dir = temp_dir_guard("preflight-strict-false");
    let tuck = dir.join("tuck.toml");
    for strict in [Some(false), None] {
        write_tuck_config(
            &tuck,
            strict,
            &[
                ("supplier-a", &up_a.base, SECRET_A),
                ("supplier-b", &up_b.base, SECRET_B),
            ],
        );
        let cfg = tuck_cfg(
            &flow,
            &tuck,
            "supplier-a",
            &["supplier-a", "supplier-b"],
            "model-a",
        );
        let err = preflight_tuck_binding(&cfg).await.unwrap_err();
        assert!(err.starts_with("tuck_binding_preflight_failed: "), "{err}");
        assert!(
            err.contains("route_tier_strict_required"),
            "strict={strict:?} err={err}"
        );
        assert!(
            !err.contains(SECRET_A) && !err.contains(SECRET_B),
            "strict error leaked key: {err}"
        );
        assert_eq!(
            up_a.hit_count() + up_b.hit_count(),
            0,
            "rejection must not reach upstream"
        );
    }
}

#[tokio::test]
async fn preflight_rejects_base_url_mismatch() {
    let (flow, up_a, up_b) = two_supplier_mock().await;
    let dir = temp_dir_guard("preflight-base-mismatch");
    let tuck = dir.join("tuck.toml");
    write_tuck_config(
        &tuck,
        Some(true),
        &[
            ("supplier-a", "http://127.0.0.1:1/other", SECRET_A),
            ("supplier-b", &up_b.base, SECRET_B),
        ],
    );
    let cfg = tuck_cfg(
        &flow,
        &tuck,
        "supplier-a",
        &["supplier-a", "supplier-b"],
        "model-a",
    );
    let err = preflight_tuck_binding(&cfg).await.unwrap_err();
    assert!(
        err.contains("base_url_mismatch") && err.contains("supplier-a"),
        "{err}"
    );
    assert_eq!(up_a.hit_count() + up_b.hit_count(), 0);
}

#[tokio::test]
async fn preflight_rejects_missing_tier_and_duplicate_tier() {
    let (flow, up_a, up_b) = two_supplier_mock().await;
    let dir = temp_dir_guard("preflight-tier-errors");
    let tuck = dir.join("tuck.toml");
    // missing supplier-b tier
    write_tuck_config(&tuck, Some(true), &[("supplier-a", &up_a.base, SECRET_A)]);
    let cfg = tuck_cfg(
        &flow,
        &tuck,
        "supplier-a",
        &["supplier-a", "supplier-b"],
        "model-a",
    );
    let err = preflight_tuck_binding(&cfg).await.unwrap_err();
    assert!(
        err.contains("tuck_upstream_missing") && err.contains("supplier-b"),
        "{err}"
    );
    // duplicate supplier-a tier
    write_tuck_config(
        &tuck,
        Some(true),
        &[
            ("supplier-a", &up_a.base, SECRET_A),
            ("supplier-a", &up_a.base, SECRET_A),
        ],
    );
    let err = preflight_tuck_binding(&cfg).await.unwrap_err();
    assert!(err.contains("tuck_upstream_duplicate"), "{err}");
    // duplicate config without allowlist match also red (Tuck itself refuses strict duplicates)
    let single = tuck_cfg(&flow, &tuck, "supplier-a", &["supplier-a"], "model-a");
    let err = preflight_tuck_binding(&single).await.unwrap_err();
    assert!(err.contains("tuck_upstream_duplicate"), "{err}");
    assert_eq!(up_a.hit_count() + up_b.hit_count(), 0);
}

#[tokio::test]
async fn preflight_rejects_flowmodus_unreachable_contract_supplier_missing_and_bad_base() {
    let (_flow, up_a, up_b) = two_supplier_mock().await;
    let dir = temp_dir_guard("preflight-contract-errors");
    let tuck = dir.join("tuck.toml");
    write_tuck_config(
        &tuck,
        Some(true),
        &[
            ("supplier-a", &up_a.base, SECRET_A),
            ("supplier-b", &up_b.base, SECRET_B),
            ("supplier-c", &up_a.base, "synthetic-c"),
        ],
    );
    // unreachable FlowModus
    let dead_port = free_loopback_port();
    let mut cfg = tuck_cfg(
        &FlowMock {
            base: format!("http://127.0.0.1:{dead_port}"),
            state: Default::default(),
        },
        &tuck,
        "supplier-a",
        &["supplier-a"],
        "model-a",
    );
    let err = preflight_tuck_binding(&cfg).await.unwrap_err();
    assert!(err.contains("flowmodus_unreachable"), "{err}");
    // contract supplier missing from allowlist
    let flow = FlowMock::start(
        vec![ModelSpec::new("supplier-a", "model-a", &up_a.base)],
        "sha256:d",
    )
    .await;
    cfg = tuck_cfg(
        &flow,
        &tuck,
        "supplier-a",
        &["supplier-a", "supplier-c"],
        "model-a",
    );
    let err = preflight_tuck_binding(&cfg).await.unwrap_err();
    assert!(
        err.contains("contract_supplier_missing") && err.contains("supplier-c"),
        "{err}"
    );
    // contract supplier present but no supplier_base_url
    let mut no_base = ModelSpec::new("supplier-a", "model-a", &up_a.base);
    no_base.supplier_base_url = None;
    let flow2 = FlowMock::start(vec![no_base], "sha256:d").await;
    let cfg2 = tuck_cfg(&flow2, &tuck, "supplier-a", &["supplier-a"], "model-a");
    let err = preflight_tuck_binding(&cfg2).await.unwrap_err();
    assert!(err.contains("contract_supplier_missing"), "{err}");
    assert_eq!(up_a.hit_count() + up_b.hit_count(), 0);
}

#[tokio::test]
async fn preflight_rejects_missing_or_unreadable_tuck_config_path() {
    let (flow, up_a, up_b) = two_supplier_mock().await;
    let (_dir, tuck) = valid_tuck_file("preflight-paths", &up_a, &up_b);
    let cfg = tuck_cfg(&flow, &tuck, "supplier-a", &["supplier-a"], "model-a");
    let mut missing_field = cfg.clone();
    missing_field.tuck_config_path = None;
    let err = preflight_tuck_binding(&missing_field).await.unwrap_err();
    assert!(
        err.starts_with("tuck_binding_preflight_failed: ")
            && err.contains("tuck_config_path_required"),
        "{err}"
    );
    let mut missing_file = cfg.clone();
    missing_file.tuck_config_path = Some("/tmp/definitely-missing-r3-tuck.toml".into());
    let err = preflight_tuck_binding(&missing_file).await.unwrap_err();
    assert!(err.contains("tuck_config_unreadable"), "{err}");
    // missing upstream_key lines entirely are still structurally readable (preflight never needs keys)
    write_tuck_config_impl(
        &tuck,
        Some(true),
        &[("supplier-a", "http://127.0.0.1:1/v1", "")],
        false,
    );
    let err = preflight_tuck_binding(&cfg).await.unwrap_err();
    assert!(
        err.contains("base_url_mismatch"),
        "key line is never required/read: {err}"
    );
}

#[tokio::test]
async fn startup_preflight_requires_explicit_binding_and_direct_warns() {
    let missing = AnaphaseConfig::default();
    let err = startup_preflight(&missing).await.unwrap_err();
    assert!(err.contains("reasoning_route_binding_required"), "{err}");
    let mut empty = AnaphaseConfig::default();
    empty.reasoning_route_binding = Some("  ".into());
    let err = startup_preflight(&empty).await.unwrap_err();
    assert!(err.contains("reasoning_route_binding_required"), "{err}");
    let mut direct = AnaphaseConfig::default();
    direct.reasoning_route_binding = Some("direct".into());
    assert!(startup_preflight(&direct).await.is_ok());
    let mut unknown = AnaphaseConfig::default();
    unknown.reasoning_route_binding = Some("bogus".into());
    let err = startup_preflight(&unknown).await.unwrap_err();
    assert!(err.contains("route_binding_config_invalid"), "{err}");
}

#[tokio::test]
async fn preflight_local_access_and_gate_auth_matrix_is_named_and_secret_safe() {
    let (flow, up_a, up_b) = two_supplier_mock().await;
    let dir = temp_dir_guard("preflight-access-gate");
    let tuck = dir.join("tuck.toml");
    let rules = dir.join("tuck-access-rules.json");
    let cfg_base = || {
        let mut cfg = AnaphaseConfig::default();
        cfg.reasoning_route_binding = Some("tuck".into());
        cfg.reasoning_endpoint = Some("http://127.0.0.1:9/v1".into());
        cfg.reasoning_api_key = Some(TUCK_CALLER_KEY.into());
        cfg.flowmodus_contract_endpoint = Some(flow.base.clone());
        cfg.tuck_config_path = Some(tuck.to_string_lossy().to_string());
        cfg.reasoning_route_tier = Some("supplier-a".into());
        cfg.reasoning_allowed_supplier_ids = Some(vec!["supplier-a".into()]);
        cfg.reasoning_model = Some("model-a".into());
        cfg
    };
    let seed = || {
        write_tuck_config(&tuck, Some(true), &[("supplier-a", &up_a.base, SECRET_A)]);
    };
    let assert_err = |err: String, needle: &str| {
        assert!(err.contains(needle), "missing {needle:?} in {err}");
        assert!(
            !err.contains(SECRET_A) && !err.contains(GATE_KEY_HASH),
            "error leaked key/hash: {err}"
        );
    };

    seed();
    std::fs::remove_file(&rules).unwrap();
    let err = preflight_tuck_binding(&cfg_base()).await.unwrap_err();
    assert_err(err, "tuck_access_rules_unreadable");

    seed();
    std::fs::write(&rules, "[]").unwrap();
    let err = preflight_tuck_binding(&cfg_base()).await.unwrap_err();
    assert_err(err, "tuck_access_table_empty");

    seed();
    std::fs::write(&rules, "not-json").unwrap();
    let err = preflight_tuck_binding(&cfg_base()).await.unwrap_err();
    assert_err(err, "tuck_access_table_invalid");

    seed();
    std::fs::write(
        &rules,
        r#"{"default_action":"allow","rules":[{"id":"x","scope":"anaphase","capability":"numbers","effect":"allow"}]}"#,
    )
    .unwrap();
    let err = preflight_tuck_binding(&cfg_base()).await.unwrap_err();
    assert_err(err, "tuck_access_default_action_not_deny");

    seed();
    let body = std::fs::read_to_string(&tuck).unwrap();
    std::fs::write(&tuck, body.replace("access_observe_only = false", "access_observe_only = true")).unwrap();
    let err = preflight_tuck_binding(&cfg_base()).await.unwrap_err();
    assert_err(err, "tuck_access_observe_only_must_be_false");

    seed();
    let body = std::fs::read_to_string(&tuck).unwrap();
    let without_gate = body.split("[[gateway.gate_auth_keys]]").next().unwrap().to_string();
    std::fs::write(&tuck, without_gate).unwrap();
    let err = preflight_tuck_binding(&cfg_base()).await.unwrap_err();
    assert_err(err, "tuck_gate_auth_keys_missing");

    seed();
    let body = std::fs::read_to_string(&tuck).unwrap();
    let bad_hash = format!("key_sha256 = \"{}\"", "A".repeat(64));
    let replaced = body.replace(&format!("key_sha256 = \"{GATE_KEY_HASH}\""), &bad_hash);
    std::fs::write(&tuck, replaced).unwrap();
    let err = preflight_tuck_binding(&cfg_base()).await.unwrap_err();
    assert_err(err, "key_sha256");

    seed();
    let body = std::fs::read_to_string(&tuck).unwrap();
    std::fs::write(&tuck, body.replace("allowed_scopes = [\"anaphase\"]", "allowed_scopes = []")).unwrap();
    let err = preflight_tuck_binding(&cfg_base()).await.unwrap_err();
    assert_err(err, "allowed_scopes must not be empty");

    seed();
    let body = std::fs::read_to_string(&tuck).unwrap();
    let dup_gate = "[[gateway.gate_auth_keys]]\nkey_id = \"r3-test-gate\"\nprincipal = \"r3-test\"\nkey_sha256 = \"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"\nallowed_scopes = [\"anaphase\"]\nrevoked = false\n";
    std::fs::write(&tuck, body + dup_gate).unwrap();
    let err = preflight_tuck_binding(&cfg_base()).await.unwrap_err();
    assert_err(err, "tuck_gate_auth_key_duplicate");

    assert_eq!(up_a.hit_count() + up_b.hit_count(), 0, "no upstream calls on local rejection");
    let _ = std::fs::remove_dir_all(&dir);
}

// ── Criterion 3 (named unit tests, must be able to go red) ─────────────────

#[tokio::test]
async fn criterion3_no_preference_route_call_false_policy_config_default() {
    let (flow, up_a, up_b) = two_supplier_mock().await;
    let (_dir, tuck) = valid_tuck_file("criterion3-default", &up_a, &up_b);
    let mut cfg = tuck_cfg(
        &flow,
        &tuck,
        "supplier-a",
        &["supplier-b", "supplier-a"],
        "model-a",
    );
    cfg.reasoning_endpoint = Some("http://127.0.0.1:9/v1".into());
    let out = resolve_turn_route(&cfg, None, "hello default").await;
    assert!(
        out.decision.is_ok(),
        "default path must resolve: {:?}",
        out.decision.err()
    );
    assert_eq!(
        flow.route_calls(),
        0,
        "no preference must never call /api/route"
    );
    assert_eq!(out.audit.policy, "config_default");
    assert_eq!(
        out.audit.route_call, false,
        "criterion 3: route_call == false"
    );
    assert_eq!(out.audit.route_binding.as_deref(), Some("tuck"));
    assert_eq!(
        out.audit.supplier_id.as_deref(),
        Some("supplier-a"),
        "default tier pinned"
    );
    assert_eq!(
        out.audit.endpoint_url.as_deref(),
        Some("http://127.0.0.1:9/v1")
    );
    assert_eq!(out.audit.model_id.as_deref(), Some("model-a"));
    assert_eq!(
        out.audit.allowlist_version,
        Some(lv(&["supplier-a", "supplier-b"]))
    );
    assert_eq!(
        out.audit.upstream_endpoint_url.as_deref(),
        Some(up_a.base.as_str())
    );
    let route = out.decision.unwrap();
    assert_eq!(route.active.endpoint, "http://127.0.0.1:9/v1");
    assert_eq!(route.active.supplier_id.as_deref(), Some("supplier-a"));
    assert_eq!(
        flow.contract_calls(),
        1,
        "contract read is capability/declaration only"
    );
    assert_eq!(up_a.hit_count() + up_b.hit_count(), 0);
}

#[tokio::test]
async fn criterion3_preference_header_tier_equals_selected_supplier_id_not_static_tier() {
    let (flow, up_a, up_b) = two_supplier_mock().await;
    let (_dir, tuck) = valid_tuck_file("criterion3-header", &up_a, &up_b);
    let tuck_stub = UpstreamMock::start("tuck-stub").await;
    let mut cfg = tuck_cfg(
        &flow,
        &tuck,
        "supplier-a",
        &["supplier-a", "supplier-b"],
        "model-a",
    );
    cfg.reasoning_endpoint = Some(tuck_stub.base.clone());
    // static tier differs from the per-Turn selected supplier; it must not win.
    cfg.reasoning_route_tier = Some("supplier-a".into());
    flow.push_route(RouteReply::new("supplier-b", "model-b", &up_b.base));
    let pref = auto_pref();
    let out = resolve_turn_route(&cfg, Some(&pref), "pick supplier b").await;
    assert!(
        out.decision.is_ok(),
        "route must succeed: {:?}",
        out.decision.err()
    );
    assert_eq!(out.audit.policy, "auto_text_pipeline");
    assert_eq!(out.audit.route_call, true);
    assert_eq!(out.audit.supplier_id.as_deref(), Some("supplier-b"));
    assert_eq!(
        out.audit.endpoint_url.as_deref(),
        Some(tuck_stub.base.as_str()),
        "endpoint stays Tuck gateway"
    );
    assert_eq!(
        out.audit.upstream_endpoint_url.as_deref(),
        Some(up_b.base.as_str())
    );
    assert_eq!(
        out.audit.allowlist_version,
        Some(lv(&["supplier-a", "supplier-b"]))
    );
    let route = out.decision.unwrap();
    assert_eq!(route.active.endpoint, tuck_stub.base);
    assert_eq!(route.active.supplier_id.as_deref(), Some("supplier-b"));
    let slot: RouteSlot = Arc::new(RwLock::new(Some(route.active.clone())));
    let adapter = HttpReasoningAdapter::new(&cfg, None).with_route_slot(slot);
    let reply = adapter
        .reason("hello", "", "trace-criterion3")
        .await
        .unwrap();
    assert!(reply.contains("R3-FAKE-REPLY-tuck-stub"), "{reply}");
    let hits = tuck_stub.hits();
    assert_eq!(hits.len(), 1);
    assert_eq!(
        hits[0].route_tier.as_deref(),
        Some("supplier-b"),
        "criterion 3: header_tier == selected supplier_id"
    );
    assert_ne!(
        hits[0].route_tier.as_deref(),
        Some("supplier-a"),
        "static tier must not override per-Turn result"
    );
    assert_eq!(
        hits[0].authorization.as_deref(),
        Some(format!("Bearer {TUCK_CALLER_KEY}").as_str())
    );
    assert_eq!(hits[0].body["model"], "model-b");
    assert_eq!(flow.route_calls(), 1);
    assert_eq!(
        up_a.hit_count() + up_b.hit_count(),
        0,
        "Anaphase never calls supplier endpoints directly"
    );
}

// ── Tuck per-Turn route matrix ─────────────────────────────────────────────

#[tokio::test]
async fn tuck_route_sends_normalized_allowlist_and_binds_selected_model_endpoint() {
    let (flow, up_a, up_b) = two_supplier_mock().await;
    let (_dir, tuck) = valid_tuck_file("route-success", &up_a, &up_b);
    let cfg = tuck_cfg(
        &flow,
        &tuck,
        "supplier-a",
        &["supplier-b", "supplier-a"],
        "model-a",
    );
    flow.push_route(
        RouteReply::new("supplier-b", "model-b", &format!("{}/", up_b.base))
            .policy("auto_balanced")
            .group("all-text"),
    );
    let out = resolve_turn_route(&cfg, Some(&auto_pref()), "真实用户问题").await;
    assert!(out.decision.is_ok(), "{:?}", out.decision.err());
    let audit = &out.audit;
    assert_eq!(audit.mode, "auto");
    assert_eq!(audit.policy, "auto_balanced");
    assert_eq!(audit.group_id.as_deref(), Some("all-text"));
    assert_eq!(audit.supplier_id.as_deref(), Some("supplier-b"));
    assert_eq!(audit.model_id.as_deref(), Some("model-b"));
    assert_eq!(audit.allowed_supplier_ids, vec!["supplier-a", "supplier-b"]);
    assert_eq!(audit.endpoint_url.as_deref(), Some("http://127.0.0.1:9/v1"));
    assert_eq!(
        audit.upstream_endpoint_url.as_deref(),
        Some(format!("{}/", up_b.base).as_str())
    );
    assert_eq!(audit.contract_digest.as_deref(), Some("sha256:r3-contract"));
    assert_eq!(audit.route_binding.as_deref(), Some("tuck"));
    assert_eq!(audit.route_call, true);
    assert_eq!(audit.ok, true);
    let reqs = flow.route_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0]["mode"], "auto");
    assert_eq!(reqs[0]["query"], "真实用户问题");
    assert_eq!(
        reqs[0]["requirements"]["allowed_supplier_ids"],
        json!(["supplier-a", "supplier-b"])
    );
}

#[tokio::test]
async fn tuck_route_group_and_manual_request_shapes() {
    let (flow, up_a, up_b) = two_supplier_mock().await;
    let (_dir, tuck) = valid_tuck_file("route-shapes", &up_a, &up_b);
    let cfg = tuck_cfg(
        &flow,
        &tuck,
        "supplier-a",
        &["supplier-a", "supplier-b"],
        "model-a",
    );
    flow.push_route(
        RouteReply::new("supplier-a", "model-a", &up_a.base)
            .policy("group_priority_weight")
            .group("free-picked"),
    );
    let out = resolve_turn_route(&cfg, Some(&group_pref("free-picked")), "").await;
    assert!(out.decision.is_ok(), "{:?}", out.decision.err());
    assert_eq!(out.audit.group_id.as_deref(), Some("free-picked"));
    assert_eq!(flow.route_requests()[0]["mode"], "group");
    assert_eq!(flow.route_requests()[0]["group_id"], "free-picked");

    flow.push_route(RouteReply::new("supplier-b", "model-b", &up_b.base).policy("manual_exact"));
    let out = resolve_turn_route(&cfg, Some(&manual_pref("supplier-b", "model-b")), "").await;
    assert!(out.decision.is_ok(), "{:?}", out.decision.err());
    assert_eq!(out.audit.target_supplier_id.as_deref(), Some("supplier-b"));
    assert_eq!(out.audit.target_model_id.as_deref(), Some("model-b"));
    let req = &flow.route_requests()[1];
    assert_eq!(req["mode"], "manual");
    assert_eq!(
        req["manual"],
        json!({"supplier_id": "supplier-b", "model_id": "model-b"})
    );
    assert_eq!(
        req["requirements"]["allowed_supplier_ids"],
        json!(["supplier-a", "supplier-b"])
    );
}

#[tokio::test]
async fn tuck_route_rejects_supplier_outside_allowlist_without_fallback() {
    let (flow, up_a, up_b) = two_supplier_mock().await;
    let (_dir, tuck) = valid_tuck_file("route-outside-allowlist", &up_a, &up_b);
    let cfg = tuck_cfg(&flow, &tuck, "supplier-a", &["supplier-a"], "model-a");
    flow.push_route(RouteReply::new("supplier-b", "model-b", &up_b.base));
    let out = resolve_turn_route(&cfg, Some(&auto_pref()), "hello").await;
    let err = out.decision.unwrap_err();
    assert!(
        err.contains("route_violated_supplier_constraint") && err.contains("supplier-b"),
        "{err}"
    );
    assert_eq!(out.audit.ok, false);
    assert_eq!(out.audit.route_call, true);
    assert_eq!(out.audit.route_binding.as_deref(), Some("tuck"));
    assert_eq!(out.audit.allowed_supplier_ids, vec!["supplier-a"]);
    assert_eq!(
        flow.route_requests()[0]["requirements"]["allowed_supplier_ids"],
        json!(["supplier-a"])
    );
    assert_eq!(out.audit.supplier_id, None, "no fallback model recorded");
}

#[tokio::test]
async fn tuck_route_rejects_contract_digest_mismatch() {
    let (flow, up_a, up_b) = two_supplier_mock().await;
    let (_dir, tuck) = valid_tuck_file("route-digest", &up_a, &up_b);
    let cfg = tuck_cfg(
        &flow,
        &tuck,
        "supplier-a",
        &["supplier-a", "supplier-b"],
        "model-a",
    );
    flow.push_route(RouteReply::new("supplier-a", "model-a", &up_a.base).digest("sha256:stale"));
    let out = resolve_turn_route(&cfg, Some(&auto_pref()), "hello").await;
    let err = out.decision.unwrap_err();
    assert!(err.contains("contract_digest_mismatch"), "{err}");
    assert!(
        flow.contract_calls() >= 2,
        "refetch once on digest mismatch; calls={}",
        flow.contract_calls()
    );
    assert_eq!(out.audit.route_call, true);
}

#[tokio::test]
async fn tuck_route_rejects_supplier_not_in_contract_model_not_in_contract_and_endpoint_mismatch() {
    let (flow, up_a, up_b) = two_supplier_mock().await;
    let (_dir, tuck) = valid_tuck_file("route-contract-errors", &up_a, &up_b);
    let cfg = tuck_cfg(
        &flow,
        &tuck,
        "supplier-a",
        &["supplier-a", "ghost"],
        "model-a",
    );
    // supplier in allowlist but not in contract
    flow.push_route(RouteReply::new("ghost", "g-model", &up_a.base));
    let err = resolve_turn_route(&cfg, Some(&auto_pref()), "hello")
        .await
        .decision
        .unwrap_err();
    assert!(
        err.contains("supplier_not_in_contract") && err.contains("ghost"),
        "{err}"
    );
    // model not declared for supplier
    flow.push_route(RouteReply::new("supplier-a", "not-a-model", &up_a.base));
    let err = resolve_turn_route(&cfg, Some(&auto_pref()), "hello")
        .await
        .decision
        .unwrap_err();
    assert!(
        err.contains("route_violated_model_constraint") && err.contains("model_not_in_contract"),
        "{err}"
    );
    // endpoint differs from contract supplier_base_url (even though it looks like a gateway URL)
    flow.push_route(RouteReply::new(
        "supplier-a",
        "model-a",
        "http://127.0.0.1:9/v1",
    ));
    let err = resolve_turn_route(&cfg, Some(&auto_pref()), "hello")
        .await
        .decision
        .unwrap_err();
    assert!(err.contains("endpoint_mismatch"), "{err}");
}

#[tokio::test]
async fn tuck_route_manual_outside_allowlist_and_manual_target_mismatches() {
    let (flow, up_a, up_b) = two_supplier_mock().await;
    let (_dir, tuck) = valid_tuck_file("route-manual", &up_a, &up_b);
    // manual supplier outside allowlist: blocked before /api/route
    let cfg_single = tuck_cfg(&flow, &tuck, "supplier-a", &["supplier-a"], "model-a");
    let out =
        resolve_turn_route(&cfg_single, Some(&manual_pref("supplier-b", "model-b")), "").await;
    let err = out.decision.unwrap_err();
    assert!(
        err.contains("manual_model_ineligible") && err.contains("supplier-b"),
        "{err}"
    );
    assert_eq!(
        flow.route_calls(),
        0,
        "manual outside allowlist never calls /api/route"
    );
    assert_eq!(out.audit.route_call, false);
    // manual model not declared in contract: blocked before /api/route
    let cfg = tuck_cfg(
        &flow,
        &tuck,
        "supplier-a",
        &["supplier-a", "supplier-b"],
        "model-a",
    );
    let out = resolve_turn_route(&cfg, Some(&manual_pref("supplier-a", "model-unknown")), "").await;
    let err = out.decision.unwrap_err();
    assert!(
        err.contains("manual_model_ineligible") && err.contains("model-unknown"),
        "{err}"
    );
    assert_eq!(flow.route_calls(), 0);
    // route returns another allowed supplier than manual target
    flow.push_route(RouteReply::new("supplier-b", "model-b", &up_b.base));
    let err = resolve_turn_route(&cfg, Some(&manual_pref("supplier-a", "model-a")), "")
        .await
        .decision
        .unwrap_err();
    assert!(
        err.contains("route_violated_supplier_constraint") && err.contains("manual target"),
        "{err}"
    );
    // route returns another allowed model for the manual supplier
    flow.push_route(RouteReply::new("supplier-a", "model-a2", &up_a.base));
    let err = resolve_turn_route(&cfg, Some(&manual_pref("supplier-a", "model-a")), "")
        .await
        .decision
        .unwrap_err();
    assert!(
        err.contains("route_violated_model_constraint") && err.contains("manual target"),
        "{err}"
    );
}

#[tokio::test]
async fn tuck_route_auto_requires_real_query_and_route_errors_are_named() {
    let (flow, up_a, up_b) = two_supplier_mock().await;
    let (_dir, tuck) = valid_tuck_file("route-errors", &up_a, &up_b);
    let cfg = tuck_cfg(
        &flow,
        &tuck,
        "supplier-a",
        &["supplier-a", "supplier-b"],
        "model-a",
    );
    let out = resolve_turn_route(&cfg, Some(&auto_pref()), "   ").await;
    let err = out.decision.unwrap_err();
    assert!(
        err.contains("invalid_route_request") || err.contains("auto route requires"),
        "{err}"
    );
    assert_eq!(flow.route_calls(), 0);
    assert_eq!(out.audit.route_call, false);
    flow.set_route_error(Some((
        404,
        json!({"error": {"type": "group_not_found", "message": "nope"}}),
    )));
    let out = resolve_turn_route(&cfg, Some(&auto_pref()), "hello").await;
    let err = out.decision.unwrap_err();
    assert!(
        err.contains("route_failed (HTTP 404): group_not_found"),
        "{err}"
    );
    assert_eq!(out.audit.route_call, true);
}

#[tokio::test]
async fn turn_lock_and_mid_turn_preference_change_affect_only_next_turn() {
    let (flow, up_a, up_b) = two_supplier_mock().await;
    let (_dir, tuck) = valid_tuck_file("route-turn-lock", &up_a, &up_b);
    let tuck_stub = UpstreamMock::start("tuck-lock").await;
    let mut cfg = tuck_cfg(
        &flow,
        &tuck,
        "supplier-a",
        &["supplier-a", "supplier-b"],
        "model-a",
    );
    cfg.reasoning_endpoint = Some(tuck_stub.base.clone());
    let slot: RouteSlot = Arc::new(RwLock::new(None));
    let adapter = HttpReasoningAdapter::new(&cfg, None).with_route_slot(slot.clone());

    // Turn 1: Auto -> A pinned in slot.
    flow.push_route(RouteReply::new("supplier-a", "model-a", &up_a.base));
    let mut pref = auto_pref();
    let t1 = resolve_turn_route(&cfg, Some(&pref), "turn 1").await;
    let t1_route = t1.decision.unwrap();
    *slot.write().unwrap() = Some(t1_route.active.clone());
    adapter.reason("turn 1", "", "trace-turn-1").await.unwrap();
    // Mid-turn preference change to Manual B: the pinned Turn1 slot stays A.
    pref = manual_pref("supplier-b", "model-b");
    adapter
        .reason("turn 1 step 2", "", "trace-turn-1b")
        .await
        .unwrap();
    let hits = tuck_stub.hits();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].route_tier.as_deref(), Some("supplier-a"));
    assert_eq!(
        hits[1].route_tier.as_deref(),
        Some("supplier-a"),
        "mid-turn change must not alter pinned Turn 1"
    );
    assert_eq!(flow.route_calls(), 1, "no re-route inside the Turn");

    // Turn 2 resolves once with the new preference -> B pinned and sent.
    flow.push_route(RouteReply::new("supplier-b", "model-b", &up_b.base));
    let t2 = resolve_turn_route(&cfg, Some(&pref), "turn 2").await;
    let t2_route = t2.decision.unwrap();
    *slot.write().unwrap() = Some(t2_route.active.clone());
    adapter.reason("turn 2", "", "trace-turn-2").await.unwrap();
    let hits = tuck_stub.hits();
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[2].route_tier.as_deref(), Some("supplier-b"));
    assert_eq!(flow.route_calls(), 2);
}

#[tokio::test]
async fn direct_binding_keeps_static_tier_and_old_audit_shape() {
    let upstream = UpstreamMock::start("direct-upstream").await;
    let mut cfg = AnaphaseConfig::default();
    cfg.reasoning_endpoint = Some(upstream.base.clone());
    cfg.reasoning_model = Some("fixed-model".into());
    cfg.reasoning_api_key = Some("synthetic-direct-key".into());
    cfg.reasoning_route_tier = Some("static-tier".into());
    let out = resolve_turn_route(&cfg, None, "hello").await;
    assert!(out.decision.is_ok(), "{:?}", out.decision.err());
    assert_eq!(out.audit.policy, "config_default");
    assert_eq!(out.audit.route_call, false);
    assert!(out.audit.route_binding.is_none());
    assert!(out.audit.allowlist_version.is_none());
    assert!(out.audit.upstream_endpoint_url.is_none());
    assert_eq!(out.audit.allowed_supplier_ids, Vec::<String>::new());
    let slot: RouteSlot = Arc::new(RwLock::new(Some(ActiveModel {
        endpoint: upstream.base.clone(),
        model: "fixed-model".into(),
        supplier_id: None,
        policy: "config_default".into(),
        contract_digest: None,
    })));
    let adapter = HttpReasoningAdapter::new(&cfg, None).with_route_slot(slot);
    adapter.reason("hello", "", "trace-direct").await.unwrap();
    let hits = upstream.hits();
    assert_eq!(
        hits[0].route_tier.as_deref(),
        Some("static-tier"),
        "direct keeps static X-Route-Tier"
    );
    assert_eq!(hits[0].body["model"], "fixed-model");
}
