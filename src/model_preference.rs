//! Per-conversation model preference: one sidecar file per conversation root.
//!
//! The preference is a **user choice**, not a route decision and not usage.
//! It lives beside the session-event WAL (`session_events_path/.model_preferences/`)
//! so it survives process restarts and conversation-period rollovers without
//! inventing a second event log. A new conversation has no root id yet; its
//! selection is kept in the `_new.json` draft and adopted by the first period
//! when that period becomes the conversation root.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const DRAFT_FILE: &str = "_new.json";

/// What the user picked in the UI / CAP action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelPreference {
    Auto,
    Manual { supplier_id: String, model_id: String },
    Group { group_id: String },
}

/// Persisted form. Flat fields keep the snapshot/UI wire trivial to read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreferenceRecord {
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supplier_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    pub updated_at: String,
}

impl PreferenceRecord {
    pub fn to_preference(&self) -> Result<ModelPreference, String> {
        match self.mode.as_str() {
            "auto" => Ok(ModelPreference::Auto),
            "manual" => {
                let supplier_id = self
                    .supplier_id
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| "manual preference missing supplier_id".to_string())?;
                let model_id = self
                    .model_id
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| "manual preference missing model_id".to_string())?;
                Ok(ModelPreference::Manual { supplier_id, model_id })
            }
            "group" => {
                let group_id = self
                    .group_id
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| "group preference missing group_id".to_string())?;
                Ok(ModelPreference::Group { group_id })
            }
            other => Err(format!("unknown model preference mode: {other}")),
        }
    }

    pub fn summary(&self) -> String {
        match self.mode.as_str() {
            "auto" => "auto".to_string(),
            "group" => format!("group:{}", self.group_id.as_deref().unwrap_or("?")),
            "manual" => format!(
                "manual:{}/{}",
                self.supplier_id.as_deref().unwrap_or("?"),
                self.model_id.as_deref().unwrap_or("?")
            ),
            other => other.to_string(),
        }
    }
}

pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

pub fn preferences_dir(events_dir: &Path) -> PathBuf {
    events_dir.join(".model_preferences")
}

fn file_for(events_dir: &Path, root: Option<&str>) -> Result<PathBuf, String> {
    let name = match root {
        None => DRAFT_FILE.to_string(),
        Some(r) if r.trim().is_empty() => DRAFT_FILE.to_string(),
        Some(r) if crate::session_events::is_period_id(r) => format!("{r}.json"),
        Some(r) => return Err(format!("invalid conversation root id: {r}")),
    };
    Ok(preferences_dir(events_dir).join(name))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create preference dir {}: {e}", parent.display()))?;
    }
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp-{}-{n}", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("write preference tmp: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("replace preference file: {e}")
    })
}

/// Read the preference for a conversation root (`None` = the new-conversation draft).
pub fn load(events_dir: &Path, root: Option<&str>) -> Result<Option<PreferenceRecord>, String> {
    let path = file_for(events_dir, root)?;
    match std::fs::read_to_string(&path) {
        Ok(raw) => {
            let rec: PreferenceRecord = serde_json::from_str(&raw)
                .map_err(|e| format!("invalid model preference {}: {e}", path.display()))?;
            rec.to_preference()?;
            Ok(Some(rec))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read model preference {}: {e}", path.display())),
    }
}

/// Persist a choice. Returns the record (including its `updated_at`).
pub fn save(
    events_dir: &Path,
    root: Option<&str>,
    pref: ModelPreference,
    updated_at: &str,
) -> Result<PreferenceRecord, String> {
    let rec = match pref {
        ModelPreference::Auto => PreferenceRecord {
            mode: "auto".into(),
            supplier_id: None,
            model_id: None,
            group_id: None,
            updated_at: updated_at.to_string(),
        },
        ModelPreference::Manual { supplier_id, model_id } => PreferenceRecord {
            mode: "manual".into(),
            supplier_id: Some(supplier_id),
            model_id: Some(model_id),
            group_id: None,
            updated_at: updated_at.to_string(),
        },
        ModelPreference::Group { group_id } => PreferenceRecord {
            mode: "group".into(),
            supplier_id: None,
            model_id: None,
            group_id: Some(group_id),
            updated_at: updated_at.to_string(),
        },
    };
    let path = file_for(events_dir, root)?;
    let bytes = serde_json::to_vec_pretty(&rec).map_err(|e| e.to_string())?;
    write_atomic(&path, &bytes)?;
    Ok(rec)
}

/// Remove the preference so the conversation returns to the configured default model.
pub fn clear(events_dir: &Path, root: Option<&str>) -> Result<(), String> {
    let path = file_for(events_dir, root)?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("remove model preference {}: {e}", path.display())),
    }
}

/// Bind the new-conversation draft to the conversation root created by the
/// first period. If there is no draft, the existing root preference (or absence)
/// is returned untouched.
pub fn adopt_draft(events_dir: &Path, root: &str) -> Result<Option<PreferenceRecord>, String> {
    let draft = load(events_dir, None)?;
    let Some(rec) = draft else {
        return load(events_dir, Some(root));
    };
    let target = file_for(events_dir, Some(root))?;
    let bytes = serde_json::to_vec_pretty(&rec).map_err(|e| e.to_string())?;
    write_atomic(&target, &bytes)?;
    clear(events_dir, None)?;
    Ok(Some(rec))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "anaphase-pref-{tag}-{}-{}-{n}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn round_trip_per_conversation_and_clear() {
        let tmp = Tmp::new("rt");
        let root = "run-20261221-000001-p0000000000000001";
        save(
            &tmp.0,
            Some(root),
            ModelPreference::Manual {
                supplier_id: "agnes-ai".into(),
                model_id: "agnes-3.0-flash".into(),
            },
            "2026-12-21T00:00:00Z",
        )
        .unwrap();
        let got = load(&tmp.0, Some(root)).unwrap().unwrap();
        assert_eq!(got.mode, "manual");
        assert_eq!(got.supplier_id.as_deref(), Some("agnes-ai"));
        assert_eq!(got.model_id.as_deref(), Some("agnes-3.0-flash"));
        assert_eq!(got.updated_at, "2026-12-21T00:00:00Z");
        assert!(load(&tmp.0, Some("run-20261221-000002-p0000000000000002")).unwrap().is_none());
        clear(&tmp.0, Some(root)).unwrap();
        assert!(load(&tmp.0, Some(root)).unwrap().is_none());
    }

    #[test]
    fn draft_is_adopted_by_first_root_and_removed() {
        let tmp = Tmp::new("draft");
        save(
            &tmp.0,
            None,
            ModelPreference::Group { group_id: "all-text".into() },
            "2026-12-21T00:00:00Z",
        )
        .unwrap();
        assert!(load(&tmp.0, None).unwrap().is_some());
        let adopted = adopt_draft(&tmp.0, "run-20261221-000003-p0000000000000003").unwrap().unwrap();
        assert_eq!(adopted.mode, "group");
        assert_eq!(adopted.group_id.as_deref(), Some("all-text"));
        assert!(load(&tmp.0, None).unwrap().is_none());
        assert!(load(&tmp.0, Some("run-20261221-000003-p0000000000000003")).unwrap().is_some());
    }

    #[test]
    fn corrupt_or_unknown_mode_fails_named() {
        let tmp = Tmp::new("bad");
        let dir = preferences_dir(&tmp.0);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("run-20261221-000004-p0000000000000004.json"), b"{not json").unwrap();
        let err = load(&tmp.0, Some("run-20261221-000004-p0000000000000004")).unwrap_err();
        assert!(err.contains("invalid model preference"), "{err}");
        std::fs::write(
            dir.join("run-20261221-000005-p0000000000000005.json"),
            br#"{"mode":"magic","updated_at":"x"}"#,
        )
        .unwrap();
        let err = load(&tmp.0, Some("run-20261221-000005-p0000000000000005")).unwrap_err();
        assert!(err.contains("unknown model preference mode"), "{err}");
    }

    #[test]
    fn invalid_root_is_rejected() {
        let tmp = Tmp::new("root");
        let err = load(&tmp.0, Some("../escape")).unwrap_err();
        assert!(err.contains("invalid conversation root id"), "{err}");
    }
}