//! Minimal HTTP model-preference carrier tests: strict validation, real file
//! read/write, default clears, unknown conversation is named (never faked).

use anaphase::config::Config;
use serde_json::{json, Value};

fn cfg_with_events(dir: &std::path::Path) -> Config {
    let mut cfg = Config::default();
    cfg.anaphase.session_events_path = Some(dir.to_string_lossy().to_string());
    cfg
}

fn seed_period(dir: &std::path::Path, period_id: &str, text: &str) {
    std::fs::create_dir_all(dir).unwrap();
    let row = json!({
        "type": "user/message",
        "period_id": period_id,
        "job_id": format!("digest-{period_id}"),
        "seq": 0,
        "time": "2026-12-31T00:00:00Z",
        "data": { "text": text }
    });
    std::fs::write(dir.join(format!("{period_id}.events.jsonl")), format!("{row}\n")).unwrap();
}

#[test]
fn draft_and_root_preferences_are_pr_roundtripped_and_reset() {
    let dir = std::env::temp_dir().join(format!("anaphase-pref-http-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir_all(&dir).unwrap();
    seed_period(&dir, "run-test0001-p0000000000000001", "hello root");
    let cfg = cfg_with_events(&dir);

    // Empty draft initially.
    let (st, v) = anaphase::foundation_entry::http_model_preference_get(&cfg, None);
    assert_eq!(st.as_u16(), 200, "{v}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["preference"], Value::Null);

    // Draft auto persists and is readable back.
    let (st, v) = anaphase::foundation_entry::http_model_preference_set(&cfg, json!({"mode": "auto"}));
    assert_eq!(st.as_u16(), 200, "{v}");
    assert_eq!(v["preference"]["mode"], "auto");
    let (_, v) = anaphase::foundation_entry::http_model_preference_get(&cfg, Some(""));
    assert_eq!(v["preference"]["mode"], "auto");

    // Root manual persists, survives process-like re-read, and exact field echo.
    let (st, v) = anaphase::foundation_entry::http_model_preference_set(
        &cfg,
        json!({"mode": "manual", "conversation_id": "run-test0001-p0000000000000001", "supplier_id": "local", "model_id": "mock-model"}),
    );
    assert_eq!(st.as_u16(), 200, "{v}");
    assert_eq!(v["conversation_id"], "run-test0001-p0000000000000001");
    assert_eq!(v["preference"]["mode"], "manual");
    assert_eq!(v["preference"]["supplier_id"], "local");
    assert_eq!(v["preference"]["model_id"], "mock-model");
    let pref_file = dir.join(".model_preferences/run-test0001-p0000000000000001.json");
    let disk: Value = serde_json::from_str(&std::fs::read_to_string(&pref_file).unwrap()).unwrap();
    assert_eq!(disk["mode"], "manual");
    let (_, v) = anaphase::foundation_entry::http_model_preference_get(&cfg, Some("run-test0001-p0000000000000001"));
    assert_eq!(v["preference"]["model_id"], "mock-model");

    // Group overrides; default clears the file and reads back null.
    let (st, v) = anaphase::foundation_entry::http_model_preference_set(
        &cfg,
        json!({"mode": "group", "conversation_id": "run-test0001-p0000000000000001", "group_id": "fast"}),
    );
    assert_eq!(st.as_u16(), 200, "{v}");
    assert_eq!(v["preference"]["mode"], "group");
    assert_eq!(v["preference"]["group_id"], "fast");
    assert!(v["preference"].get("supplier_id").is_none());
    let (st, v) = anaphase::foundation_entry::http_model_preference_set(
        &cfg,
        json!({"mode": "default", "conversation_id": "run-test0001-p0000000000000001"}),
    );
    assert_eq!(st.as_u16(), 200, "{v}");
    assert_eq!(v["preference"], Value::Null);
    assert!(!pref_file.exists(), "default must clear persisted preference");
    let (_, v) = anaphase::foundation_entry::http_model_preference_get(&cfg, Some("run-test0001-p0000000000000001"));
    assert_eq!(v["preference"], Value::Null);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn invalid_modes_fields_and_unknown_conversations_are_named_refusals() {
    let dir = std::env::temp_dir().join(format!("anaphase-pref-http-neg-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir_all(&dir).unwrap();
    seed_period(&dir, "run-test0001-p0000000000000001", "hello root");
    let cfg = cfg_with_events(&dir);

    let cases: Vec<(Value, u16, &str)> = vec![
        (json!({"mode": "turbo"}), 400, "invalid_mode"),
        (json!({}), 400, "invalid_mode"),
        (json!({"mode": "manual", "conversation_id": "run-test0001-p0000000000000001", "supplier_id": "local"}), 400, "invalid_parameters"),
        (json!({"mode": "manual", "conversation_id": "run-test0001-p0000000000000001", "supplier_id": "local", "model_id": "m", "group_id": "g"}), 400, "invalid_parameters"),
        (json!({"mode": "group", "conversation_id": "run-test0001-p0000000000000001"}), 400, "invalid_parameters"),
        (json!({"mode": "auto", "supplier_id": "local"}), 400, "invalid_parameters"),
        (json!({"mode": "auto", "handle": "apv_forged"}), 400, "bad_request"),
        (json!({"mode": "auto", "conversation_id": "run-unknown"}), 404, "unknown_conversation"),
        (json!({"mode": "auto", "model_id": "bad\nline"}), 400, "bad_request"),
        (json!(["not", "an", "object"]), 400, "bad_request"),
    ];
    for (body, status, error) in cases {
        let (st, v) = anaphase::foundation_entry::http_model_preference_set(&cfg, body.clone());
        assert_eq!(st.as_u16(), status, "{body} => {v}");
        assert_eq!(v["ok"], false, "{body} => {v}");
        assert_eq!(v["error"], error, "{body} => {v}");
    }
    let (st, v) = anaphase::foundation_entry::http_model_preference_get(&cfg, Some("run-unknown"));
    assert_eq!(st.as_u16(), 404, "{v}");
    assert_eq!(v["error"], "unknown_conversation");
    let (st, v) = anaphase::foundation_entry::http_model_preference_get(&cfg, Some("bad\nroot"));
    assert_eq!(st.as_u16(), 400, "{v}");
    assert_eq!(v["error"], "invalid_conversation_id");

    // Refusals wrote nothing.
    let pdir = dir.join(".model_preferences");
    let wrote = std::fs::read_dir(&pdir).map(|it| it.count()).unwrap_or(0);
    assert_eq!(wrote, 0, "invalid requests must not create preference files");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unconfigured_events_dir_is_explicitly_unavailable() {
    let cfg = Config::default();
    let (st, v) = anaphase::foundation_entry::http_model_preference_get(&cfg, None);
    assert_eq!(st.as_u16(), 503, "{v}");
    assert_eq!(v["error"], "model_preference_unavailable");
    let (st, v) = anaphase::foundation_entry::http_model_preference_set(&cfg, json!({"mode": "auto"}));
    assert_eq!(st.as_u16(), 503, "{v}");
    assert_eq!(v["error"], "model_preference_unavailable");
}
