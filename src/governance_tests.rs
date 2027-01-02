//! Tests for B17 governance visibility (2026-09-18 two-precondition revision).
//! Excluded from production line budget (`*_tests.rs`).

use crate::config::AnaphaseConfig;
use crate::governance::{
    known_preconditions, status_for_tests, unlocated_preconditions, warning, PRECONDITIONS,
};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("anaphase-gov-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_tuck_config(dir: &Path, audit_path: &str) -> PathBuf {
    let path = dir.join("tuck.toml");
    let body = format!(
        "[gateway]\nenabled = true\nupstream = \"http://127.0.0.1:9/v1\"\naudit_path = \"{}\"\n",
        audit_path
    );
    std::fs::write(&path, body).unwrap();
    path
}

fn configured(tuck: Option<&str>, tuck_cfg: Option<&Path>) -> AnaphaseConfig {
    AnaphaseConfig {
        tuck_endpoint: tuck.map(|s| s.to_string()),
        tuck_config_path: tuck_cfg.map(|p| p.to_string_lossy().to_string()),
        ..Default::default()
    }
}

#[derive(Clone, Copy)]
enum Mode {
    Pass,
    PassNoAuditWrite,
    Reject,
    Hitl,
    Auth403,
    Status503,
    NotGate200,
    Route404,
}

struct MockGate {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    auth_headers: Arc<Mutex<Vec<String>>>,
    posts: Arc<AtomicUsize>,
}

impl MockGate {
    fn start(mode: Mode, audit: Option<PathBuf>, require_auth: bool) -> MockGate {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let auth_headers = Arc::new(Mutex::new(Vec::new()));
        let posts = Arc::new(AtomicUsize::new(0));
        let stop_t = stop.clone();
        let auth_t = auth_headers.clone();
        let posts_t = posts.clone();
        let handle = std::thread::spawn(move || {
            while !stop_t.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => handle_gate_conn(stream, mode, audit.as_deref(), require_auth, &auth_t, &posts_t),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        MockGate { addr, stop, handle: Some(handle), auth_headers, posts }
    }

    fn endpoint(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn post_count(&self) -> usize {
        self.posts.load(Ordering::SeqCst)
    }
}

impl Drop for MockGate {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn header_value(req: &str, name: &str) -> Option<String> {
    req.lines()
        .find(|l| l.to_ascii_lowercase().starts_with(&format!("{}:", name)))
        .and_then(|l| l.split_once(':'))
        .map(|(_, v)| v.trim().to_string())
}

fn handle_gate_conn(
    mut stream: TcpStream,
    mode: Mode,
    audit: Option<&Path>,
    require_auth: bool,
    auth_headers: &Arc<Mutex<Vec<String>>>,
    posts: &Arc<AtomicUsize>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                    let cl = head
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                        .and_then(|l| l.split_once(':'))
                        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if buf.len() >= pos + 4 + cl {
                        break;
                    }
                }
            }
            Err(_) => break,
        }
        if buf.len() > 1_000_000 {
            break;
        }
    }
    let req = String::from_utf8_lossy(&buf).to_string();
    let first = req.lines().next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    let is_gate_path = path == "/v1/security/gate";
    let authorization = header_value(&req, "authorization");
    if method == "POST" {
        posts.fetch_add(1, Ordering::SeqCst);
        auth_headers
            .lock()
            .unwrap()
            .push(authorization.clone().unwrap_or_default());
    }
    let write_audit = |audit: Option<&Path>| {
        if let Some(p) = audit {
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                let _ = f.write_all(b"{\"probe\":true}\n");
            }
        }
    };
    let (status, allow_post, body) = if method == "GET" {
        if !is_gate_path {
            (404, false, "{\"error\":\"not found\"}".to_string())
        } else {
            match mode {
                Mode::NotGate200 => (200, false, "{\"hello\":\"world\"}".to_string()),
                Mode::Route404 => (404, false, "{\"error\":\"not found\"}".to_string()),
                _ => (405, true, "{\"error\":\"method not allowed\"}".to_string()),
            }
        }
    } else if method == "POST" && is_gate_path {
        if require_auth && authorization.as_deref() != Some("Bearer synthetic-token") {
            (401, false, "{\"error\":{\"type\":\"auth_missing\"}}".to_string())
        } else {
            match mode {
                Mode::Auth403 => (403, false, "{\"error\":{\"type\":\"insufficient_scope\"}}".to_string()),
                Mode::Status503 => (503, false, "{\"error\":{\"type\":\"unavailable\"}}".to_string()),
                Mode::NotGate200 | Mode::Route404 => (404, false, "{\"error\":\"not found\"}".to_string()),
                Mode::Pass => {
                    write_audit(audit);
                    (200, false, "{\"decision\":\"pass\",\"reason\":\"mock gate pass\"}".to_string())
                }
                Mode::PassNoAuditWrite => {
                    (200, false, "{\"decision\":\"pass\",\"reason\":\"mock gate pass no write\"}".to_string())
                }
                Mode::Reject => {
                    write_audit(audit);
                    (200, false, "{\"decision\":\"reject\",\"reason\":\"mock policy denied\"}".to_string())
                }
                Mode::Hitl => {
                    write_audit(audit);
                    (200, false, "{\"decision\":\"hitl_required\",\"reason\":\"mock hitl\"}".to_string())
                }
            }
        }
    } else {
        (404, false, "{\"error\":\"not found\"}".to_string())
    };
    let mut resp = format!(
        "HTTP/1.1 {status} OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
        body.len()
    );
    if allow_post {
        resp.push_str("allow: POST\r\n");
    }
    resp.push_str("\r\n");
    resp.push_str(&body);
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

#[test]
fn b17_has_exactly_two_named_preconditions_both_readable() {
    assert_eq!(PRECONDITIONS, 2);
    assert_eq!(known_preconditions(), &["tuck_endpoint", "tuck_audit_path"]);
    assert!(unlocated_preconditions().is_empty());
    let v = status_for_tests(&configured(None, None), false, None, None, None);
    assert_eq!(v["preconditions_total"], 2);
    assert_eq!(v["preconditions_readable"].as_array().unwrap().len(), 2);
    assert_eq!(v["preconditions_unlocated"].as_array().unwrap().len(), 0);
}

#[test]
fn missing_or_unreachable_endpoint_is_ungoverned_even_with_valid_audit_source() {
    let dir = temp_dir("endpoint");
    let audit = dir.join("audit.chain");
    let cfg_path = write_tuck_config(&dir, &audit.to_string_lossy());
    let v = status_for_tests(&configured(None, Some(&cfg_path)), true, Some("synthetic-token"), None, None);
    assert_eq!(v["state"], "ungoverned", "{v}");
    assert!(v["unmet"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("tuck_endpoint")));

    // Port 1 on loopback refuses immediately; audit source is still valid.
    let v = status_for_tests(
        &configured(Some("http://127.0.0.1:1"), Some(&cfg_path)),
        true,
        Some("synthetic-token"),
        None,
        None,
    );
    assert_eq!(v["state"], "ungoverned", "{v}");
    let detail = v["detail"].as_str().unwrap();
    assert!(detail.contains("127.0.0.1:1"), "{detail}");
    assert!(v["unmet"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("tuck_endpoint")));
}

#[test]
fn endpoint_route_without_tuck_config_source_is_indeterminate_not_governed() {
    let gate = MockGate::start(Mode::Pass, None, false);
    let v = status_for_tests(
        &configured(Some(&gate.endpoint()), None),
        true,
        Some("synthetic-token"),
        None,
        None,
    );
    assert_eq!(v["state"], "indeterminate", "{v}");
    assert!(v["unmet"].as_array().unwrap().is_empty(), "{v}");
    assert!(v["unknown"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("tuck_audit_path")));
    assert!(v["unknown"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("tuck_endpoint")));
    let detail = v["detail"].as_str().unwrap();
    assert!(detail.contains("tuck_config_path is not configured"), "{detail}");
    assert!(detail.contains("default not copied"), "{detail}");
    assert_eq!(gate.post_count(), 0, "unverified audit source must not trigger a gate decision write");
}

#[test]
fn probes_false_is_indeterminate_and_never_governed() {
    let dir = temp_dir("probes-off");
    let audit = dir.join("audit.chain");
    let cfg_path = write_tuck_config(&dir, &audit.to_string_lossy());
    let gate = MockGate::start(Mode::Pass, Some(audit.clone()), true);
    let cfg = configured(Some(&gate.endpoint()), Some(&cfg_path));
    let v = status_for_tests(&cfg, false, Some("synthetic-token"), None, None);
    assert_eq!(v["state"], "indeterminate", "{v}");
    assert!(v["unmet"].as_array().unwrap().is_empty(), "{v}");
    assert!(v["unknown"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("tuck_endpoint")));
    assert_eq!(gate.post_count(), 0, "probes=false must not call the gate");
    assert!(!audit.exists(), "probes=false must not create the audit file");
}

#[test]
fn bare_tcp_and_non_tuck_endpoints_are_ungoverned_not_governed() {
    // Bare TCP listener accepts then closes: an open port is not a gate.
    let dir = temp_dir("bare");
    let audit = dir.join("audit.chain");
    let cfg_path = write_tuck_config(&dir, &audit.to_string_lossy());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        if let Ok((s, _)) = listener.accept() {
            drop(s);
        }
    });
    let cfg = configured(Some(&format!("http://{addr}")), Some(&cfg_path));
    let v = status_for_tests(&cfg, true, Some("synthetic-token"), None, None);
    let _ = handle.join();
    assert_eq!(v["state"], "ungoverned", "{v}");
    assert!(v["unmet"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("tuck_endpoint")));

    for mode in [Mode::NotGate200, Mode::Route404] {
        let gate = MockGate::start(mode, Some(audit.clone()), true);
        let v = status_for_tests(
            &configured(Some(&gate.endpoint()), Some(&cfg_path)),
            true,
            Some("synthetic-token"),
            None,
            None,
        );
        assert_eq!(v["state"], "ungoverned", "{v}");
        assert!(v["unmet"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("tuck_endpoint")));
        assert_eq!(gate.post_count(), 0, "non-gate route must not receive a gate POST");
    }
}

// guards: audit-growth-required
#[test]
fn port_open_but_audit_cannot_persist_is_ungoverned_not_governed() {
    // Deterministic "cannot persist": /dev/null is not a directory, so no
    // writable ancestor exists for /dev/null/audit.chain even when running as root.
    let dir = temp_dir("unwritable");
    let gate = MockGate::start(Mode::Pass, None, true);
    let cfg_unwritable = write_tuck_config(&dir, "/dev/null/audit.chain");
    let v = status_for_tests(
        &configured(Some(&gate.endpoint()), Some(&cfg_unwritable)),
        true,
        Some("synthetic-token"),
        None,
        None,
    );
    assert_eq!(v["state"], "ungoverned", "{v}");
    assert!(v["unmet"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("tuck_audit_path")));
    assert!(v["detail"].as_str().unwrap().contains("cannot write"), "{v}");
    assert_eq!(gate.post_count(), 0, "unwritable audit target must not be used as a probe");

    // audit_path pointing at a directory is not a file chain either.
    let as_dir = dir.to_string_lossy().to_string();
    let cfg_dir = write_tuck_config(&dir, &as_dir);
    let v = status_for_tests(
        &configured(Some(&gate.endpoint()), Some(&cfg_dir)),
        true,
        Some("synthetic-token"),
        None,
        None,
    );
    assert_eq!(v["state"], "ungoverned", "{v}");
    assert!(v["detail"].as_str().unwrap().contains("directory"), "{v}");

    // Tuck gate answers 200 but does not append to the promised audit file:
    // access(W_OK) alone is not proof of persistence; the real probe must grow it.
    let audit = dir.join("audit-no-write.chain");
    let cfg_no_write = write_tuck_config(&dir, &audit.to_string_lossy());
    let gate_no_write = MockGate::start(Mode::PassNoAuditWrite, None, true);
    let v = status_for_tests(
        &configured(Some(&gate_no_write.endpoint()), Some(&cfg_no_write)),
        true,
        Some("synthetic-token"),
        None,
        None,
    );
    assert_eq!(v["state"], "ungoverned", "{v}");
    assert!(v["unmet"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("tuck_audit_path")));
    assert!(v["detail"].as_str().unwrap().contains("did not grow"), "{v}");
    assert_eq!(gate_no_write.post_count(), 1);
}

// guards: auth-failure-blocks
#[test]
fn auth_failure_and_gate_unavailable_are_ungoverned_not_governed() {
    let dir = temp_dir("auth");
    let audit = dir.join("audit.chain");
    let cfg_path = write_tuck_config(&dir, &audit.to_string_lossy());

    // Missing token: Tuck gate returns 401; not governed.
    let gate = MockGate::start(Mode::Pass, Some(audit.clone()), true);
    let cfg = configured(Some(&gate.endpoint()), Some(&cfg_path));
    let v = status_for_tests(&cfg, true, None, None, None);
    assert_eq!(v["state"], "ungoverned", "{v}");
    assert!(v["unmet"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("tuck_endpoint")));
    assert!(v["detail"].as_str().unwrap().contains("authentication failed"), "{v}");

    // Wrong token also 401.
    let v = status_for_tests(&cfg, true, Some("wrong-token"), None, None);
    assert_eq!(v["state"], "ungoverned", "{v}");
    assert!(v["detail"].as_str().unwrap().contains("authentication failed"), "{v}");

    // Correct token but insufficient scope / gate unavailable.
    for mode in [Mode::Auth403, Mode::Status503] {
        let gate = MockGate::start(mode, Some(audit.clone()), true);
        let cfg = configured(Some(&gate.endpoint()), Some(&cfg_path));
        let v = status_for_tests(&cfg, true, Some("synthetic-token"), None, None);
        assert_eq!(v["state"], "ungoverned", "{v}");
        assert!(v["unmet"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("tuck_endpoint")), "{v}");
    }
}

#[test]
fn policy_reject_and_hitl_still_prove_authenticated_gate_capability() {
    let dir = temp_dir("policy-verdicts");
    for mode in [Mode::Reject, Mode::Hitl] {
        let audit = dir.join(format!("audit-{}.chain", matches!(mode, Mode::Reject) as u8));
        let cfg_path = write_tuck_config(&dir, &audit.to_string_lossy());
        let gate = MockGate::start(mode, Some(audit.clone()), true);
        let v = status_for_tests(
            &configured(Some(&gate.endpoint()), Some(&cfg_path)),
            true, Some("synthetic-token"), None, None);
        assert_eq!(v["state"], "governed", "{v}");
        assert!(audit.exists());
    }
}

#[test]
fn empty_or_missing_or_unreadable_audit_source_is_ungoverned() {
    let dir = temp_dir("empty-source");
    let empty = write_tuck_config(&dir, "");
    let v = status_for_tests(&configured(Some("tuck.invalid:1"), Some(&empty)), false, None, None, None);
    assert_eq!(v["state"], "ungoverned", "{v}");
    assert!(v["detail"].as_str().unwrap().contains("empty"), "{v}");

    let missing_cfg = dir.join("missing.toml");
    let v = status_for_tests(
        &configured(Some("tuck.invalid:1"), Some(&missing_cfg)),
        false,
        None,
        None,
        None,
    );
    assert_eq!(v["state"], "ungoverned", "{v}");
    assert!(v["unmet"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("tuck_audit_path")));

    let bad = dir.join("bad.toml");
    std::fs::write(&bad, "[gateway\nnot = toml").unwrap();
    let v = status_for_tests(&configured(Some("tuck.invalid:1"), Some(&bad)), false, None, None, None);
    assert_eq!(v["state"], "ungoverned", "{v}");
    assert!(v["detail"].as_str().unwrap().contains("parse Tuck config"), "{v}");

    let no_gateway = dir.join("no-gateway.toml");
    std::fs::write(&no_gateway, "[server]\nport = 1\n").unwrap();
    let v = status_for_tests(
        &configured(Some("tuck.invalid:1"), Some(&no_gateway)),
        false,
        None,
        None,
        None,
    );
    assert_eq!(v["state"], "ungoverned", "{v}");
    assert!(v["detail"].as_str().unwrap().contains("no gateway.audit_path"), "{v}");
}

// guards: governance-states, probes-false-never-governed
#[test]
fn probes_false_never_governed_and_real_probe_reaches_governed() {
    let dir = temp_dir("governed");
    let audit = dir.join("audit.chain");
    let cfg_path = write_tuck_config(&dir, &audit.to_string_lossy());
    let gate = MockGate::start(Mode::Pass, Some(audit.clone()), true);
    let cfg = configured(Some(&gate.endpoint()), Some(&cfg_path));

    // probes=false: local source is writable, but endpoint is unverified ⇒ indeterminate.
    let v = status_for_tests(&cfg, false, Some("synthetic-token"), None, None);
    assert_eq!(v["state"], "indeterminate", "{v}");
    assert!(v["unknown"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("tuck_endpoint")));
    assert!(!audit.exists(), "writability check must not create the audit file");

    // Real capability probe: route + authenticated gate + observed audit growth.
    let v = status_for_tests(&cfg, true, Some("synthetic-token"), None, None);
    assert_eq!(v["state"], "governed", "{v}");
    assert!(v["unmet"].as_array().unwrap().is_empty(), "{v}");
    assert!(v["unknown"].as_array().unwrap().is_empty(), "{v}");
    assert_eq!(gate.post_count(), 1);
    let auth = gate.auth_headers.lock().unwrap().clone();
    assert_eq!(auth, vec!["Bearer synthetic-token"]);
    assert!(audit.exists(), "probe must have written a real audit row");
    let first = std::fs::read_to_string(&audit).unwrap();
    assert!(!first.is_empty());
}

#[test]
fn audit_env_override_is_effective_source_when_configured() {
    let dir = temp_dir("audit-env");
    let env_audit = dir.join("env-audit.chain");
    // File points at an unwritable path: if status ignored the env override it
    // would report ungoverned. Tuck's non-empty env override is the effective source.
    let cfg_path = write_tuck_config(&dir, "/dev/null/audit.chain");
    let gate = MockGate::start(Mode::Pass, Some(env_audit.clone()), true);
    let cfg = configured(Some(&gate.endpoint()), Some(&cfg_path));
    let env_value = env_audit.to_string_lossy().to_string();
    let v = status_for_tests(&cfg, true, Some("synthetic-token"), Some(&env_value), None);
    assert_eq!(v["state"], "governed", "{v}");
    assert!(v["detail"].as_str().unwrap().contains("env-audit.chain"), "{v}");
    assert!(env_audit.exists(), "mock gate must append to the env-selected audit path");

    // Empty env override is ignored (Tuck ignores empty values), so the file is used.
    let v = status_for_tests(&cfg, true, Some("synthetic-token"), Some("  "), None);
    assert_eq!(v["state"], "ungoverned", "{v}");
    assert!(v["unmet"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("tuck_audit_path")));
}

#[test]
fn real_endpoint_probe_transitions_ungoverned_to_governed() {
    let dir = temp_dir("probe");
    let audit = dir.join("audit.chain");
    let cfg_path = write_tuck_config(&dir, &audit.to_string_lossy());
    let gate = MockGate::start(Mode::Pass, Some(audit.clone()), true);
    let cfg = configured(Some(&gate.endpoint()), Some(&cfg_path));

    let v = status_for_tests(&cfg, true, Some("synthetic-token"), None, None);
    assert_eq!(v["state"], "governed", "{v}");
    drop(gate);
    let v = status_for_tests(&cfg, true, Some("synthetic-token"), None, None);
    assert_eq!(v["state"], "ungoverned", "closed gate must transition to ungoverned: {v}");
    assert!(v["unmet"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("tuck_endpoint")));
}

#[test]
fn warning_fires_for_both_non_governed_states_with_full_count() {
    let ungoverned = warning(&configured(None, None)).expect("must warn");
    assert!(ungoverned.contains("ungoverned"), "{ungoverned}");
    assert!(ungoverned.contains("known: 2/2"), "{ungoverned}");
    let gate = MockGate::start(Mode::Pass, None, false);
    let indeterminate = warning(&configured(Some(&gate.endpoint()), None)).expect("must warn");
    assert!(indeterminate.contains("indeterminate"), "{indeterminate}");
    assert!(indeterminate.contains("known: 2/2"), "{indeterminate}");
    // The old false-positive shape: unreachable endpoint + no audit source used
    // to be reported `governed` with no warning. It must now warn ungoverned.
    let bad = warning(&configured(Some("tuck.invalid:1"), None)).expect("must warn");
    assert!(bad.contains("ungoverned"), "{bad}");

    // A fully probed, authenticated, audit-persisting gate emits no warning.
    let dir = temp_dir("warn-governed");
    let audit = dir.join("audit.chain");
    let cfg_path = write_tuck_config(&dir, &audit.to_string_lossy());
    let gate = MockGate::start(Mode::Pass, Some(audit), false);
    let cfg = configured(Some(&gate.endpoint()), Some(&cfg_path));
    assert!(warning(&cfg).is_none(), "governed must not emit a startup warning");
}

#[test]
fn health_payload_carries_governance_separately_from_ok() {
    let v = crate::health::checks(&configured(None, None));
    assert_eq!(v["ok"], true);
    assert_eq!(v["governance"]["state"], "ungoverned");
    let dir = temp_dir("health");
    let audit = dir.join("audit.chain");
    let cfg_path = write_tuck_config(&dir, &audit.to_string_lossy());
    let v = crate::health::checks(&configured(None, Some(&cfg_path)));
    assert_eq!(v["governance"]["state"], "ungoverned", "tuck endpoint still missing: {v}");

    // Health must not call a bare TCP listener a healthy Tuck gate.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        if let Ok((s, _)) = listener.accept() {
            drop(s);
        }
    });
    let cfg = configured(Some(&format!("http://{addr}")), Some(&cfg_path));
    let v = crate::health::checks(&cfg);
    let _ = handle.join();
    assert_eq!(v["ok"], false, "{v}");
    let tuck = v["checks"].as_array().unwrap().iter().find(|c| c["name"] == "tuck").unwrap();
    assert_eq!(tuck["ok"], false, "{v}");
    assert_eq!(v["governance"]["state"], "ungoverned", "{v}");
}

// guards: config-fields-classified
#[test]
fn every_option_config_field_is_classified() {
    const NOT_A_PRECONDITION: &[&str] = &[
        "cellrix_endpoint",
        "flowmodus_contract_endpoint",
        "mind_endpoint",
        "tentacle_endpoint",
        // Pointer to the Tuck config that is the source for tuck_audit_path;
        // its absence makes audit_path unknown, not itself a precondition.
        "tuck_config_path",
        "reasoning_api_key",
        "reasoning_endpoint",
        "reasoning_max_tokens",
        "reasoning_model",
        "reasoning_supplier_id",
        "reasoning_redact_patterns",
        "reasoning_route_tier",
        // R3/R4-A routing selection (ADR-0061/ADR-0062): Foundation startup
        // preflight enforces explicit binding; these fields do not change
        // whether Tuck governance is configured.
        "reasoning_route_binding",
        "reasoning_allowed_supplier_ids",
        "reasoning_trace_max_chars",
        "judge_endpoint",
        "judge_model",
        "bind_state_path",
        // CAP HTTP listen address (ADR-0059), a network-boundary setting, not
        // a Tuck governance prerequisite.
        "cap_http_bind",
        "events_log_path",
        "gene_lock_path",
        "reasoning_trace_path",
        "session_events_path",
        "session_notes_path",
        "mode",
        "smoke_input",
    ];

    let src = include_str!("config.rs");
    let mut found: Vec<String> = Vec::new();
    for line in src.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("pub ") {
            if let Some((name, ty)) = rest.split_once(':') {
                if ty.trim_start().starts_with("Option<") {
                    found.push(name.trim().to_string());
                }
            }
        }
    }
    found.sort();
    found.dedup();
    assert!(found.len() > 15, "config scan lost shape: {found:?}");
    assert!(
        found.contains(&"tuck_config_path".to_string()),
        "source pointer field must exist: {found:?}"
    );

    let mut unclassified = Vec::new();
    for name in &found {
        let is_precondition = known_preconditions().contains(&name.as_str())
            || unlocated_preconditions().contains(&name.as_str());
        if !is_precondition && !NOT_A_PRECONDITION.contains(&name.as_str()) {
            unclassified.push(name.clone());
        }
    }
    assert!(unclassified.is_empty(), "unclassified Option config fields: {unclassified:?}");

    for name in known_preconditions() {
        if name == &"tuck_audit_path" {
            // Sourced from the Tuck config reached through tuck_config_path.
            assert!(found.contains(&"tuck_config_path".to_string()));
        } else {
            assert!(found.contains(&name.to_string()), "`: {name}` has no Option field");
        }
    }
}
