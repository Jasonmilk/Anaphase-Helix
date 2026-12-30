//! B17 — governance visibility: which preconditions hold, and which remain
//! unknown.
//!
//! CI-144 decision index B17 (2026-09-18 revision) names two preconditions:
//! `tuck_endpoint` and Tuck's `audit_path` only. `tuck_endpoint` is satisfied
//! only by a real Tuck **gate capability** probe (HTTP gate route + configured
//! gate credential), never by a bare TCP connect. `tuck_audit_path` is read
//! from Tuck's own effective source (config file `[gateway].audit_path`, with
//! the non-secret `TUCK_GATEWAY__AUDIT_PATH` override Tuck itself honours).
//!
//! Three honest states:
//! - `ungoverned`    — a known precondition is unmet (endpoint missing,
//!                     gate unreachable/non-Tuck/auth failed; audit source
//!                     unreadable/empty/unwritable)
//! - `indeterminate` — nothing is unmet, but at least one precondition is
//!                     unverified/unknown (e.g. `probes=false`, or no source
//!                     for `audit_path`)
//! - `governed`      — both preconditions are verified and satisfied

use crate::adapters::security_gate::{
    gate_url, HttpSecurityGate, DEFAULT_GATE_TIMEOUT, GATE_TOKEN_ENV,
};
use crate::config::AnaphaseConfig;
use crate::security::{GateCheck, GateVerdict, SecurityGate};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

/// B17 (2026-09-18 revision) has exactly two preconditions.
pub const PRECONDITIONS: usize = 2;

/// Non-secret Tuck effective-source override (same precedence as Tuck load).
pub const TUCK_AUDIT_PATH_ENV: &str = "TUCK_GATEWAY__AUDIT_PATH";

/// Outer bound for one capability probe thread (inner reqwest timeout is
/// `DEFAULT_GATE_TIMEOUT`). Keeps health/status deterministic under load.
const PROBE_WAIT: Duration = Duration::from_secs(3);

/// The preconditions this build can read.
pub fn known_preconditions() -> &'static [&'static str] {
    &["tuck_endpoint", "tuck_audit_path"]
}

/// Kept as an explicit empty fact: every B17 precondition now has a real source.
pub fn unlocated_preconditions() -> &'static [&'static str] {
    &[]
}

/// Run one blocking network probe on a helper thread with a hard outer bound.
/// Status is synchronous and may be called from inside a tokio runtime (health
/// endpoint), so the probe owns its own current-thread runtime instead of
/// blocking on the caller's runtime.
fn probe_with_timeout<T, F>(what: &str, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    match rx.recv_timeout(PROBE_WAIT) {
        Ok(result) => result,
        Err(_) => Err(format!("{what} timed out after {}s", PROBE_WAIT.as_secs())),
    }
}

/// Read-only gate-route capability probe: a Tuck `POST`-only gate answers GET
/// with `405 Method Not Allowed` + `Allow: POST`; a gate-shaped JSON response
/// is also accepted for test doubles/older fronts. A bare TCP listener or a
/// non-gate HTTP service fails here without mutating any audit chain.
fn probe_gate_route(url: &str) -> Result<(), String> {
    let url = url.to_string();
    probe_with_timeout("gate route probe", move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("probe runtime: {e}"))?;
        rt.block_on(async move {
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(DEFAULT_GATE_TIMEOUT)
                .build()
                .map_err(|e| format!("probe client: {e}"))?;
            let resp = client
                .get(&url)
                .send()
                .await
                .map_err(|e| format!("gate route GET {url}: {e}"))?;
            let status = resp.status().as_u16();
            if status == 405 {
                let allow = resp
                    .headers()
                    .get("allow")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if allow
                    .split(',')
                    .any(|m| m.trim().eq_ignore_ascii_case("POST"))
                {
                    return Ok(());
                }
                return Err(format!("gate route returned 405 without Allow: POST ({url})"));
            }
            if (200..300).contains(&status) {
                let body = resp
                    .text()
                    .await
                    .map_err(|e| format!("read gate route body: {e}"))?;
                if let Ok(v) = serde_json::from_str::<Value>(&body) {
                    if v.get("decision").and_then(Value::as_str).is_some() {
                        return Ok(());
                    }
                }
                return Err(format!("HTTP {status} from {url} is not a gate response"));
            }
            Err(format!("gate route GET {url} -> HTTP {status}"))
        })
    })
}

/// Authenticated gate capability probe using the same adapter the runtime
/// gate calls use. Any valid Tuck decision (pass/reject/hitl/observed/override)
/// proves the gate is alive and the credential authenticates; `AuthFailure`
/// and `GateUnavailable` are capability failures, not governed.
fn probe_gate_decision(url: &str, token: Option<String>) -> Result<GateVerdict, String> {
    let url = url.to_string();
    probe_with_timeout("gate capability probe", move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("probe runtime: {e}"))?;
        rt.block_on(async move {
            let gate = HttpSecurityGate::with_token(&url, DEFAULT_GATE_TIMEOUT, token);
            let check = GateCheck {
                job_id: "b17-governance-capability-probe".to_string(),
                index: 0,
                scope: env!("CARGO_PKG_NAME").to_string(),
                tool: "governance-capability-probe".to_string(),
                args_json: "{}".to_string(),
                identity_labels: std::collections::BTreeMap::new(),
            };
            Ok(gate.check(&check).await)
        })
    })
}

/// Read-only gate-availability probe shared by `health::gate_ok` and the
/// health `tuck` check. Unconfigured endpoint passes (按需驱动); configured
/// endpoint must answer as a real gate route, not merely an open TCP port.
pub fn gate_available(cfg: &AnaphaseConfig) -> Result<(), String> {
    let Some(ep) = cfg
        .tuck_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    let url = gate_url(
        Some(ep),
        std::env::var("ANAPHASE_SECURITY_GATE_URL").ok().as_deref(),
    )
    .ok_or_else(|| format!("gate URL unavailable for {ep}"))?;
    probe_gate_route(&url)
}

/// Read Tuck's effective `audit_path` from Tuck's own sources. A non-empty
/// `TUCK_GATEWAY__AUDIT_PATH` wins (same precedence as Tuck's own loader);
/// otherwise read the Tuck config file `[gateway].audit_path`. `Ok(None)` means
/// no source was configured (unknown, not unmet); `Err` means the promised
/// source cannot be read or does not configure an audit path.
fn read_tuck_audit_path_with_env(
    cfg: &AnaphaseConfig,
    env_override: Option<&str>,
) -> Result<Option<String>, String> {
    if let Some(env) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(Some(env.to_string()));
    }
    let Some(path) = cfg
        .tuck_config_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let raw = std::fs::read_to_string(path).map_err(|e| format!("read Tuck config {path}: {e}"))?;
    let doc: toml::Value =
        toml::from_str(&raw).map_err(|e| format!("parse Tuck config {path}: {e}"))?;
    let value = doc.get("gateway").and_then(|g| g.get("audit_path"));
    match value {
        Some(v) => {
            let s = v
                .as_str()
                .ok_or_else(|| "Tuck config gateway.audit_path is not a string".to_string())?;
            let s = s.trim();
            if s.is_empty() {
                Err(
                    "Tuck config gateway.audit_path is empty (audit chain not configured)"
                        .to_string(),
                )
            } else {
                Ok(Some(s.to_string()))
            }
        }
        None => Err("Tuck config has no gateway.audit_path".to_string()),
    }
}

/// Resolve an audit path relative to the current process (the launcher keeps
/// Tuck and Anaphase in the same working directory; absolute paths unchanged).
fn audit_target(path: &str) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    }
}

#[cfg(unix)]
fn dir_writable(dir: &Path) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn access(path: *const i8, mode: i32) -> i32;
    }
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    // W_OK | X_OK: create a file inside the directory (search + write).
    if unsafe { access(c.as_ptr(), 3) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

#[cfg(not(unix))]
fn dir_writable(dir: &Path) -> Result<(), String> {
    let md = std::fs::metadata(dir).map_err(|e| e.to_string())?;
    if md.permissions().readonly() {
        Err("directory is read-only".into())
    } else {
        Ok(())
    }
}

/// Side-effect-free write-capability check for the audit file. Existing files
/// are opened for append without writing; a missing file needs a writable
/// nearest existing ancestor directory (Tuck creates parents at startup).
fn audit_path_writable(path: &str) -> Result<(), String> {
    let target = audit_target(path);
    if target.exists() {
        if target.is_dir() {
            return Err("audit_path is a directory, not a file".into());
        }
        return std::fs::OpenOptions::new()
            .append(true)
            .open(&target)
            .map(|_| ())
            .map_err(|e| format!("not writable: {e}"));
    }
    let mut cur = target.parent();
    while let Some(dir) = cur {
        let candidate = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        if candidate.exists() {
            if !candidate.is_dir() {
                return Err(format!(
                    "ancestor {} is not a directory",
                    candidate.display()
                ));
            }
            return dir_writable(candidate);
        }
        cur = candidate.parent();
    }
    Err("no existing ancestor directory".into())
}

fn audit_len(path: &str) -> Option<u64> {
    let target = audit_target(path);
    std::fs::metadata(&target)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len())
}

fn audit_grew(before: Option<u64>, after: Option<u64>) -> bool {
    match (before, after) {
        (Some(b), Some(a)) => a > b,
        (None, Some(a)) => a > 0,
        _ => false,
    }
}

enum AuditEval {
    Writable(String),
    Unknown,
    Unmet(String),
}

fn status_inner(
    cfg: &AnaphaseConfig,
    probes: bool,
    token: Option<&str>,
    audit_env: Option<&str>,
    gate_url_override: Option<&str>,
) -> Value {
    let mut unmet: Vec<&str> = Vec::new();
    let mut unknown: Vec<&str> = Vec::new();
    let mut detail: Vec<String> = Vec::new();

    // Resolve the local audit source first: the authenticated capability probe
    // both authenticates and persists a real audit row into this path, so its
    // growth is the physical proof of audit capability (Tuck swallows write
    // errors and still answers 200).
    let audit_eval = match read_tuck_audit_path_with_env(cfg, audit_env) {
        Ok(None) => AuditEval::Unknown,
        Err(e) => AuditEval::Unmet(format!("tuck_audit_path unavailable: {e}")),
        Ok(Some(p)) => match audit_path_writable(&p) {
            Ok(()) => AuditEval::Writable(p),
            Err(e) => AuditEval::Unmet(format!("tuck_audit_path cannot write ({p}): {e}")),
        },
    };
    let mut audit_persist_failure: Option<String> = None;

    match cfg.tuck_endpoint.as_ref().filter(|s| !s.trim().is_empty()) {
        None => {
            unmet.push("tuck_endpoint");
            detail.push("tuck_endpoint is not configured".to_string());
        }
        Some(ep) => {
            detail.push(format!("tuck_endpoint = {ep}"));
            if !probes {
                unknown.push("tuck_endpoint");
                detail.push(format!(
                    "tuck_endpoint not probed: gate capability unverified ({ep})"
                ));
            } else {
                match gate_url(Some(ep), gate_url_override) {
                    None => {
                        unmet.push("tuck_endpoint");
                        detail.push(format!("tuck_endpoint gate URL unavailable ({ep})"));
                    }
                    Some(url) => match probe_gate_route(&url) {
                        Err(e) => {
                            unmet.push("tuck_endpoint");
                            detail.push(format!(
                                "tuck_endpoint gate capability unmet ({ep}): {e}"
                            ));
                        }
                        Ok(()) => match &audit_eval {
                            AuditEval::Writable(audit_path) => {
                                let before = audit_len(audit_path);
                                match probe_gate_decision(&url, token.map(str::to_string)) {
                                    Err(e) => {
                                        unmet.push("tuck_endpoint");
                                        detail.push(format!(
                                            "tuck_endpoint gate probe failed ({ep}): {e}"
                                        ));
                                    }
                                    Ok(GateVerdict::GateUnavailable(reason)) => {
                                        unmet.push("tuck_endpoint");
                                        detail.push(format!(
                                            "tuck_endpoint gate unavailable ({ep}): {reason}"
                                        ));
                                    }
                                    Ok(GateVerdict::AuthFailure { kind, reason }) => {
                                        unmet.push("tuck_endpoint");
                                        detail.push(format!(
                                            "tuck_endpoint gate authentication failed ({ep}): {kind:?}: {reason}"
                                        ));
                                    }
                                    Ok(v) => {
                                        let after = audit_len(audit_path);
                                        detail.push(format!(
                                            "tuck_endpoint = {ep} (gate capability verified: {})",
                                            v.label()
                                        ));
                                        if audit_grew(before, after) {
                                            detail.push("tuck_audit_path persisted a probe audit row".into());
                                        } else {
                                            audit_persist_failure = Some(format!(
                                                "tuck_audit_path did not grow after authenticated gate probe ({audit_path})"
                                            ));
                                        }
                                    }
                                }
                            }
                            _ => {
                                unknown.push("tuck_endpoint");
                                detail.push(format!(
                                    "tuck_endpoint gate route responds but authenticated gate/audit capability unverified until Tuck audit_path is known and writable ({ep})"
                                ));
                            }
                        },
                    },
                }
            }
        }
    }

    match audit_eval {
        AuditEval::Unknown => {
            unknown.push("tuck_audit_path");
            detail.push("tuck_audit_path is unknown: tuck_config_path is not configured (Tuck default not copied)".into());
        }
        AuditEval::Unmet(msg) => {
            unmet.push("tuck_audit_path");
            detail.push(msg);
        }
        AuditEval::Writable(p) => {
            detail.push(format!("tuck_audit_path = {p}"));
            if let Some(msg) = audit_persist_failure {
                unmet.push("tuck_audit_path");
                detail.push(msg);
            }
        }
    }

    let state = if !unmet.is_empty() {
        "ungoverned"
    } else if !unknown.is_empty() {
        "indeterminate"
    } else {
        "governed"
    };

    json!({
        "state": state,
        "preconditions_total": PRECONDITIONS,
        "preconditions_readable": known_preconditions(),
        "preconditions_unlocated": unlocated_preconditions(),
        "unmet": unmet,
        "unknown": unknown,
        "detail": detail.join("; "),
    })
}

/// Which preconditions hold, and which cannot be seen. `probes` controls
/// network capability probes only; local audit-source/writability facts are
/// always read. With `probes=false` the endpoint precondition is `unknown`
/// (never silently satisfied), so a fully configured engine is `indeterminate`.
pub fn status(cfg: &AnaphaseConfig, probes: bool) -> Value {
    let token = std::env::var(GATE_TOKEN_ENV).ok();
    let audit_env = std::env::var(TUCK_AUDIT_PATH_ENV).ok();
    let gate_url_env = std::env::var("ANAPHASE_SECURITY_GATE_URL").ok();
    status_inner(
        cfg,
        probes,
        token.as_deref(),
        audit_env.as_deref(),
        gate_url_env.as_deref(),
    )
}

#[cfg(test)]
pub(crate) fn status_for_tests(
    cfg: &AnaphaseConfig,
    probes: bool,
    token: Option<&str>,
    audit_env: Option<&str>,
    gate_url_override: Option<&str>,
) -> Value {
    status_inner(cfg, probes, token, audit_env, gate_url_override)
}

/// B17 for the startup path: a line to log when the engine is not governed.
/// `None` on "governed". Uses the real capability probe (same source as
/// health), so an unreachable or unverified endpoint is never reported as
/// governed.
pub fn warning(cfg: &AnaphaseConfig) -> Option<String> {
    let gov = status(cfg, true);
    let state = gov["state"].as_str().unwrap_or("indeterminate");
    if state == "governed" {
        return None;
    }
    Some(format!(
        "governance: {state} — {} (preconditions known: {}/{})",
        gov["detail"].as_str().unwrap_or(""),
        gov["preconditions_readable"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0),
        gov["preconditions_total"].as_u64().unwrap_or(0),
    ))
}
