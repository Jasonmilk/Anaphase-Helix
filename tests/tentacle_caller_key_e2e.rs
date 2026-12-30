//! Real-network E2E for the SD-05 caller-key adapter (default-switch-1).
//!
//! Runs the real `tentacle` binary with `--caller-keys` and the real `tuck`
//! gateway with `gate_auth_keys`, then drives the production Anaphase adapter
//! and HTTP gate client over the loopback network. Synthetic credentials are
//! generated at runtime and kept only in temporary, hash-only config files.
//!
//! Run explicitly:
//!   cargo test --test tentacle_caller_key_e2e -- --ignored --nocapture

use anaphase::adapters::security_gate::{HttpSecurityGate, DEFAULT_GATE_TIMEOUT};
use anaphase::adapters::tentacle::{GrpcTentacleAdapter, TentacleCallerCredential};
use anaphase::pipeline::{resolve_binding, PipelineConfig};
use anaphase::security::{GateAuthFailureKind, GateCheck, GateVerdict, SecurityGate};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::net::TcpStream;

static SEQ: AtomicU64 = AtomicU64::new(0);

fn unique_secret(prefix: &str) -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}.e2e-{}-{n}-{seq}", std::process::id())
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn secret_part(cred: &str) -> &str {
    cred.split_once('.').expect("credential format").1
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("free port")
}

fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "anaphase-caller-key-e2e-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Daemon {
    child: Child,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
}

impl Daemon {
    fn spawn(bin: &str, args: &[String], dir: &Path, name: &str) -> Self {
        let stdout_path = dir.join(format!("{name}.stdout.log"));
        let stderr_path = dir.join(format!("{name}.stderr.log"));
        let out = File::create(&stdout_path).unwrap();
        let err = File::create(&stderr_path).unwrap();
        let child = Command::new(bin)
            .args(args)
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err))
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {bin}: {e}"));
        Self {
            child,
            stdout_path,
            stderr_path,
        }
    }

    fn stop(mut self) -> (String, String) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        (
            std::fs::read_to_string(&self.stdout_path).unwrap_or_default(),
            std::fs::read_to_string(&self.stderr_path).unwrap_or_default(),
        )
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn wait_tcp(port: u16, what: &str) {
    for _ in 0..100 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what} did not listen on 127.0.0.1:{port}");
}

fn tentacle_bin() -> String {
    std::env::var("TENTACLE_BIN").unwrap_or_else(|_| {
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../helix-tentacle/target/debug/tentacle"
        )
        .to_string()
    })
}

fn tuck_bin() -> String {
    std::env::var("TUCK_BIN").unwrap_or_else(|_| {
        concat!(env!("CARGO_MANIFEST_DIR"), "/../Tuck/target/debug/tuck").to_string()
    })
}

fn write_tentacle_keys(dir: &Path, keys: &[(&str, &str, &str, &str)]) -> PathBuf {
    // (key_id, secret, scopes_json, extra_json_fields)
    let mut entries = Vec::new();
    for (key_id, secret, scopes_json, extra_fields) in keys {
        entries.push(format!(
            r#"{{"key_id":"{key_id}","principal":"e2e-caller","key_sha256":"{}","allowed_scopes":{scopes_json}{extra_fields}}}"#,
            sha256_hex(secret.as_bytes())
        ));
    }
    let path = dir.join("tentacle-caller-keys.json");
    std::fs::write(
        &path,
        format!(r#"{{"service":"tentacle","keys":[{}]}}"#, entries.join(",")),
    )
    .unwrap();
    path
}

fn write_tuck_config(dir: &Path, port: u16, gate_key_id: &str, gate_secret: &str) -> PathBuf {
    let rules = dir.join("tuck-access-rules.json");
    std::fs::write(
        &rules,
        r#"[{"id":"allow-numbers-anaphase","scope":"anaphase","capability":"numbers","effect":"allow"}]"#,
    )
    .unwrap();
    let audit_path = dir.join("tuck-gateway-audit.chain");
    let core_audit = dir.join("tuck-core-audit.log");
    let config = format!(
        r#"[server]
host = "127.0.0.1"
port = {port}

[log]
level = "info"
format = "text"

[audit]
enabled = false
log_path = "{}"

[gateway]
enabled = true
upstream = "http://127.0.0.1:9/v1"
api_key = "{}"
audit_path = "{}"
access_rules_path = "{}"
access_observe_only = false

[[gateway.gate_auth_keys]]
key_id = "{gate_key_id}"
principal = "anaphase"
key_sha256 = "{}"
allowed_scopes = ["anaphase"]
not_after = "2035-01-01T00:00:00Z"
revoked = false
"#,
        core_audit.display(),
        unique_secret("e2e-tuck-api"),
        audit_path.display(),
        rules.display(),
        sha256_hex(gate_secret.as_bytes()),
    );
    let path = dir.join("tuck.toml");
    std::fs::write(&path, config).unwrap();
    path
}

fn gate_check(tool: &str, scope: &str) -> GateCheck {
    GateCheck {
        job_id: "e2e-caller-key-job".into(),
        index: 0,
        scope: scope.into(),
        tool: tool.into(),
        args_json: "{}".into(),
        identity_labels: BTreeMap::new(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires built helix-tentacle and Tuck binaries"]
async fn caller_key_auth_real_tentacle_and_real_tuck_gate() {
    let dir = temp_dir();
    let good = unique_secret("e2e-good");
    let manifest_only = unique_secret("e2e-manifest");
    let revoked = unique_secret("e2e-revoked");
    let expired = unique_secret("e2e-expired");
    let wrong = unique_secret("e2e-wrong");
    let gate_good = unique_secret("anaphase-e2e-gate");
    let gate_wrong = unique_secret("anaphase-e2e-gate-wrong");
    let all_secrets = [
        secret_part(&good),
        secret_part(&manifest_only),
        secret_part(&revoked),
        secret_part(&expired),
        secret_part(&wrong),
        secret_part(&gate_good),
        secret_part(&gate_wrong),
    ];

    let keys_path = write_tentacle_keys(
        &dir,
        &[
            (
                "e2e-good",
                secret_part(&good),
                r#"["manifest:read","execute"]"#,
                "",
            ),
            (
                "e2e-manifest",
                secret_part(&manifest_only),
                r#"["manifest:read"]"#,
                "",
            ),
            (
                "e2e-revoked",
                secret_part(&revoked),
                r#"["manifest:read","execute"]"#,
                r#","revoked":true"#,
            ),
            (
                "e2e-expired",
                secret_part(&expired),
                r#"["manifest:read","execute"]"#,
                r#","not_after":"2020-01-01T00:00:00Z""#,
            ),
        ],
    );

    let tentacle_port = free_port();
    let tensor_args = vec![
        "--transport".to_string(),
        "grpc".to_string(),
        "--plugins-dir".to_string(),
        concat!(env!("CARGO_MANIFEST_DIR"), "/../helix-tentacle/fixtures").to_string(),
        "--grpc-port".to_string(),
        tentacle_port.to_string(),
        "--caller-keys".to_string(),
        keys_path.display().to_string(),
    ];
    let tentacle = Daemon::spawn(&tentacle_bin(), &tensor_args, &dir, "tentacle");
    wait_tcp(tentacle_port, "tentacle").await;
    let tentacle_ep = format!("http://127.0.0.1:{tentacle_port}");

    let tuck_port = free_port();
    let tuck_config = write_tuck_config(&dir, tuck_port, "anaphase-e2e", secret_part(&gate_good));
    let tuck_args = vec!["-c".to_string(), tuck_config.display().to_string()];
    let tuck = Daemon::spawn(&tuck_bin(), &tuck_args, &dir, "tuck");
    wait_tcp(tuck_port, "tuck").await;
    let tuck_base = format!("http://127.0.0.1:{tuck_port}");
    let gate_url = format!("{tuck_base}/v1/security/gate");

    // (a) Missing / empty key: production assembly fails closed before any RPC.
    let saved_key = std::env::var("ANAPHASE_TENTACLE_CALLER_KEY").ok();
    let saved_file = std::env::var("ANAPHASE_TENTACLE_CALLER_KEY_FILE").ok();
    std::env::remove_var("ANAPHASE_TENTACLE_CALLER_KEY");
    std::env::remove_var("ANAPHASE_TENTACLE_CALLER_KEY_FILE");
    let config = PipelineConfig::from_codex("knowledge_base/fixture-codex.json").unwrap();
    let missing = resolve_binding(Some(tentacle_ep.clone()), config.clone()).await;
    assert_eq!(missing.state(), "unreachable");
    assert!(missing
        .refusal()
        .unwrap()
        .contains("tentacle_caller_key_missing"));
    std::env::set_var("ANAPHASE_TENTACLE_CALLER_KEY", "");
    let empty = resolve_binding(Some(tentacle_ep.clone()), config.clone()).await;
    assert_eq!(empty.state(), "unreachable");
    assert!(empty
        .refusal()
        .unwrap()
        .contains("tentacle_caller_key_missing"));
    std::env::remove_var("ANAPHASE_TENTACLE_CALLER_KEY");
    if let Some(v) = saved_key {
        std::env::set_var("ANAPHASE_TENTACLE_CALLER_KEY", v);
    }
    if let Some(v) = saved_file {
        std::env::set_var("ANAPHASE_TENTACLE_CALLER_KEY_FILE", v);
    }

    // (b/c/d) Real Tentacle caller-key enforcement through production adapter.
    let mut good_adapter = GrpcTentacleAdapter::new(
        &tentacle_ep,
        TentacleCallerCredential::from_value(&good).unwrap(),
    )
    .await
    .unwrap();
    let tools = good_adapter.list_tools().await.unwrap();
    assert!(
        tools.iter().any(|(name, _, _, _)| name == "numbers"),
        "missing numbers: {tools:?}"
    );
    let exec = good_adapter
        .execute_tool("numbers", "{}", "e2e-good-trace")
        .await
        .unwrap();
    assert!(exec.ok, "good key execute failed: {}", exec.error);
    assert!(
        exec.data.contains("series"),
        "unexpected numbers data: {}",
        exec.data
    );

    let mut manifest_adapter = GrpcTentacleAdapter::new(
        &tentacle_ep,
        TentacleCallerCredential::from_value(&manifest_only).unwrap(),
    )
    .await
    .unwrap();
    assert!(manifest_adapter
        .list_tools()
        .await
        .unwrap()
        .iter()
        .any(|(name, _, _, _)| name == "numbers"));
    let scope_err = manifest_adapter
        .execute_tool("numbers", "{}", "e2e-scope-trace")
        .await
        .unwrap_err();
    assert!(scope_err.contains("PermissionDenied"), "{scope_err}");
    assert!(scope_err.contains("INSUFFICIENT_SCOPE"), "{scope_err}");

    for (label, cred) in [
        ("wrong", &wrong),
        ("revoked", &revoked),
        ("expired", &expired),
    ] {
        let mut adapter = GrpcTentacleAdapter::new(
            &tentacle_ep,
            TentacleCallerCredential::from_value(cred).unwrap(),
        )
        .await
        .unwrap();
        let list_err = adapter.list_tools().await.unwrap_err();
        assert!(
            list_err.contains("Unauthenticated"),
            "{label} list: {list_err}"
        );
        assert!(
            list_err.contains("INVALID_TOKEN"),
            "{label} list: {list_err}"
        );
        assert!(
            !list_err.contains(secret_part(cred)),
            "{label} leaked secret in error"
        );
        let exec_err = adapter
            .execute_tool("numbers", "{}", &format!("e2e-{label}-trace"))
            .await
            .unwrap_err();
        assert!(
            exec_err.contains("Unauthenticated"),
            "{label} exec: {exec_err}"
        );
        assert!(
            exec_err.contains("INVALID_TOKEN"),
            "{label} exec: {exec_err}"
        );
        assert!(
            !exec_err.contains(secret_part(cred)),
            "{label} leaked secret in error"
        );
    }

    // Real Tuck gate retains SD-01 caller-key authentication and scope binding.
    let good_gate = HttpSecurityGate::with_token(
        &gate_url,
        DEFAULT_GATE_TIMEOUT,
        Some(format!("anaphase-e2e.{}", secret_part(&gate_good))),
    );
    assert_eq!(
        good_gate.check(&gate_check("numbers", "anaphase")).await,
        GateVerdict::Pass
    );
    let wrong_scope = good_gate.check(&gate_check("numbers", "other-scope")).await;
    assert!(
        matches!(
            wrong_scope,
            GateVerdict::AuthFailure {
                kind: GateAuthFailureKind::InsufficientScope,
                ..
            }
        ),
        "wrong scope must be insufficient_scope, got {wrong_scope:?}"
    );
    let wrong_gate = HttpSecurityGate::with_token(
        &gate_url,
        DEFAULT_GATE_TIMEOUT,
        Some(format!("anaphase-e2e.{}", secret_part(&gate_wrong))),
    );
    assert!(matches!(
        wrong_gate.check(&gate_check("numbers", "anaphase")).await,
        GateVerdict::AuthFailure {
            kind: GateAuthFailureKind::Unauthenticated,
            ..
        }
    ));
    let no_gate = HttpSecurityGate::new(&gate_url, DEFAULT_GATE_TIMEOUT);
    assert!(matches!(
        no_gate.check(&gate_check("numbers", "anaphase")).await,
        GateVerdict::AuthFailure {
            kind: GateAuthFailureKind::Unauthenticated,
            ..
        }
    ));

    let (tentacle_out, tentacle_err) = tentacle.stop();
    let (tuck_out, tuck_err) = tuck.stop();
    let key_file_text = std::fs::read_to_string(&keys_path).unwrap_or_default();
    let audit_text =
        std::fs::read_to_string(dir.join("tuck-gateway-audit.chain")).unwrap_or_default();
    let logs = format!(
        "{tentacle_out}\n{tentacle_err}\n{tuck_out}\n{tuck_err}\n{key_file_text}\n{audit_text}"
    );
    for secret in all_secrets {
        assert!(
            !logs.contains(secret),
            "secret leaked into logs/config output"
        );
    }
    assert!(
        !logs.contains("Bearer "),
        "Authorization header leaked into logs"
    );
    assert!(
        tentacle_err.contains("numbers")
            || tentacle_out.contains("numbers")
            || logs.contains("numbers"),
        "expected real Tentacle startup/tool visibility in logs; got:\n{logs}"
    );
    println!("--- REAL E2E LOGS (secret-scan clean) ---");
    println!("{logs}");
    let _ = std::fs::remove_dir_all(&dir);
}
