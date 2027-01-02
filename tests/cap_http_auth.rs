//! SD-09 / ADR-0059 real-process CAP HTTP bind & auth matrix.
//! Every test launches the actual `anaphase` binary and talks local HTTP.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Client;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(name: &str) -> PathBuf {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("anaphase-sd09-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn client() -> Client {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

fn write_config(dir: &Path, port: u16, extra: &str) -> PathBuf {
    let events = dir.join("events");
    std::fs::create_dir_all(&events).unwrap();
    let bind_path = dir.join("bind-state.json");
    let cfg = format!(
        "[anaphase]\ncap_http_enabled = true\ncap_http_port = {port}\nreasoning_route_binding = \"direct\"\nsession_events_path = \"{}\"\nbind_state_path = \"{}\"\n{extra}\n",
        events.display(),
        bind_path.display(),
    );
    let path = dir.join("config.toml");
    std::fs::write(&path, cfg).unwrap();
    path
}

fn write_identity(path: &Path, device_id: &str, secret: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let body = json!({"device_id": device_id, "secret": secret, "bound_at": 1_700_000_000u64});
    std::fs::write(path, serde_json::to_string_pretty(&body).unwrap()).unwrap();
}

fn read_logs(dir: &Path) -> String {
    let out = std::fs::read_to_string(dir.join("stdout.log")).unwrap_or_default();
    let err = std::fs::read_to_string(dir.join("stderr.log")).unwrap_or_default();
    format!("{out}\n{err}")
}

struct Running {
    dir: PathBuf,
    child: tokio::process::Child,
    port: u16,
}

impl Running {
    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn logs(&self) -> String {
        read_logs(&self.dir)
    }

    async fn stop(mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

fn spawn_cmd(
    dir: &Path,
    port: u16,
    cfg_path: &Path,
    envs: &[(&str, &str)],
) -> tokio::process::Child {
    let out = std::fs::File::create(dir.join("stdout.log")).unwrap();
    let err = std::fs::File::create(dir.join("stderr.log")).unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_anaphase"));
    cmd.arg("--config")
        .arg(cfg_path)
        .env_remove("ANAPHASE_RUNTIME")
        .env_remove("ANAPHASE_CONFIG")
        .env_remove("ANAPHASE_SECURITY_GATE_TOKEN")
        .env_remove("ANAPHASE_SECURITY_GATE_URL")
        .env_remove("ANAPHASE_TENTACLE_CALLER_KEY")
        .env_remove("ANAPHASE_TENTACLE_CALLER_KEY_FILE")
        .env_remove(anaphase::http_auth::ENV_CAP_HTTP_BIND)
        .env_remove(anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let _ = port;
    cmd.spawn().expect("spawn anaphase")
}

async fn wait_health(running: &mut Running, c: &Client) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = running.child.try_wait().unwrap() {
            panic!("anaphase exited before ready: {status}\n{}", running.logs());
        }
        if let Ok(resp) = c.get(format!("{}/v1/health", running.base())).send().await {
            if resp.status().as_u16() == 200 {
                return resp.json::<Value>().await.unwrap_or(Value::Null);
            }
        }
        if Instant::now() >= deadline {
            let _ = running.child.kill().await;
            let _ = running.child.wait().await;
            panic!("anaphase not ready in 20s\n{}", running.logs());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn start(
    dir: PathBuf,
    port: u16,
    cfg_path: &Path,
    envs: &[(&str, &str)],
) -> (Running, Value, Client) {
    let child = spawn_cmd(&dir, port, cfg_path, envs);
    let mut running = Running { dir, child, port };
    let c = client();
    let health = wait_health(&mut running, &c).await;
    (running, health, c)
}

/// Wait for the REAL server start log without issuing `/v1/health` (so a Tuck
/// stub receives no readiness probe traffic).
async fn start_by_log(
    dir: PathBuf,
    port: u16,
    cfg_path: &Path,
    envs: &[(&str, &str)],
) -> (Running, Client) {
    let child = spawn_cmd(&dir, port, cfg_path, envs);
    let mut running = Running { dir, child, port };
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = running.child.try_wait().unwrap() {
            panic!("anaphase exited before ready: {status}\n{}", running.logs());
        }
        if running
            .logs()
            .contains(&format!("CAP HTTP server started: http://127.0.0.1:{port}"))
        {
            let c = client();
            return (running, c);
        }
        if Instant::now() >= deadline {
            let _ = running.child.kill().await;
            let _ = running.child.wait().await;
            panic!("anaphase start log not observed in 20s\n{}", running.logs());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn req(
    c: &Client,
    method: reqwest::Method,
    base: &str,
    path: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (u16, String) {
    let mut b = c.request(method, format!("{base}{path}"));
    if let Some(token) = bearer {
        b = b.header(reqwest::header::AUTHORIZATION, token);
    }
    if let Some(value) = body {
        b = b.json(&value);
    }
    let resp = b
        .send()
        .await
        .unwrap_or_else(|e| panic!("request {path} failed: {e}"));
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    (status, text)
}

async fn get(c: &Client, base: &str, path: &str, bearer: Option<&str>) -> (u16, String) {
    req(c, reqwest::Method::GET, base, path, bearer, None).await
}

async fn post(
    c: &Client,
    base: &str,
    path: &str,
    bearer: Option<&str>,
    body: Value,
) -> (u16, String) {
    req(c, reqwest::Method::POST, base, path, bearer, Some(body)).await
}

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

fn port_open(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &format!("127.0.0.1:{port}").parse().unwrap(),
        Duration::from_millis(200),
    )
    .is_ok()
}

#[test]
fn resolution_matrix_defaults_and_fail_closed_combinations() {
    use anaphase::http_auth::{
        resolve_up_with_overrides, resolve_with_overrides, CapHttpAuthMode,
        ERR_ALLOW_UNAUTH_INVALID, ERR_BIND_INVALID, ERR_NON_LOOPBACK_UNAUTH,
        ERR_UP_LOCAL_DEV_NON_LOOPBACK,
    };
    let mut cfg = anaphase::config::AnaphaseConfig::default();
    cfg.cap_http_port = 50061;

    let r = resolve_with_overrides(&cfg, None, None).unwrap();
    assert_eq!(r.bind.to_string(), "127.0.0.1:50061");
    assert!(r.loopback);
    assert_eq!(r.mode, CapHttpAuthMode::BearerWhenBound);
    assert!(r.warning().is_none());

    let r = resolve_with_overrides(&cfg, Some("0.0.0.0"), Some("false")).unwrap();
    assert_eq!(r.bind.to_string(), "0.0.0.0:50061");
    assert!(!r.loopback);
    assert_eq!(r.mode, CapHttpAuthMode::BearerWhenBound);

    let r = resolve_with_overrides(&cfg, Some("::1"), Some("1")).unwrap();
    assert_eq!(r.bind.to_string(), "[::1]:50061");
    assert!(r.loopback);
    assert_eq!(r.mode, CapHttpAuthMode::UnauthenticatedLocalDev);
    assert!(r.warning().unwrap().contains("WARN"));
    assert!(r.warning().unwrap().contains("[::1]:50061"));

    let mut opt_cfg = cfg.clone();
    opt_cfg.cap_http_bind = Some("127.0.0.1".into());
    opt_cfg.cap_http_allow_unauthenticated = true;
    let r = resolve_with_overrides(&opt_cfg, None, None).unwrap();
    assert_eq!(r.mode, CapHttpAuthMode::UnauthenticatedLocalDev);
    // env overrides config in both directions
    let r = resolve_with_overrides(&opt_cfg, None, Some("0")).unwrap();
    assert_eq!(r.mode, CapHttpAuthMode::BearerWhenBound);

    for (bind, flag, needle) in [
        ("0.0.0.0", Some("1"), ERR_NON_LOOPBACK_UNAUTH),
        ("::", Some("true"), ERR_NON_LOOPBACK_UNAUTH),
        ("192.168.1.5", Some("true"), ERR_NON_LOOPBACK_UNAUTH),
        ("localhost", None, ERR_BIND_INVALID),
        ("", None, ERR_BIND_INVALID),
        ("127.0.0.1", Some("yes"), ERR_ALLOW_UNAUTH_INVALID),
        ("127.0.0.1", Some(""), ERR_ALLOW_UNAUTH_INVALID),
    ] {
        let err = resolve_with_overrides(&cfg, Some(bind), flag).unwrap_err();
        assert!(
            err.contains(needle),
            "bind={bind:?} flag={flag:?} err={err}"
        );
    }

    let r = resolve_up_with_overrides(&cfg, None, None).unwrap();
    assert_eq!(r.bind.to_string(), "127.0.0.1:50061");
    assert_eq!(r.mode, CapHttpAuthMode::UnauthenticatedLocalDev);
    let err = resolve_up_with_overrides(&cfg, Some("0.0.0.0"), None).unwrap_err();
    assert!(err.contains(ERR_UP_LOCAL_DEV_NON_LOOPBACK), "{err}");
}

#[tokio::test]
async fn default_is_loopback_and_unbound_protected_routes_401_without_secrets() {
    let dir = temp_dir("default");
    let port = free_port();
    let cfg = write_config(&dir, port, "");
    let (running, health, c) = start(dir, port, &cfg, &[]).await;
    let logs = running.logs();
    assert!(
        logs.contains(&format!("CAP HTTP server started: http://127.0.0.1:{port}")),
        "{logs}"
    );
    assert!(
        !logs.contains(&format!("http://0.0.0.0:{port}")),
        "default must not bind 0.0.0.0:\n{logs}"
    );

    assert_eq!(
        health["cap_http_access"]["bind"],
        format!("127.0.0.1:{port}")
    );
    assert_eq!(health["cap_http_access"]["loopback"], true);
    assert_eq!(health["cap_http_access"]["mode"], "bearer_when_bound");
    assert_eq!(health["cap_http_access"]["bound"], false);
    assert!(health["cap_http_access"]["warning"].is_null());
    assert_eq!(health["governance"]["state"], "ungoverned");

    let (st, body) = get(&c, &running.base(), "/v1/bind/status", None).await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(json_of(&body)["bound"], false);

    for path in [
        "/v1/runtime/info",
        "/v1/agent/snapshot",
        "/v1/agent/events",
        "/v1/sessions",
        "/v1/lodestone",
        "/v1/periods/vacancies",
        "/v1/model-preference?conversation_id=x",
    ] {
        let (st, body) = get(&c, &running.base(), path, None).await;
        assert_eq!(st, 401, "GET {path} must be 401 while unbound: {body}");
        let v = json_of(&body);
        assert_eq!(v["bound"], false, "GET {path}: {body}");
        assert!(
            !body.contains("apv_"),
            "401 body must not leak handles: {body}"
        );
    }
    for (path, body) in [
        ("/v1/chat", json!({"message": "hi"})),
        ("/v1/approvals/resume", json!({"request_id": "req_x"})),
        (
            "/v1/sessions/rename",
            json!({"session_id": "x", "name": "y"}),
        ),
    ] {
        let (st, text) = post(&c, &running.base(), path, None, body).await;
        assert_eq!(st, 401, "POST {path} must be 401 while unbound: {text}");
        assert_eq!(json_of(&text)["bound"], false);
    }
    running.stop().await;
}

#[tokio::test]
async fn explicit_non_loopback_unbound_is_401_and_bind_endpoints_refuse_remote_window() {
    let dir = temp_dir("wildcard");
    let port = free_port();
    let cfg = write_config(&dir, port, "cap_http_bind = \"0.0.0.0\"\n");
    let (running, health, c) = start(dir, port, &cfg, &[]).await;
    let logs = running.logs();
    assert!(
        logs.contains(&format!("CAP HTTP server started: http://0.0.0.0:{port}")),
        "{logs}"
    );
    assert_eq!(health["cap_http_access"]["bind"], format!("0.0.0.0:{port}"));
    assert_eq!(health["cap_http_access"]["loopback"], false);
    assert_eq!(health["cap_http_access"]["mode"], "bearer_when_bound");

    let (st, body) = get(&c, &running.base(), "/v1/runtime/info", None).await;
    assert_eq!(st, 401, "{body}");
    assert_eq!(json_of(&body)["bound"], false);
    let (st, body) = post(
        &c,
        &running.base(),
        "/v1/chat",
        None,
        json!({"message": "hi"}),
    )
    .await;
    assert_eq!(st, 401, "{body}");

    for (method, path, payload) in [
        (reqwest::Method::GET, "/v1/bind/status", None),
        (reqwest::Method::POST, "/v1/bind/start", Some(json!({}))),
        (
            reqwest::Method::POST,
            "/v1/bind/confirm",
            Some(json!({"pairing_code": "000000"})),
        ),
    ] {
        let (st, body) = req(&c, method, &running.base(), path, None, payload).await;
        assert_eq!(st, 403, "{path}: {body}");
        assert_eq!(json_of(&body)["error"], "bind_requires_loopback");
        assert_eq!(json_of(&body)["bound"], false);
    }
    running.stop().await;
}

#[tokio::test]
async fn missing_and_corrupt_bind_files_are_unbound_401_never_open() {
    // Missing file is covered by spawn in default test too; assert explicitly here.
    for (name, corrupt) in [("missing", false), ("corrupt", true)] {
        let dir = temp_dir(name);
        let port = free_port();
        let cfg = write_config(&dir, port, "");
        if corrupt {
            std::fs::write(dir.join("bind-state.json"), "{not-valid-json").unwrap();
        }
        let (running, health, c) = start(dir, port, &cfg, &[]).await;
        let logs = running.logs();
        if corrupt {
            assert!(
                logs.contains("bind_state_invalid"),
                "corrupt bind file must be named in logs:\n{logs}"
            );
        }
        assert_eq!(health["cap_http_access"]["bound"], false);
        let (st, body) = get(&c, &running.base(), "/v1/runtime/info", None).await;
        assert_eq!(st, 401, "{name}: {body}");
        let (st, body) = get(&c, &running.base(), "/v1/bind/status", None).await;
        assert_eq!(st, 200, "{name}: {body}");
        assert_eq!(json_of(&body)["bound"], false);
        let (st, _) = post(
            &c,
            &running.base(),
            "/v1/chat",
            None,
            json!({"message": "hi"}),
        )
        .await;
        assert_eq!(st, 401, "{name} must stay fail-closed");
        running.stop().await;
    }
}

#[tokio::test]
async fn bound_state_requires_valid_bearer_and_rebind_requires_current_auth() {
    let dir = temp_dir("bound");
    let port = free_port();
    let cfg = write_config(&dir, port, "");
    let id = "anaphase#sd09-bound-device";
    let secret = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    write_identity(&dir.join("bind-state.json"), id, secret);
    let (running, health, c) = start(dir, port, &cfg, &[]).await;
    let base = running.base();
    assert_eq!(health["cap_http_access"]["bound"], true);
    assert_eq!(health["cap_http_access"]["mode"], "bearer_when_bound");
    assert!(running.logs().contains(id));

    let (st, body) = get(&c, &base, "/v1/runtime/info", None).await;
    assert_eq!(st, 401, "{body}");
    assert_eq!(json_of(&body)["bound"], true);
    let (st, body) = get(&c, &base, "/v1/runtime/info", Some("Bearer v1.bad.token")).await;
    assert_eq!(st, 401, "{body}");
    assert!(!body.contains(secret), "401 body leaked secret");
    let (st, body) = get(&c, &base, "/v1/health", None).await;
    assert_eq!(st, 200, "health stays open: {body}");

    let token = anaphase::bind::sign_bearer(id, secret);
    let (st, body) = get(&c, &base, "/v1/runtime/info", Some(&token)).await;
    assert_eq!(st, 200, "valid bearer: {body}");
    let (st, body) = get(&c, &base, "/v1/runtime/info", Some(&token)).await;
    assert_eq!(st, 401, "replayed bearer must be rejected: {body}");
    assert!(
        body.contains("replayed nonce") || body.contains("nonce"),
        "{body}"
    );

    // Rebind endpoints require the current valid bearer once bound.
    for path in ["/v1/bind/status"] {
        let (st, body) = get(&c, &base, path, None).await;
        assert_eq!(st, 401, "{path}: {body}");
    }
    let (st, body) = post(&c, &base, "/v1/bind/start", None, json!({})).await;
    assert_eq!(st, 401, "unauthenticated rebind start must be 401: {body}");
    let (st, body) = post(
        &c,
        &base,
        "/v1/bind/confirm",
        None,
        json!({"pairing_code": "123456"}),
    )
    .await;
    assert_eq!(
        st, 401,
        "unauthenticated rebind confirm must be 401: {body}"
    );

    let auth = anaphase::bind::sign_bearer(id, secret);
    let (st, body) = post(&c, &base, "/v1/bind/start", Some(&auth), json!({})).await;
    assert_eq!(st, 200, "authenticated rebind start: {body}");
    let start = json_of(&body);
    let code = start["pairing_code"]
        .as_str()
        .expect("pairing code")
        .to_string();
    assert_eq!(start["replacing"], id);

    let auth = anaphase::bind::sign_bearer(id, secret);
    let (st, body) = post(
        &c,
        &base,
        "/v1/bind/confirm",
        Some(&auth),
        json!({"pairing_code": "000000"}),
    )
    .await;
    assert_eq!(st, 400, "wrong code must be 400: {body}");
    let auth = anaphase::bind::sign_bearer(id, secret);
    let (st, body) = post(
        &c,
        &base,
        "/v1/bind/confirm",
        Some(&auth),
        json!({"pairing_code": code}),
    )
    .await;
    assert_eq!(st, 200, "authenticated rebind confirm: {body}");
    let confirmed = json_of(&body);
    assert_eq!(confirmed["bound"], true);
    let new_id = confirmed["device_id"].as_str().unwrap().to_string();
    let new_secret = confirmed["client_secret"].as_str().unwrap().to_string();
    assert_ne!(new_id, id);
    assert_ne!(new_secret, secret);

    let (st, _) = get(
        &c,
        &base,
        "/v1/runtime/info",
        Some(&anaphase::bind::sign_bearer(id, secret)),
    )
    .await;
    assert_eq!(st, 401, "old credential must stop working after rebind");
    let (st, body) = get(
        &c,
        &base,
        "/v1/runtime/info",
        Some(&anaphase::bind::sign_bearer(&new_id, &new_secret)),
    )
    .await;
    assert_eq!(st, 200, "new credential works: {body}");
    let (st, health) = get(&c, &base, "/v1/health", None).await;
    assert_eq!(st, 200);
    assert_eq!(json_of(&health)["cap_http_access"]["bound"], true);
    running.stop().await;
}

#[tokio::test]
async fn explicit_local_dev_opt_out_loopback_logs_warn_health_status_and_stays_ungoverned() {
    for (name, via_env, bound) in [
        ("config", false, false),
        ("env", true, false),
        ("bound-config", false, true),
    ] {
        let dir = temp_dir(&format!("localdev-{name}"));
        let port = free_port();
        let extra = if via_env {
            ""
        } else {
            "cap_http_allow_unauthenticated = true\n"
        };
        let cfg = write_config(&dir, port, extra);
        if bound {
            let id = "anaphase#localdev-bound";
            let secret = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
            write_identity(&dir.join("bind-state.json"), id, secret);
        }
        let envs: &[(&str, &str)] = if via_env {
            &[(anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED, "1")]
        } else {
            &[]
        };
        let (running, health, c) = start(dir, port, &cfg, envs).await;
        let logs = running.logs();
        assert!(logs.contains("WARN"), "{name}: missing WARN:\n{logs}");
        assert!(
            logs.contains("未鉴权"),
            "{name}: WARN must say unauthenticated:\n{logs}"
        );
        assert!(
            logs.contains(&format!("127.0.0.1:{port}")),
            "{name}: WARN must include bind address:\n{logs}"
        );
        assert_eq!(
            health["cap_http_access"]["mode"], "unauthenticated_local_dev",
            "{name}: {health}"
        );
        assert_eq!(health["cap_http_access"]["loopback"], true);
        assert_eq!(health["cap_http_access"]["bound"], bound);
        assert!(health["cap_http_access"]["warning"]
            .as_str()
            .unwrap()
            .contains("WARN"));
        assert_eq!(
            health["governance"]["state"], "ungoverned",
            "{name}: local dev must not fake governance: {health}"
        );

        let (st, body) = get(&c, &running.base(), "/v1/runtime/info", None).await;
        assert_eq!(
            st, 200,
            "{name}: explicit opt-out must allow loopback without bearer: {body}"
        );
        let (st, body) = get(&c, &running.base(), "/v1/agent/snapshot", None).await;
        assert_eq!(st, 200, "{name}: {body}");
        if bound {
            // Even in local-dev opt-out mode, rebind endpoints still require current bearer once bound.
            let (st, body) = post(&c, &running.base(), "/v1/bind/start", None, json!({})).await;
            assert_eq!(
                st, 401,
                "{name}: bound rebind start must require bearer: {body}"
            );
        }
        running.stop().await;
    }
}

#[tokio::test]
async fn non_loopback_with_opt_out_and_invalid_env_fail_closed_before_listen() {
    let cases: [(&str, &str, &[(&str, &str)], &str); 3] = [
        (
            "wildcard-config",
            "cap_http_bind = \"0.0.0.0\"\ncap_http_allow_unauthenticated = true\n",
            &[],
            "cap_http_unauthenticated_non_loopback_refused",
        ),
        (
            "wildcard-env",
            "",
            &[
                (anaphase::http_auth::ENV_CAP_HTTP_BIND, "0.0.0.0"),
                (anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED, "1"),
            ],
            "cap_http_unauthenticated_non_loopback_refused",
        ),
        (
            "bad-bool-env",
            "",
            &[(
                anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED,
                "yes",
            )],
            "cap_http_allow_unauthenticated_invalid",
        ),
    ];
    for (name, extra, envs, needle) in cases {
        let dir = temp_dir(&format!("reject-{name}"));
        let port = free_port();
        let cfg = write_config(&dir, port, extra);
        let mut child = spawn_cmd(&dir, port, &cfg, envs);
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(st) = child.try_wait().unwrap() {
                break st;
            }
            if Instant::now() >= deadline {
                let _ = child.kill().await;
                let _ = child.wait().await;
                panic!(
                    "{name}: process should have failed closed; logs:\n{}",
                    read_logs(&dir)
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert!(!status.success(), "{name}: must exit nonzero: {status}");
        let logs = read_logs(&dir);
        assert!(logs.contains(needle), "{name}: missing {needle}:\n{logs}");
        assert!(
            !port_open(port),
            "{name}: rejected configuration must not listen"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

async fn start_tuck_stub() -> (u16, Arc<AtomicUsize>, tokio::sync::oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_loop = hits.clone();
    let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut rx => break,
                accepted = listener.accept() => {
                    let Ok((mut stream, _)) = accepted else { break };
                    hits_loop.fetch_add(1, Ordering::SeqCst);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf).await;
                        let body = "{\"allow\":true,\"ok\":true}";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                            body.len(), body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            }
        }
    });
    (port, hits, tx)
}

#[tokio::test]
async fn reachable_tuck_does_not_auto_trust_or_bind_unbound_requests() {
    let (tuck_port, hits, stop_tuck) = start_tuck_stub().await;
    let dir = temp_dir("tuck-reachable");
    let port = free_port();
    let extra = format!("tuck_endpoint = \"http://127.0.0.1:{tuck_port}\"\n");
    let cfg = write_config(&dir, port, &extra);
    let (running, c) = start_by_log(dir, port, &cfg, &[]).await;
    // Prove stub is reachable, then let any startup governance probe settle.
    assert!(std::net::TcpStream::connect(("127.0.0.1", tuck_port)).is_ok());
    let wait_hit = Instant::now() + Duration::from_secs(2);
    while hits.load(Ordering::SeqCst) == 0 && Instant::now() < wait_hit {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        hits.load(Ordering::SeqCst) >= 1,
        "Tuck stub must be reachable"
    );
    let mut last = hits.load(Ordering::SeqCst);
    let settle = Instant::now() + Duration::from_secs(2);
    loop {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let now = hits.load(Ordering::SeqCst);
        if now == last || Instant::now() >= settle {
            break;
        }
        last = now;
    }
    let before = hits.load(Ordering::SeqCst);
    let (st, body) = get(&c, &running.base(), "/v1/runtime/info", None).await;
    assert_eq!(
        st, 401,
        "reachable Tuck must not authenticate CAP HTTP: {body}"
    );
    let (st, body) = post(
        &c,
        &running.base(),
        "/v1/chat",
        None,
        json!({"message": "hi"}),
    )
    .await;
    assert_eq!(st, 401, "reachable Tuck must not open /v1/chat: {body}");
    tokio::time::sleep(Duration::from_millis(150)).await;
    let after = hits.load(Ordering::SeqCst);
    assert_eq!(
        before, after,
        "protected requests must be rejected before touching Tuck"
    );
    let (st, status) = get(&c, &running.base(), "/v1/bind/status", None).await;
    assert_eq!(st, 200);
    assert_eq!(
        json_of(&status)["bound"],
        false,
        "Tuck reachability must not auto-bind"
    );
    let _ = stop_tuck.send(());
    running.stop().await;
}

#[tokio::test]
async fn repeated_and_concurrent_bind_start_never_overwrites_active_pending() {
    let dir = temp_dir("bind-pending");
    let port = free_port();
    let cfg = write_config(&dir, port, "");
    let (running, _health, c) = start(dir, port, &cfg, &[]).await;
    let base = running.base();

    let (a, b) = tokio::join!(
        post(&c, &base, "/v1/bind/start", None, json!({})),
        post(&c, &base, "/v1/bind/start", None, json!({})),
    );
    let statuses = [a.0, b.0];
    assert_eq!(
        statuses.iter().filter(|&&s| s == 200).count(),
        1,
        "exactly one concurrent start wins: {a:?} {b:?}"
    );
    assert_eq!(
        statuses.iter().filter(|&&s| s == 409).count(),
        1,
        "the other must be 409 pairing_already_pending: {a:?} {b:?}"
    );
    let (winner_body, loser_body) = if a.0 == 200 { (a.1, b.1) } else { (b.1, a.1) };
    let code = json_of(&winner_body)["pairing_code"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(json_of(&loser_body)["error"], "pairing_already_pending");

    let (st, body) = post(&c, &base, "/v1/bind/start", None, json!({})).await;
    assert_eq!(
        st, 409,
        "repeated start while pending must not overwrite: {body}"
    );
    assert_eq!(json_of(&body)["error"], "pairing_already_pending");

    let (st, body) = post(
        &c,
        &base,
        "/v1/bind/confirm",
        None,
        json!({"pairing_code": code}),
    )
    .await;
    assert_eq!(st, 200, "original pending code must still confirm: {body}");
    assert_eq!(json_of(&body)["bound"], true);

    // Now bound: bind status/start require bearer, health reflects bound.
    let (st, _) = get(&c, &base, "/v1/bind/status", None).await;
    assert_eq!(st, 401);
    let (st, body) = get(&c, &base, "/v1/runtime/info", None).await;
    assert_eq!(st, 401);
    assert_eq!(json_of(&body)["bound"], true);
    let (st, body) = get(&c, &base, "/v1/health", None).await;
    assert_eq!(st, 200);
    assert_eq!(json_of(&body)["cap_http_access"]["bound"], true);
    running.stop().await;
}
