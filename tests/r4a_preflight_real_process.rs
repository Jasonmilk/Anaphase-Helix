//! R4-A real-process preflight matrix (2027-01-02, ADR-0062).
//!
//! Runs the compiled `anaphase` binary with default runtime (no
//! `--runtime`, `ANAPHASE_RUNTIME` removed) and the compiled `up` binary
//! against local mock FlowModus/upstream services. Proves: missing/blank
//! binding + Tuck strict/access/gate-auth misconfigurations exit 2 before
//! HTTP bind, before FlowModus/upstream calls, without state writes, without
//! leaking secrets; explicit `direct` warns and reaches HTTP bind.

mod r3_support;

use r3_support::{free_loopback_port, FlowMock, ModelSpec, UpstreamMock};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const UPSTREAM_SECRET: &str = "synthetic-matrix-upstream-secret";
const BAD_GATE_HASH: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const GATE_SECRET: &str = "synthetic-matrix-gate-secret";
const EMPTY_SCOPES_MARK: &str = "EMPTY_SCOPES";

struct TempDir(PathBuf);
impl std::ops::Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_dir(tag: &str) -> TempDir {
    let dir = std::env::temp_dir().join(format!("r4a-{tag}-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    TempDir(dir)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

#[derive(Clone, Copy)]
enum Binding {
    Missing,
    Blank,
    Direct,
    Tuck,
}

struct Case<'a> {
    name: &'a str,
    binding: Binding,
    strict: bool,
    upstreams: bool,
    access_rules_path: bool,
    access_observe_only: bool,
    gate_auth: bool,
    gate_hash: Option<&'a str>,
    expected: &'a str,
    access_file: Option<&'a str>,
}

fn write_tuck_config(dir: &Path, flow_upstream: &str, case: &Case<'_>) -> PathBuf {
    let rules = dir.join("access-rules.json");
    let rules_display = rules.display().to_string();
    if let Some(body) = case.access_file {
        std::fs::write(&rules, body).unwrap();
    }
    let mut cfg = String::new();
    cfg.push_str("[server]\nhost = \"127.0.0.1\"\nport = 60999\n\n[gateway]\n");
    cfg.push_str("enabled = true\nupstream = \"\"\n");
    cfg.push_str("api_key = \"synthetic-tuck-gateway-api-key\"\n");
    cfg.push_str(&format!(
        "audit_path = \"{}\"\n",
        dir.join("audit.chain").display()
    ));
    if case.strict {
        cfg.push_str("route_tier_strict = true\n");
    }
    if case.access_rules_path {
        cfg.push_str(&format!("access_rules_path = \"{rules_display}\"\n"));
    }
    cfg.push_str(&format!(
        "access_observe_only = {}\n\n",
        case.access_observe_only
    ));
    if case.upstreams {
        cfg.push_str(&format!(
            "[[gateway.upstreams]]\ntier = \"local\"\nbase_url = \"{flow_upstream}\"\nupstream_key = \"{UPSTREAM_SECRET}\"\n\n"
        ));
    }
    if case.gate_auth {
        let raw_hash = case
            .gate_hash
            .map(str::to_string)
            .unwrap_or_else(|| sha256_hex(GATE_SECRET.as_bytes()));
        let scopes = if raw_hash == EMPTY_SCOPES_MARK {
            "[]"
        } else {
            "[\"anaphase\"]"
        };
        let hash = if raw_hash == EMPTY_SCOPES_MARK {
            sha256_hex(GATE_SECRET.as_bytes())
        } else {
            raw_hash
        };
        cfg.push_str(&format!(
            "[[gateway.gate_auth_keys]]\nkey_id = \"anaphase-matrix\"\nprincipal = \"anaphase\"\nkey_sha256 = \"{hash}\"\nallowed_scopes = {scopes}\nnot_after = \"2035-01-01T00:00:00Z\"\nrevoked = false\n"
        ));
    }
    let path = dir.join("tuck.toml");
    std::fs::write(&path, cfg).unwrap();
    path
}

fn write_anaphase_config(
    dir: &Path,
    port: u16,
    binding: Binding,
    tuck_config: &Path,
    flowmodus_url: &str,
) -> (PathBuf, PathBuf) {
    let events = dir.join("events");
    std::fs::create_dir_all(&events).unwrap();
    let bind_state = dir.join("bind-state.json");
    let mut cfg = format!(
        "[anaphase]\ncap_http_enabled = true\ncap_http_port = {port}\ncap_http_bind = \"127.0.0.1\"\ncap_http_allow_unauthenticated = true\nmind_endpoint = \"http://127.0.0.1:9\"\ntentacle_endpoint = \"http://127.0.0.1:9\"\ntuck_endpoint = \"http://127.0.0.1:9\"\nreasoning_endpoint = \"http://127.0.0.1:9/v1\"\nreasoning_model = \"mock-model\"\nreasoning_api_key = \"synthetic-anaphase-key\"\nflowmodus_contract_endpoint = \"{flowmodus_url}\"\n"
    );
    match binding {
        Binding::Missing => {}
        Binding::Blank => cfg.push_str("reasoning_route_binding = \"   \"\n"),
        Binding::Direct => cfg.push_str("reasoning_route_binding = \"direct\"\n"),
        Binding::Tuck => {
            cfg.push_str("reasoning_route_binding = \"tuck\"\nreasoning_route_tier = \"local\"\nreasoning_allowed_supplier_ids = [\"local\"]\n");
            cfg.push_str(&format!(
                "tuck_config_path = \"{}\"\n",
                tuck_config.display()
            ));
        }
    }
    cfg.push_str(&format!(
        "session_events_path = \"{}\"\nbind_state_path = \"{}\"\n",
        events.display(),
        bind_state.display()
    ));
    let path = dir.join("anaphase.toml");
    std::fs::write(&path, cfg).unwrap();
    (path, bind_state)
}

fn port_open(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &format!("127.0.0.1:{port}").parse().unwrap(),
        Duration::from_millis(120),
    )
    .is_ok()
}

fn wait_exit(
    child: &mut std::process::Child,
    timeout: Duration,
) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().ok().flatten() {
            Some(status) => return Some(status),
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            None => return None,
        }
    }
}

fn assert_no_secret(text: &str, case: &str) {
    assert!(
        !text.contains(UPSTREAM_SECRET),
        "{case}: upstream_key leaked in output"
    );
    assert!(
        !text.contains(BAD_GATE_HASH),
        "{case}: bad key_sha256 leaked in output"
    );
    assert!(
        !text.contains(GATE_SECRET),
        "{case}: gate secret leaked in output"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r4a_anaphase_default_runtime_real_process_red_matrix() {
    let upstream = UpstreamMock::start("r4a-matrix").await;
    let flow = FlowMock::start(
        vec![ModelSpec::new("local", "mock-model", &upstream.base)],
        "sha256:r4a-matrix",
    )
    .await;
    let evidence_root = std::env::var("R4A_EVIDENCE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("r4a-evidence"));
    let ev_root = evidence_root.join("red");
    std::fs::create_dir_all(&ev_root).unwrap();

    let cases: Vec<Case<'_>> = vec![
        Case {
            name: "missing-binding",
            binding: Binding::Missing,
            strict: true,
            upstreams: true,
            access_rules_path: true,
            access_observe_only: false,
            gate_auth: true,
            gate_hash: None,
            expected: "reasoning_route_binding_required",
            access_file: Some(
                r#"[{"id":"allow-numbers","scope":"anaphase","capability":"numbers","effect":"allow"}]"#,
            ),
        },
        Case {
            name: "blank-binding",
            binding: Binding::Blank,
            strict: true,
            upstreams: true,
            access_rules_path: true,
            access_observe_only: false,
            gate_auth: true,
            gate_hash: None,
            expected: "reasoning_route_binding_required",
            access_file: Some(
                r#"[{"id":"allow-numbers","scope":"anaphase","capability":"numbers","effect":"allow"}]"#,
            ),
        },
        Case {
            name: "missing-strict",
            binding: Binding::Tuck,
            strict: false,
            upstreams: true,
            access_rules_path: true,
            access_observe_only: false,
            gate_auth: true,
            gate_hash: None,
            expected: "route_tier_strict_required",
            access_file: Some(
                r#"[{"id":"allow-numbers","scope":"anaphase","capability":"numbers","effect":"allow"}]"#,
            ),
        },
        Case {
            name: "missing-upstreams",
            binding: Binding::Tuck,
            strict: true,
            upstreams: false,
            access_rules_path: true,
            access_observe_only: false,
            gate_auth: true,
            gate_hash: None,
            expected: "tuck_upstream_missing",
            access_file: Some(
                r#"[{"id":"allow-numbers","scope":"anaphase","capability":"numbers","effect":"allow"}]"#,
            ),
        },
        Case {
            name: "missing-access-path",
            binding: Binding::Tuck,
            strict: true,
            upstreams: true,
            access_rules_path: false,
            access_observe_only: false,
            gate_auth: true,
            gate_hash: None,
            expected: "tuck_access_rules_path_required",
            access_file: None,
        },
        Case {
            name: "access-file-missing",
            binding: Binding::Tuck,
            strict: true,
            upstreams: true,
            access_rules_path: true,
            access_observe_only: false,
            gate_auth: true,
            gate_hash: None,
            expected: "tuck_access_rules_unreadable",
            access_file: None,
        },
        Case {
            name: "access-empty",
            binding: Binding::Tuck,
            strict: true,
            upstreams: true,
            access_rules_path: true,
            access_observe_only: false,
            gate_auth: true,
            gate_hash: None,
            expected: "tuck_access_table_empty",
            access_file: Some("[]"),
        },
        Case {
            name: "access-bad-json",
            binding: Binding::Tuck,
            strict: true,
            upstreams: true,
            access_rules_path: true,
            access_observe_only: false,
            gate_auth: true,
            gate_hash: None,
            expected: "tuck_access_table_invalid",
            access_file: Some("{not-json"),
        },
        Case {
            name: "access-object-default-allow",
            binding: Binding::Tuck,
            strict: true,
            upstreams: true,
            access_rules_path: true,
            access_observe_only: false,
            gate_auth: true,
            gate_hash: None,
            expected: "tuck_access_default_action_not_deny",
            access_file: Some(r#"{"default_action":"allow","rules":[]}"#),
        },
        Case {
            name: "access-observe-only-true",
            binding: Binding::Tuck,
            strict: true,
            upstreams: true,
            access_rules_path: true,
            access_observe_only: true,
            gate_auth: true,
            gate_hash: None,
            expected: "tuck_access_observe_only_must_be_false",
            access_file: Some(
                r#"[{"id":"allow-numbers","scope":"anaphase","capability":"numbers","effect":"allow"}]"#,
            ),
        },
        Case {
            name: "missing-gate-auth",
            binding: Binding::Tuck,
            strict: true,
            upstreams: true,
            access_rules_path: true,
            access_observe_only: false,
            gate_auth: false,
            gate_hash: None,
            expected: "tuck_gate_auth_keys_missing",
            access_file: Some(
                r#"[{"id":"allow-numbers","scope":"anaphase","capability":"numbers","effect":"allow"}]"#,
            ),
        },
        Case {
            name: "invalid-gate-key-hash-malformed",
            binding: Binding::Tuck,
            strict: true,
            upstreams: true,
            access_rules_path: true,
            access_observe_only: false,
            gate_auth: true,
            gate_hash: Some(BAD_GATE_HASH),
            expected: "tuck_config_malformed",
            access_file: Some(
                r#"[{"id":"allow-numbers","scope":"anaphase","capability":"numbers","effect":"allow"}]"#,
            ),
        },
        Case {
            name: "empty-gate-key-scopes",
            binding: Binding::Tuck,
            strict: true,
            upstreams: true,
            access_rules_path: true,
            access_observe_only: false,
            gate_auth: true,
            gate_hash: Some(EMPTY_SCOPES_MARK),
            expected: "tuck_gate_auth_key_invalid",
            access_file: Some(
                r#"[{"id":"allow-numbers","scope":"anaphase","capability":"numbers","effect":"allow"}]"#,
            ),
        },
    ];

    for case in &cases {
        let dir = temp_dir(case.name);
        let tuck_cfg = dir.join("tuck.toml");
        if case.binding_is_tuck() {
            write_tuck_config(&dir, &upstream.base, case);
        }
        let ana_port = free_loopback_port();
        let (cfg_path, bind_state) =
            write_anaphase_config(&dir, ana_port, case.binding, &tuck_cfg, &flow.base);
        let out_path = dir.join("anaphase.stdout");
        let err_path = dir.join("anaphase.stderr");
        let out = std::fs::File::create(&out_path).unwrap();
        let err = std::fs::File::create(&err_path).unwrap();
        let contract_before = flow.contract_calls();
        let route_before = flow.route_calls();
        let hits_before = upstream.hit_count();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_anaphase"));
        cmd.current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["--config", cfg_path.to_str().unwrap()])
            .env_remove("ANAPHASE_RUNTIME")
            .env_remove("ANAPHASE_TUCK_CONFIG")
            .env_remove("ANAPHASE_FLOWMODUS_CONTRACT_ENDPOINT")
            .env_remove("ANAPHASE_CAP_HTTP_ALLOW_UNAUTHENTICATED")
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err));
        let mut child = cmd.spawn().expect("spawn anaphase");
        let status = wait_exit(&mut child, Duration::from_secs(12));
        if status.is_none() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
        let stdout = std::fs::read_to_string(&out_path).unwrap_or_default();
        let code = status.and_then(|s| s.code());
        let port_is_open = port_open(ana_port);
        let state_exists = bind_state.exists();
        let contract_delta = flow.contract_calls() - contract_before;
        let route_delta = flow.route_calls() - route_before;
        let upstream_delta = upstream.hit_count() - hits_before;

        assert_eq!(
            code,
            Some(2),
            "{}: expected exit 2, stderr:\n{stderr}",
            case.name
        );
        assert!(
            stderr.contains(case.expected),
            "{}: stderr missing `{}`:\n{stderr}",
            case.name,
            case.expected
        );
        if case.binding_is_tuck() {
            assert!(
                stderr.contains("tuck_binding_preflight_failed"),
                "{}: missing tuck preflight prefix:\n{stderr}",
                case.name
            );
        }
        assert!(
            !port_is_open,
            "{}: preflight failure must not bind HTTP port",
            case.name
        );
        assert!(
            !state_exists,
            "{}: preflight failure must not write bind state",
            case.name
        );
        assert_eq!(
            contract_delta, 0,
            "{}: local preflight failure must not call FlowModus contract",
            case.name
        );
        assert_eq!(
            route_delta, 0,
            "{}: local preflight failure must not call FlowModus route",
            case.name
        );
        assert_eq!(
            upstream_delta, 0,
            "{}: local preflight failure must not hit upstream",
            case.name
        );
        assert_no_secret(&stderr, case.name);
        assert_no_secret(&stdout, case.name);

        let ev = ev_root.join(case.name);
        std::fs::create_dir_all(&ev).unwrap();
        std::fs::write(
            ev.join("summary.json"),
            serde_json::to_string_pretty(&json!({
                "case": case.name,
                "runtime_arg": null,
                "ANAPHASE_RUNTIME": "removed (default Foundation)",
                "expected_error": case.expected,
                "exit_code": code,
                "port_open": port_is_open,
                "bind_state_exists": state_exists,
                "flowmodus_contract_calls_delta": contract_delta,
                "flowmodus_route_calls_delta": route_delta,
                "upstream_hits_delta": upstream_delta,
                "secret_leak": false,
            }))
            .unwrap(),
        )
        .unwrap();
        println!(
            "R4A_RED case={} exit={:?} expected={} port_open={} state={} contract_delta={} route_delta={} upstream_delta={}",
            case.name, code, case.expected, port_is_open, state_exists, contract_delta, route_delta, upstream_delta
        );
    }
}

impl Case<'_> {
    fn binding_is_tuck(&self) -> bool {
        matches!(self.binding, Binding::Tuck)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r4a_anaphase_default_runtime_explicit_direct_warns_and_reaches_http_bind() {
    let dir = temp_dir("direct-warn");
    let port = free_loopback_port();
    let missing_tuck = dir.join("no-tuck.toml");
    let (cfg_path, _bind_state) = write_anaphase_config(
        &dir,
        port,
        Binding::Direct,
        &missing_tuck,
        "http://127.0.0.1:9",
    );
    let out_path = dir.join("direct.stdout");
    let err_path = dir.join("direct.stderr");
    let out = std::fs::File::create(&out_path).unwrap();
    let err = std::fs::File::create(&err_path).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_anaphase"));
    cmd.current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["--config", cfg_path.to_str().unwrap()])
        .env_remove("ANAPHASE_RUNTIME")
        .env_remove("ANAPHASE_TUCK_CONFIG")
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));
    let mut child = cmd.spawn().expect("spawn anaphase direct");
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut opened = false;
    let mut early_exit = None;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            early_exit = Some(status);
            break;
        }
        if port_open(port) {
            opened = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
    let warning =
        stderr.contains("reasoning_route_binding=direct is for development/compatibility only");
    if opened {
        let _ = child.kill();
        let _ = child.wait();
    } else if child.try_wait().unwrap().is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    assert!(
        early_exit.map(|s| s.code()) != Some(Some(2)),
        "explicit direct must not be rejected as missing binding; stderr:\n{stderr}"
    );
    assert!(
        opened,
        "explicit direct should reach HTTP bind; early_exit={early_exit:?} stderr:\n{stderr}"
    );
    assert!(
        warning,
        "explicit direct must print development/compatibility warning:\n{stderr}"
    );
    assert!(
        !stderr.contains("reasoning_route_binding_required"),
        "explicit direct must not fail with required error:\n{stderr}"
    );
    assert_no_secret(&stderr, "direct-warn");
    println!("R4A_DIRECT exit_not_2=true port_open={opened} warning=true");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r4a_up_default_tuck_strict_red_fails_before_state_or_subprocess() {
    let upstream = UpstreamMock::start("r4a-up-red").await;
    let flow = FlowMock::start(
        vec![ModelSpec::new("local", "mock-model", &upstream.base)],
        "sha256:r4a-up-red",
    )
    .await;
    let dir = temp_dir("up-red");
    let state_dir = dir.join("state");
    let events = dir.join("events");
    std::fs::create_dir_all(&events).unwrap();
    let tuck_cfg = dir.join("tuck.toml");
    let strict_false = Case {
        name: "up-strict-false",
        binding: Binding::Tuck,
        strict: false,
        upstreams: true,
        access_rules_path: true,
        access_observe_only: false,
        gate_auth: true,
        gate_hash: None,
        expected: "route_tier_strict_required",
        access_file: Some(
            r#"[{"id":"allow-numbers","scope":"anaphase","capability":"numbers","effect":"allow"}]"#,
        ),
    };
    write_tuck_config(&dir, &upstream.base, &strict_false);
    let port = free_loopback_port();
    let cfg_path = dir.join("up.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"[anaphase]
cap_http_enabled = true
cap_http_port = {port}
mind_endpoint = "http://127.0.0.1:9"
tentacle_endpoint = "http://127.0.0.1:9"
tuck_endpoint = "http://127.0.0.1:9"
reasoning_endpoint = "http://127.0.0.1:9/v1"
reasoning_model = "mock-model"
reasoning_api_key = "synthetic-anaphase-key"
reasoning_route_binding = "tuck"
reasoning_route_tier = "local"
reasoning_allowed_supplier_ids = ["local"]
flowmodus_contract_endpoint = "{}"
tuck_config_path = "{}"
session_events_path = "{}"
bind_state_path = "{}"
"#,
            flow.base,
            tuck_cfg.display(),
            events.display(),
            dir.join("bind-state.json").display()
        ),
    )
    .unwrap();
    let out_path = dir.join("up.stdout");
    let err_path = dir.join("up.stderr");
    let out = std::fs::File::create(&out_path).unwrap();
    let err = std::fs::File::create(&err_path).unwrap();
    let contract_before = flow.contract_calls();
    let hits_before = upstream.hit_count();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_up"));
    cmd.current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("ANAPHASE_RUNTIME")
        .env_remove("ANAPHASE_TENTACLE_CALLER_KEY")
        .env_remove("ANAPHASE_TENTACLE_CALLER_KEY_FILE")
        .env("ANAPHASE_CONFIG", &cfg_path)
        .env("ANAPHASE_TUCK_CONFIG", &tuck_cfg)
        .env("HELIX_TUCK_CONFIG", &tuck_cfg)
        .env("HELIX_TUCK", "/nonexistent/tuck-must-not-start")
        .env("HELIX_TENTACLE", "/nonexistent/tentacle-must-not-start")
        .env("HELIX_TENTACLE_OPERATOR", "/bin/sh")
        .env("HELIX_LIVE_AGENT", "/bin/sh")
        .env("HELIX_MIND_BIN", "/nonexistent/mind-must-not-start")
        .env("HELIX_CHAIN_FILE", "/nonexistent/chain.json")
        .env("HELIX_UP_STATE_DIR", &state_dir)
        .env("WEB_PORT", free_loopback_port().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));
    let mut child = cmd.spawn().expect("spawn up");
    let status = wait_exit(&mut child, Duration::from_secs(15));
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
    let stdout = std::fs::read_to_string(&out_path).unwrap_or_default();
    let combined = format!("{stdout}\n{stderr}");
    let code = status.and_then(|s| s.code());
    assert_eq!(
        code,
        Some(2),
        "up preflight failure must exit 2; output:\n{combined}"
    );
    assert!(
        combined.contains("tuck_binding_preflight_failed"),
        "missing named prefix:\n{combined}"
    );
    assert!(
        combined.contains("route_tier_strict_required"),
        "missing named reason:\n{combined}"
    );
    assert!(!state_dir.exists(), "up failure must not create state dir");
    assert!(
        !combined.contains("stack up"),
        "up failure must not start stack:\n{combined}"
    );
    assert_eq!(
        flow.contract_calls() - contract_before,
        0,
        "up local failure must not call FlowModus contract"
    );
    assert_eq!(
        upstream.hit_count() - hits_before,
        0,
        "up local failure must not hit upstream"
    );
    assert_no_secret(&combined, "up-red");
    println!("R4A_UP_RED exit={code:?} state_exists=false contract_delta=0 upstream_delta=0");
}
