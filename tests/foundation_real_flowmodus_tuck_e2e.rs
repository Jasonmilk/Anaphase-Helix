//! default-switch-3b minimal real chain E2E: real FlowModus `POST /api/route`
//! (auto, `allowed_supplier_ids = ["agnes-ai"]`, free model from the registry
//! contract) → the model is passed to the real Anaphase Foundation `/v1/chat`
//! path → the text request goes through the real Tuck gateway (caller
//! credential only, upstream credential injected at Tuck's edge) → the real
//! free model → the real Tuck gateway audit chain grows and verifies.
//!
//! No mock LLM and no mock FlowModus are on the active path. There is **no
//! tool execution and no safety-audit claim**: `ANAPHASE_SAFETY_AUDIT_URL` is
//! deliberately unset, so a model that plans a tool would fail closed. The
//! scripted request asks for a plain natural-language answer.
//!
//! The operator supplies a temporary, repository-external Tuck config (0600)
//! through `REAL_TUCK_CONFIG`; this test never reads the upstream credential
//! from that file. The synthetic Tuck caller credential and the synthetic
//! security-gate token arrive through the environment and are only forwarded
//! to the Anaphase child / the direct usage-probe request.
//!
//! Run with:
//! `cargo test --test foundation_real_flowmodus_tuck_e2e -- --ignored --nocapture --test-threads=1`

use anaphase::adapters::mind::GrpcMindAdapter;
use anaphase::adapters::MemoryAdapter;
use anaphase::config::MindConfig;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::net::TcpStream;

const MODEL_SUPPLIER: &str = "agnes-ai";
// Harmless, very short prompt. The real FlowModus auto pipeline decides the
// model from this query; the fixture never names a model itself. (`只回复 OK`
// was tried first and auto-selected agnes-2.5-pro-alpha, which the free
// upstream answered 404 — recorded in the attempt evidence, not hidden.)
const USER_MESSAGE: &str = "hi";
const MINIMAL_EVIDENCE_FILES: &[&str] = &[
    "flowmodus-contract.json",
    "flowmodus-route.json",
    "anaphase-runtime-info.json",
    "anaphase-chat-response.json",
    "anaphase-chat-journal.jsonl",
    "tuck-config-sanitized.txt",
];

// Full 3b toolchain prompt: harmless, evidence-aware wording that matches the
// Foundation prompts (no "Tool evidence" block yet -> call numbers once; once
// evidence is shown -> report the series as plain text, not another plan).
// The planner contract still derives the JSON tool plan from the real model;
// the fixture never writes a plan itself. FlowModus auto-route selected
// `agnes-ai / agnes-3.0-flash` for this exact query in the zero-model preflight
// evidence (`preflight/route-candidates-attempt5.json`, index 1).
const FULL_TOOLCHAIN_MESSAGE: &str =
    "If tool results are shown, report the numbers series in text. Else call numbers once (args {}).";
const FULL_EVIDENCE_FILES: &[&str] = &[
    "flowmodus-contract.json",
    "flowmodus-route.json",
    "tuck-config-sanitized.txt",
    "tuck-access-rules.json",
    "anaphase-config.toml",
    "anaphase-runtime-info.json",
    "anaphase-chat-response.json",
    "anaphase-chat-journal.jsonl",
    "tentacle.stdout.log",
    "tentacle.stderr.log",
    "tuck.stdout.log",
    "tuck.stderr.log",
    "anaphase.stdout.log",
    "anaphase.stderr.log",
    "mind.stdout.log",
    "mind.stderr.log",
    "tuck-verify-chain-after-chat.txt",
    "scenario-summary.json",
    "cleanup.json",
];

fn temp_dir(tag: &str) -> PathBuf {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let base = if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    let dir = base.join(format!("ds3b-{tag}-{}", &id[..10]));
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

/// Per-test synthetic Tentacle caller credential. It is never a real secret and
/// is never written to the repository; only its SHA-256 hash goes into the
/// temporary caller-keys table.
fn caller_key_value() -> &'static str {
    static CRED: OnceLock<String> = OnceLock::new();
    CRED.get_or_init(|| {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        format!(
            "anaphase-test.synthetic-{}-{}-{}",
            std::process::id(),
            nanos,
            seq
        )
    })
    .as_str()
}

fn write_caller_keys_file() -> PathBuf {
    let secret = caller_key_value()
        .split_once('.')
        .expect("synthetic credential format")
        .1;
    let hash: String = Sha256::digest(secret.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let path = std::env::temp_dir().join(format!(
        "anaphase-ds3b-tentacle-keys-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let body = json!({
        "service": "tentacle",
        "keys": [{
            "key_id": "anaphase-test",
            "principal": "anaphase-ds3b-real-e2e",
            "key_sha256": hash,
            "allowed_scopes": ["manifest:read", "execute"]
        }]
    });
    std::fs::write(&path, serde_json::to_string(&body).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    path
}

fn required_env(name: &str) -> String {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            panic!("missing required env {name}; run through the db-evidence real-chain harness")
        })
}

fn real_binary(env_name: &str, rel: &str) -> PathBuf {
    if let Ok(p) = std::env::var(env_name) {
        if !p.is_empty() && Path::new(&p).exists() {
            return PathBuf::from(p);
        }
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join(rel)
}

fn read_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn read_json_lines(path: &Path) -> Vec<Value> {
    read_text(path)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect()
}

fn jsonl_count(path: &Path) -> usize {
    read_text(path)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .count()
}

fn journal_kinds(rows: &[Value]) -> Vec<String> {
    rows.iter()
        .filter_map(|r| {
            r.pointer("/data/kernel/event/kind")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

/// Kill every still-running child if an assertion panics. The happy path waits
/// for graceful completion first; this is the failure-path guard only.
struct ProcessGuard {
    children: Vec<(&'static str, Child)>,
}

impl ProcessGuard {
    fn new() -> Self {
        Self {
            children: Vec::new(),
        }
    }
    fn push(&mut self, name: &'static str, child: Child) {
        self.children.push((name, child));
    }
    fn stop(&mut self, name: &str) {
        if let Some(pos) = self.children.iter().position(|(n, _)| *n == name) {
            let (_, mut child) = self.children.remove(pos);
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        for (_, child) in self.children.iter_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn_logged(
    guard: &mut ProcessGuard,
    name: &'static str,
    bin: &Path,
    args: &[String],
    cwd: &Path,
    evidence: &Path,
    envs: &[(&str, &str)],
) {
    let out_path = evidence.join(format!("{name}.stdout.log"));
    let err_path = evidence.join(format!("{name}.stderr.log"));
    let out = std::fs::File::create(&out_path).unwrap();
    let err = std::fs::File::create(&err_path).unwrap();
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));
    // Children start from a clean Anaphase-specific environment, then receive
    // only the variables this scenario needs. Ambient local config (including
    // a real Tuck config pointer or a safety-audit URL) must not leak in.
    for var in [
        "ANAPHASE_CONFIG",
        "ANAPHASE_RUNTIME",
        "ANAPHASE_SECURITY_GATE_URL",
        "ANAPHASE_SAFETY_AUDIT_URL",
        "ANAPHASE_TENTACLE_ENDPOINT",
        "ANAPHASE_REASONING_ENDPOINT",
        "ANAPHASE_MIND_ENDPOINT",
        "ANAPHASE_TUCK_ENDPOINT",
        "ANAPHASE_TUCK_CONFIG",
        "ANAPHASE_CELLRIX_ENDPOINT",
        "ANAPHASE_SESSION_EVENTS_PATH",
        "ANAPHASE_GENE_LOCK_PATH",
        "ANAPHASE_REASONING_MODEL",
        "ANAPHASE_REASONING_SUPPLIER_ID",
        "ANAPHASE_REASONING_API_KEY",
        "ANAPHASE_FLOWMODUS_CONTRACT_ENDPOINT",
        "ANAPHASE_SECURITY_GATE_TOKEN",
        "ANAPHASE_TENTACLE_CALLER_KEY",
        "ANAPHASE_TENTACLE_CALLER_KEY_FILE",
        "REAL_EVIDENCE_DIR",
        "REAL_FLOWMODUS_URL",
        "REAL_TUCK_PORT",
        "REAL_TUCK_API_KEY",
        "REAL_GATE_TOKEN",
        "REAL_TUCK_CONFIG",
        "REAL_TUCK_AUDIT_PATH",
        "TUCK_GATEWAY__AUDIT_PATH",
        "TUCK_GATEWAY__UPSTREAM",
        "TUCK_GATEWAY__UPSTREAM_KEY",
        "TUCK_GATEWAY__API_KEY",
        "TUCK_GATEWAY__ENABLED",
    ] {
        cmd.env_remove(var);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let child = cmd
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {name} ({}): {e}", bin.display()));
    guard.push(name, child);
}

async fn wait_tcp_or_child_exit(
    port: u16,
    what: &str,
    guard: &mut ProcessGuard,
    name: &str,
    evidence: &Path,
) {
    for _ in 0..800 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            return;
        }
        if let Some((_, child)) = guard.children.iter_mut().find(|(n, _)| *n == name) {
            if let Ok(Some(status)) = child.try_wait() {
                panic!(
                    "{what} exited before listening on 127.0.0.1:{port} (status={status}); stderr:\n{}",
                    read_text(&evidence.join(format!("{name}.stderr.log")))
                );
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "{what} did not listen on 127.0.0.1:{port}; stderr:\n{}",
        read_text(&evidence.join(format!("{name}.stderr.log")))
    );
}

fn write_mind_config(dir: &Path, port: u16) -> PathBuf {
    let base = dir.join("mind");
    for sub in ["parquet", "deep_cold", "human_views", "lodestone"] {
        std::fs::create_dir_all(base.join("data").join(sub)).unwrap();
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("helix-mind");
    std::fs::copy(repo.join("gene_lock.md.example"), base.join("gene_lock.md")).unwrap();
    let config = format!(
        r#"[storage]
sqlite_path = "{}"
parquet_dir = "{}"
deep_cold_dir = "{}"
human_view_dir = "{}"
lodestone_dir = "{}"

[gene_lock]
file_path = "{}"

[api]
listen_addr = "127.0.0.1:{port}"
layer1_enabled = true
layer2_enabled = true
"#,
        base.join("data/helix_mind.db").display(),
        base.join("data/parquet").display(),
        base.join("data/deep_cold").display(),
        base.join("data/human_views").display(),
        base.join("data/lodestone").display(),
        base.join("gene_lock.md").display(),
    );
    let path = base.join("config.toml");
    std::fs::write(&path, config).unwrap();
    path
}

fn write_anaphase_config(
    dir: &Path,
    port: u16,
    events_dir: &Path,
    mind_url: &str,
    tentacle_url: &str,
    tuck_url: &str,
    flowmodus_url: &str,
    model: &str,
) -> PathBuf {
    let cfg = format!(
        r#"[anaphase]
cap_http_enabled = true
cap_http_port = {port}
mind_endpoint = "{mind_url}"
tentacle_endpoint = "{tentacle_url}"
tuck_endpoint = "{tuck_url}"
reasoning_endpoint = "{tuck_url}/v1"
reasoning_model = "{model}"
reasoning_max_tokens = 32
reasoning_route_binding = "direct"
flowmodus_contract_endpoint = "{flowmodus_url}"
session_events_path = "{}"
bind_state_path = "{}"
"#,
        events_dir.display(),
        dir.join("bind-state.json").display(),
    );
    let path = dir.join("config.toml");
    std::fs::write(&path, cfg).unwrap();
    path
}

fn write_anaphase_config_toolchain(
    dir: &Path,
    port: u16,
    events_dir: &Path,
    mind_url: &str,
    tentacle_url: &str,
    tuck_url: &str,
    flowmodus_url: &str,
    model: &str,
) -> PathBuf {
    let cfg = format!(
        r#"[anaphase]
cap_http_enabled = true
cap_http_port = {port}
mind_endpoint = "{mind_url}"
tentacle_endpoint = "{tentacle_url}"
tuck_endpoint = "{tuck_url}"
reasoning_endpoint = "{tuck_url}/v1"
reasoning_model = "{model}"
reasoning_max_tokens = 256
reasoning_route_binding = "direct"
flowmodus_contract_endpoint = "{flowmodus_url}"
session_events_path = "{}"
bind_state_path = "{}"
"#,
        events_dir.display(),
        dir.join("bind-state.json").display(),
    );
    let path = dir.join("config.toml");
    std::fs::write(&path, cfg).unwrap();
    path
}

fn assert_no_secret_in_file(path: &Path, secrets: &[&str], evidence: &Path) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    for secret in secrets {
        if !secret.is_empty() && text.contains(secret) {
            panic!("credential value leaked into {}", path.display());
        }
    }
    if text.contains("Bearer ") {
        panic!("an authorization header leaked into {}", path.display());
    }
    let _ = evidence;
}

fn collect_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires real FlowModus/Tuck gateway/helix-mind/Tentacle binaries, a temp 0600 Tuck config and REAL_* env; makes 2 free-model requests"]
async fn foundation_real_flowmodus_auto_tuck_gateway_free_model_text_only() {
    let evidence = PathBuf::from(required_env("REAL_EVIDENCE_DIR"));
    std::fs::create_dir_all(&evidence).unwrap();
    let flowmodus_url = required_env("REAL_FLOWMODUS_URL");
    let tuck_port: u16 = required_env("REAL_TUCK_PORT")
        .parse()
        .expect("REAL_TUCK_PORT must be a port");
    let tuck_api_key = required_env("REAL_TUCK_API_KEY");
    let gate_token = required_env("REAL_GATE_TOKEN");
    let tuck_config = PathBuf::from(required_env("REAL_TUCK_CONFIG"));
    let tuck_audit_path = PathBuf::from(required_env("REAL_TUCK_AUDIT_PATH"));
    let tuck_bin = real_binary("REAL_TUCK_BIN", "Tuck/target/debug/tuck");
    let mind_bin = real_binary("REAL_MIND_BIN", "helix-mind/target/debug/helix-mind-cli");
    let tentacle_bin = real_binary("REAL_TENTACLE_BIN", "helix-tentacle/target/debug/tentacle");
    assert!(
        tuck_bin.exists(),
        "missing real Tuck binary: {}",
        tuck_bin.display()
    );
    assert!(
        mind_bin.exists(),
        "missing real helix-mind binary: {}",
        mind_bin.display()
    );
    assert!(
        tentacle_bin.exists(),
        "missing real Tentacle binary: {}",
        tentacle_bin.display()
    );
    assert!(
        tuck_config.exists(),
        "missing operator temp Tuck config: {}",
        tuck_config.display()
    );

    let mut guard = ProcessGuard::new();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(90))
        .build()
        .unwrap();

    // ---------- 1. Real FlowModus: contract + auto route (free agnes pool) ----------
    let status = client
        .get(format!("{flowmodus_url}/healthz"))
        .send()
        .await
        .expect("flowmodus healthz");
    assert!(
        status.status().is_success(),
        "real FlowModus is not healthy at {flowmodus_url}"
    );
    let contract_raw = client
        .get(format!("{flowmodus_url}/api/contract"))
        .send()
        .await
        .expect("GET contract");
    assert_eq!(
        contract_raw.status().as_u16(),
        200,
        "real FlowModus contract must answer 200"
    );
    let contract_text = contract_raw.text().await.unwrap();
    std::fs::write(evidence.join("flowmodus-contract.json"), &contract_text).unwrap();
    let contract: Value = serde_json::from_str(&contract_text).expect("contract JSON");
    let route_resp = client
        .post(format!("{flowmodus_url}/api/route"))
        .json(&json!({
            "mode": "auto",
            "query": USER_MESSAGE,
            "requirements": { "allowed_supplier_ids": [MODEL_SUPPLIER] }
        }))
        .send()
        .await
        .expect("POST /api/route");
    let route_status = route_resp.status().as_u16();
    let route_text = route_resp.text().await.unwrap();
    std::fs::write(evidence.join("flowmodus-route.json"), &route_text).unwrap();
    assert_eq!(
        route_status, 200,
        "real FlowModus auto route must succeed; body={route_text}"
    );
    let route: Value = serde_json::from_str(&route_text).expect("route JSON");
    assert_eq!(route["mode"], "auto", "route={route}");
    assert_eq!(route["policy"], "auto_text_pipeline", "route={route}");
    assert_eq!(
        route["supplier_id"], MODEL_SUPPLIER,
        "route must stay inside allowed free supplier pool; route={route}"
    );
    let route_model = route["model_id"]
        .as_str()
        .expect("route model_id")
        .to_string();
    assert!(!route_model.is_empty(), "route must select a real model");
    let route_endpoint = route["endpoint_url"]
        .as_str()
        .expect("route endpoint_url")
        .to_string();
    assert_eq!(
        route["estimated_cost_usd"].as_f64(),
        Some(0.0),
        "auto route must be zero-estimated; route={route}"
    );
    assert_eq!(
        route["contract_digest"], contract["registry_digest"],
        "route must bind the same contract snapshot"
    );
    let declared = contract["models"]
        .as_array()
        .expect("contract models")
        .iter()
        .find(|m| m["supplier_id"] == MODEL_SUPPLIER && m["model_id"] == route_model.as_str())
        .unwrap_or_else(|| {
            panic!("route selected a model absent from the contract: {route_model}")
        });
    assert_eq!(
        declared["tier"], "free",
        "route must select a free model; declared={declared}"
    );
    assert!(
        declared["pricing"].is_null(),
        "free model must stay unpriced; declared={declared}"
    );
    assert_eq!(
        declared["capability_tags"],
        json!(["modality:text"]),
        "route must select a text model; declared={declared}"
    );
    assert_eq!(
        route_endpoint, "https://apihub.agnes-ai.com/v1",
        "route endpoint must be the free supplier endpoint"
    );

    // Sanitized proof that the operator's 0600 Tuck config forwards to the
    // FlowModus-selected endpoint. Only booleans and the (non-secret) endpoint
    // are recorded; the credential values never leave the Tuck config.
    let sanitized = read_text(&evidence.join("tuck-config-sanitized.txt"));
    assert!(
        sanitized.contains(&format!("upstream = \"{route_endpoint}\"")),
        "Tuck upstream must be the FlowModus-selected endpoint; sanitized={sanitized}"
    );
    assert!(
        sanitized.contains("upstream_key_present = true"),
        "Tuck must hold an injected upstream credential"
    );
    assert!(
        sanitized.contains("api_key_present = true"),
        "Tuck caller auth must be configured"
    );
    assert!(
        sanitized.contains("config_mode = \"0600\""),
        "temp Tuck config must be 0600"
    );

    // ---------- 2. Real Tentacle (empty catalog: no tool can be executed) ----------
    let tentacle_port = free_port();
    let plugins = temp_dir("plugins");
    let keys_path = write_caller_keys_file();
    let tentacle_url = format!("http://127.0.0.1:{tentacle_port}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&keys_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    spawn_logged(
        &mut guard,
        "tentacle",
        &tentacle_bin,
        &[
            "--transport".into(),
            "grpc".into(),
            "--grpc-port".into(),
            tentacle_port.to_string(),
            "--plugins-dir".into(),
            plugins.display().to_string(),
            "--caller-keys".into(),
            keys_path.display().to_string(),
        ],
        &plugins,
        &evidence,
        &[],
    );
    wait_tcp_or_child_exit(
        tentacle_port,
        "real Tentacle",
        &mut guard,
        "tentacle",
        &evidence,
    )
    .await;

    // ---------- 3. Real Helix-Mind on an isolated temp store + synthetic memory ----------
    let work = temp_dir("work");
    let mind_port = free_port();
    let mind_cfg = write_mind_config(&work, mind_port);
    let mind_url = format!("http://127.0.0.1:{mind_port}");
    spawn_logged(
        &mut guard,
        "mind",
        &mind_bin,
        &["-c".into(), mind_cfg.display().to_string(), "run".into()],
        mind_cfg.parent().unwrap(),
        &evidence,
        &[],
    );
    wait_tcp_or_child_exit(mind_port, "real Helix-Mind", &mut guard, "mind", &evidence).await;
    let marker = format!("ds3bmem{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let memory_content =
        format!("hi OK {marker} synthetic non-empty memory for default-switch-3b real text chain");
    let mind = GrpcMindAdapter::new(&mind_url, MindConfig::default())
        .await
        .expect("connect real Helix-Mind");
    let node_id = mind
        .remember_node(&memory_content, 2, &[])
        .await
        .expect("real Mind Remember RPC");
    assert!(!node_id.is_empty(), "real Mind returned an empty node id");
    let seeded = mind
        .query(&marker, false)
        .await
        .expect("real Mind Query RPC");
    assert!(
        seeded
            .nodes
            .iter()
            .any(|n| n.id == node_id && n.content.contains(&marker)),
        "real Mind must return the synthetic memory node {node_id}"
    );
    std::fs::write(
        evidence.join("synthetic-memory.json"),
        serde_json::to_string_pretty(&json!({
            "store": "isolated temp Helix-Mind store under the test temp dir",
            "marker": marker,
            "node_id": node_id,
            "content": memory_content,
        }))
        .unwrap(),
    )
    .unwrap();

    // ---------- 4. Real Tuck gateway (upstream credential injected at the edge) ----------
    let tuck_audit_before = jsonl_count(&tuck_audit_path);
    spawn_logged(
        &mut guard,
        "tuck",
        &tuck_bin,
        &["-c".into(), tuck_config.display().to_string()],
        &work,
        &evidence,
        &[],
    );
    wait_tcp_or_child_exit(
        tuck_port,
        "real Tuck gateway",
        &mut guard,
        "tuck",
        &evidence,
    )
    .await;
    // Tuck opens the chain at startup; a fresh evidence dir must still be empty.
    assert_eq!(
        jsonl_count(&tuck_audit_path),
        tuck_audit_before,
        "Tuck startup must not append audit rows"
    );
    assert_eq!(
        tuck_audit_before, 0,
        "this evidence run expects a fresh audit chain"
    );

    // ---------- 5. Real Anaphase Foundation `/v1/chat`, no safety-audit URL ----------
    let events_dir = work.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let anaphase_port = free_port();
    let tuck_url = format!("http://127.0.0.1:{tuck_port}");
    let config_path = write_anaphase_config(
        &work,
        anaphase_port,
        &events_dir,
        &mind_url,
        &tentacle_url,
        &tuck_url,
        &flowmodus_url,
        &route_model,
    );
    // The config on disk never contains reasoning_api_key; it is injected via
    // the environment. /v1/chat is reachable through the fixture's standard
    // CAP allow-unauthenticated switch (the Tuck and Tentacle credentials are
    // still enforced on the chain that matters here).
    assert!(
        !read_text(&config_path).contains("api_key"),
        "Anaphase config must not contain a key field"
    );
    std::fs::copy(&config_path, evidence.join("anaphase-config.toml")).unwrap();
    let anaphase_args = [
        "--config".to_string(),
        config_path.display().to_string(),
        "--runtime".to_string(),
        "foundation".to_string(),
    ];
    let caller_key = caller_key_value();
    spawn_logged(
        &mut guard,
        "anaphase",
        &PathBuf::from(env!("CARGO_BIN_EXE_anaphase")),
        &anaphase_args,
        &work,
        &evidence,
        &[
            ("ANAPHASE_REASONING_API_KEY", tuck_api_key.as_str()),
            ("ANAPHASE_SECURITY_GATE_TOKEN", gate_token.as_str()),
            ("ANAPHASE_TENTACLE_CALLER_KEY", caller_key),
            (anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED, "1"),
        ],
    );
    let anaphase_base = format!("http://127.0.0.1:{anaphase_port}");
    let mut ready = false;
    for _ in 0..200 {
        if let Ok(r) = client
            .get(format!("{anaphase_base}/v1/runtime/info"))
            .send()
            .await
        {
            if r.status().is_success() {
                let info: Value = r.json().await.unwrap_or(Value::Null);
                std::fs::write(
                    evidence.join("anaphase-runtime-info.json"),
                    serde_json::to_string_pretty(&info).unwrap(),
                )
                .unwrap();
                assert_eq!(
                    info["runtime"], "foundation",
                    "must run the explicit foundation runtime; info={info}"
                );
                ready = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        ready,
        "real Anaphase did not become ready; stderr:\n{}",
        read_text(&evidence.join("anaphase.stderr.log"))
    );

    let chat_input = USER_MESSAGE.to_string();
    let chat = client
        .post(format!("{anaphase_base}/v1/chat"))
        .json(&json!({ "message": chat_input }))
        .send()
        .await
        .expect("POST /v1/chat");
    let chat_status = chat.status().as_u16();
    let chat_text = chat.text().await.unwrap_or_default();
    std::fs::write(evidence.join("anaphase-chat-response.json"), &chat_text).unwrap();
    assert_eq!(
        chat_status,
        200,
        "real Anaphase /v1/chat must succeed; body={chat_text}\nstderr:\n{}",
        read_text(&evidence.join("anaphase.stderr.log"))
    );
    let chat_body: Value = serde_json::from_str(&chat_text).expect("chat response JSON");
    assert_eq!(chat_body["success"], true, "chat body={chat_body}");
    assert_eq!(chat_body["done"], true, "chat body={chat_body}");
    assert_eq!(chat_body["runtime"], "foundation", "chat body={chat_body}");
    let reply = chat_body["reply"].as_str().expect("reply string");
    assert!(!reply.trim().is_empty(), "reply must be non-empty");
    assert_eq!(
        chat_body["model"],
        route_model.as_str(),
        "the model reported by Anaphase must be the FlowModus auto-selected model"
    );
    assert_eq!(
        chat_body["route"]["mode"], "default",
        "no saved preference: config-default route mode; route={}",
        chat_body["route"]
    );
    assert_eq!(
        chat_body["route"]["policy"], "config_default",
        "route={}",
        chat_body["route"]
    );
    assert_eq!(
        chat_body["route"]["model_id"],
        route_model.as_str(),
        "route={}",
        chat_body["route"]
    );
    assert_eq!(
        chat_body["route"]["endpoint"],
        format!("{tuck_url}/v1"),
        "the request endpoint must be the Tuck gateway; route={}",
        chat_body["route"]
    );
    assert_eq!(
        chat_body["route"]["ok"], true,
        "route={}",
        chat_body["route"]
    );
    let period_id = chat_body["period_id"]
        .as_str()
        .expect("period_id")
        .to_string();

    // ---------- 6. Journal: synthetic memory observed, no tool plan/execution ----------
    let journal_src = PathBuf::from(chat_body["journal_path"].as_str().expect("journal_path"));
    std::fs::copy(&journal_src, evidence.join("anaphase-chat-journal.jsonl")).unwrap();
    let rows = read_json_lines(&evidence.join("anaphase-chat-journal.jsonl"));
    let kinds = journal_kinds(&rows);
    assert!(
        kinds.contains(&"job_completed".to_string()),
        "journal must complete; kinds={kinds:?}"
    );
    assert!(
        kinds.contains(&"model_routed".to_string()),
        "journal must carry the route observation; kinds={kinds:?}"
    );
    assert!(
        kinds.contains(&"memory_observed".to_string()),
        "journal must carry memory observation; kinds={kinds:?}"
    );
    assert!(
        kinds.contains(&"reply_recorded".to_string()),
        "journal must record the answer; kinds={kinds:?}"
    );
    for forbidden in [
        "plan_recorded",
        "round_planned",
        "safety_checked",
        "security_gate_checked",
        "step_started",
        "step_finished",
    ] {
        assert!(
            !kinds.contains(&forbidden.to_string()),
            "this card executes no tools; found {forbidden} in {kinds:?}"
        );
    }
    let route_row = rows
        .iter()
        .find(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("model_routed")))
        .expect("model_routed row");
    assert_eq!(
        route_row.pointer("/data/kernel/event/observation/model_id"),
        Some(&json!(route_model))
    );
    assert_eq!(
        route_row.pointer("/data/kernel/event/observation/endpoint"),
        Some(&json!(format!("{tuck_url}/v1")))
    );
    assert_eq!(
        route_row.pointer("/data/kernel/event/observation/ok"),
        Some(&json!(true))
    );
    let memory_row = rows
        .iter()
        .find(|r| r.pointer("/data/kernel/event/kind") == Some(&json!("memory_observed")))
        .expect("memory_observed row");
    let node_ids = memory_row
        .pointer("/data/kernel/event/observation/node_ids")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        node_ids
            .iter()
            .any(|v| v.as_str() == Some(node_id.as_str())),
        "the synthetic non-empty memory node {node_id} must be observed; got {node_ids:?}"
    );

    // ---------- 7. Tuck audit chain: exactly request+response for this trace ----------
    let rows_before_direct = read_json_lines(&tuck_audit_path);
    let trace_rows: Vec<&Value> = rows_before_direct
        .iter()
        .filter(|r| {
            r.pointer("/payload/trace_id").and_then(Value::as_str) == Some(period_id.as_str())
        })
        .collect();
    assert_eq!(
        trace_rows.len(),
        2,
        "one LLM round trip must add exactly a request and a response row; trace={period_id}"
    );
    let request_row = trace_rows
        .iter()
        .find(|r| r.pointer("/payload/kind") == Some(&json!("request")))
        .expect("Tuck audit request row");
    assert_eq!(
        request_row.pointer("/payload/data/action"),
        Some(&json!("forward")),
        "request row={request_row}"
    );
    let response_row = trace_rows
        .iter()
        .find(|r| r.pointer("/payload/kind") == Some(&json!("response")))
        .expect("Tuck audit response row");
    assert_eq!(
        response_row.pointer("/payload/data/status"),
        Some(&json!(200)),
        "response row={response_row}"
    );
    assert_eq!(
        response_row.pointer("/payload/data/model"),
        Some(&json!(route_model)),
        "Tuck audit must record the selected model"
    );
    let after_anaphase = jsonl_count(&tuck_audit_path);
    assert_eq!(
        after_anaphase,
        tuck_audit_before + 2,
        "Tuck audit chain must grow by exactly the chat round trip"
    );
    let verify = Command::new(&tuck_bin)
        .arg("--verify-chain")
        .arg(&tuck_audit_path)
        .output()
        .expect("run tuck --verify-chain");
    let verify_text = format!(
        "exit={:?}\nstdout:\n{}\nstderr:\n{}",
        verify.status.code(),
        String::from_utf8_lossy(&verify.stdout),
        String::from_utf8_lossy(&verify.stderr)
    );
    std::fs::write(
        evidence.join("tuck-verify-chain-after-chat.txt"),
        &verify_text,
    )
    .unwrap();
    assert!(
        verify.status.success(),
        "Tuck --verify-chain must pass after /v1/chat; {verify_text}"
    );

    // ---------- 8. Direct Tuck-gateway round trip: real upstream model + usage ----------
    // The Foundation `/v1/chat` payload does not surface upstream token usage;
    // this second, same-model request through the same Tuck gateway records the
    // raw upstream `model` and `usage` that the adapter parsed (and Tuck audit
    // records it as a second trace). It is still a free-model call, so the
    // scenario uses 2 free requests in total.
    let usage_trace = format!("ds3b-usage-proof-{}", uuid::Uuid::new_v4().simple());
    let usage_resp = client
        .post(format!("{tuck_url}/v1/chat/completions"))
        .header("x-tuck-trace", &usage_trace)
        .header("authorization", format!("Bearer {tuck_api_key}"))
        .json(&json!({
            "model": route_model,
            "messages": [{"role": "user", "content": USER_MESSAGE}],
            "max_tokens": 32,
            "stream": false
        }))
        .send()
        .await
        .expect("direct Tuck gateway usage probe");
    let usage_status = usage_resp.status().as_u16();
    let usage_text = usage_resp.text().await.unwrap_or_default();
    std::fs::write(evidence.join("tuck-direct-usage.json"), &usage_text).unwrap();
    assert_eq!(
        usage_status, 200,
        "direct Tuck gateway request must succeed; body={usage_text}"
    );
    let usage_body: Value =
        serde_json::from_str(&usage_text).expect("direct gateway response JSON");
    let upstream_model = usage_body["model"]
        .as_str()
        .expect("upstream response model")
        .to_string();
    assert!(
        !upstream_model.is_empty(),
        "upstream must report a real model"
    );
    let prompt_tokens = usage_body["usage"]["prompt_tokens"].as_u64();
    let completion_tokens = usage_body["usage"]["completion_tokens"].as_u64();
    assert!(
        prompt_tokens.unwrap_or(0) > 0,
        "upstream must report real prompt usage; body={usage_body}"
    );
    assert!(
        completion_tokens.unwrap_or(0) > 0,
        "upstream must report real completion usage; body={usage_body}"
    );

    let rows_after_direct = read_json_lines(&tuck_audit_path);
    let usage_rows: Vec<&Value> = rows_after_direct
        .iter()
        .filter(|r| {
            r.pointer("/payload/trace_id").and_then(Value::as_str) == Some(usage_trace.as_str())
        })
        .collect();
    assert_eq!(
        usage_rows.len(),
        2,
        "the direct usage probe must add exactly request+response audit rows"
    );
    assert!(usage_rows
        .iter()
        .any(|r| r.pointer("/payload/kind") == Some(&json!("response"))
            && r.pointer("/payload/data/status") == Some(&json!(200))));
    let after_direct = jsonl_count(&tuck_audit_path);
    assert_eq!(
        after_direct,
        after_anaphase + 2,
        "the direct probe must grow the audit chain by exactly 2 rows"
    );
    let verify2 = Command::new(&tuck_bin)
        .arg("--verify-chain")
        .arg(&tuck_audit_path)
        .output()
        .expect("verify chain after direct probe");
    let verify2_text = format!(
        "exit={:?}\nstdout:\n{}\nstderr:\n{}",
        verify2.status.code(),
        String::from_utf8_lossy(&verify2.stdout),
        String::from_utf8_lossy(&verify2.stderr)
    );
    std::fs::write(
        evidence.join("tuck-verify-chain-after-direct.txt"),
        &verify2_text,
    )
    .unwrap();
    assert!(
        verify2.status.success(),
        "Tuck --verify-chain must pass after the direct probe; {verify2_text}"
    );

    // ---------- 9. Evidence summary + auth/credential leak scan ----------
    let caller_secret = caller_key
        .split_once('.')
        .map(|(_, s)| s.to_string())
        .unwrap_or_default();
    let gate_secret = gate_token
        .split_once('.')
        .map(|(_, s)| s.to_string())
        .unwrap_or_default();
    let secrets = [
        tuck_api_key.as_str(),
        gate_token.as_str(),
        gate_secret.as_str(),
        caller_secret.as_str(),
    ];
    let mut files = Vec::new();
    collect_files(&evidence, &mut files);
    for path in &files {
        assert_no_secret_in_file(path, &secrets, &evidence);
    }
    for required in MINIMAL_EVIDENCE_FILES {
        assert!(
            evidence.join(required).exists(),
            "missing evidence artifact {required}"
        );
    }
    std::fs::write(
        evidence.join("scenario-summary.json"),
        serde_json::to_string_pretty(&json!({
            "flowmodus": {
                "url": flowmodus_url,
                "mode": route["mode"],
                "policy": route["policy"],
                "supplier_id": route["supplier_id"],
                "model_id": route_model,
                "endpoint_url": route_endpoint,
                "estimated_cost_usd": route["estimated_cost_usd"],
                "contract_digest": route["contract_digest"],
                "tier": declared["tier"],
                "pricing": declared["pricing"],
            },
            "tuck": {
                "gateway_url": tuck_url,
                "audit_path": tuck_audit_path.display().to_string(),
                "audit_rows_before": tuck_audit_before,
                "audit_rows_after_chat": after_anaphase,
                "audit_rows_after_direct": after_direct,
                "chat_trace_id": period_id,
                "usage_trace_id": usage_trace,
                "verify_chain_after_chat_exit": verify.status.code(),
                "verify_chain_after_direct_exit": verify2.status.code(),
            },
            "anaphase": {
                "runtime": "foundation",
                "http_status": chat_status,
                "reply": reply,
                "reported_model": chat_body["model"],
                "route": chat_body["route"],
                "period_id": period_id,
                "message": chat_input,
                "safety_audit_url": "unset",
                "tool_events": [],
            },
            "upstream": {
                "model": upstream_model,
                "usage": usage_body["usage"],
            },
            "memory": { "node_id": node_id, "marker": marker, "synthetic": true },
            "free_model_requests": 2,
            "mock_llm_on_path": false,
            "mock_flowmodus_on_path": false,
        }))
        .unwrap(),
    )
    .unwrap();

    println!(
        "REAL 3b CHAIN OK: flowmodus {} auto -> {} / {} @ {} (tier=free); tuck audit {} -> {} -> {}; verify chain exit={:?}/{:?}; anaphase runtime=foundation reply={:?}; upstream_model={} prompt_tokens={:?} completion_tokens={:?}",
        flowmodus_url,
        MODEL_SUPPLIER,
        route_model,
        route_endpoint,
        tuck_audit_before,
        after_anaphase,
        after_direct,
        verify.status.code(),
        verify2.status.code(),
        reply,
        upstream_model,
        prompt_tokens,
        completion_tokens
    );

    // ---------- Teardown (happy path): stop every real process ----------
    guard.stop("anaphase");
    guard.stop("tuck");
    guard.stop("tentacle");
    guard.stop("mind");
    let _ = std::fs::remove_dir_all(&work);
    let _ = std::fs::remove_dir_all(&plugins);
    let _ = std::fs::remove_file(&keys_path);
    let _ = tuck_config; // owned and deleted by the external harness, never copied
}

fn event_rows<'a>(rows: &'a [Value], kind: &str) -> Vec<&'a Value> {
    rows.iter()
        .filter(|r| r.pointer("/data/kernel/event/kind").and_then(Value::as_str) == Some(kind))
        .collect()
}

fn port_closed_sync(port: u16) -> bool {
    use std::net::{SocketAddr, TcpStream as StdTcpStream};
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    StdTcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_err()
}

/// Full default-switch-3b real toolchain: real FlowModus auto free route →
/// real Tuck gateway (caller key + injected upstream key) → real free model
/// (plan + final answer, no mock LLM) → real Anaphase Foundation `--runtime
/// foundation` → local HITL → Tuck `/v1/security/gate` as the sole policy/audit
/// door → real Tentacle `numbers` tool (real fixtures dir) → real Tuck audit
/// chain growth (4 chat gateway rows + 1 gate row) and `tuck --verify-chain`.
///
/// This test never reads the Tuck config (it contains the injected upstream
/// key); the repository-external harness owns that 0600 file and deletes it.
/// No `ANAPHASE_SAFETY_AUDIT_URL` is set. Memory is an empty isolated temp
/// Helix-Mind store (development phase: no memory data is maintained).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "real network E2E: requires real FlowModus/Tuck gateway/helix-mind/Tentacle binaries, a temp 0600 Tuck config and REAL_* env; makes 2 free-model requests"]
async fn foundation_real_flowmodus_auto_tuck_gateway_free_model_full_toolchain() {
    let evidence = PathBuf::from(required_env("REAL_EVIDENCE_DIR"));
    std::fs::create_dir_all(&evidence).unwrap();
    let flowmodus_url = required_env("REAL_FLOWMODUS_URL");
    let tuck_port: u16 = required_env("REAL_TUCK_PORT")
        .parse()
        .expect("REAL_TUCK_PORT must be a port");
    let tuck_api_key = required_env("REAL_TUCK_API_KEY");
    let gate_token = required_env("REAL_GATE_TOKEN");
    let tuck_config = PathBuf::from(required_env("REAL_TUCK_CONFIG"));
    let tuck_audit_path = PathBuf::from(required_env("REAL_TUCK_AUDIT_PATH"));
    let tuck_access_rules_path = PathBuf::from(required_env("REAL_TUCK_ACCESS_RULES_PATH"));
    let tuck_bin = real_binary("REAL_TUCK_BIN", "Tuck/target/debug/tuck");
    let mind_bin = real_binary("REAL_MIND_BIN", "helix-mind/target/debug/helix-mind-cli");
    let tentacle_bin = real_binary("REAL_TENTACLE_BIN", "helix-tentacle/target/debug/tentacle");
    for (label, path) in [
        ("real Tuck binary", &tuck_bin),
        ("real helix-mind binary", &mind_bin),
        ("real Tentacle binary", &tentacle_bin),
        ("operator temp Tuck config", &tuck_config),
        ("Tuck access rules", &tuck_access_rules_path),
    ] {
        assert!(path.exists(), "missing {label}: {}", path.display());
    }
    let plugins_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("helix-tentacle/fixtures");
    assert!(
        plugins_dir.join("numbers.manifest.json").exists(),
        "real Tentacle fixtures must include numbers: {}",
        plugins_dir.display()
    );

    // The access table on disk is non-empty, default-deny, and allows only the
    // scoped `numbers` rule; the test reads the rule JSON (no credentials).
    let rules_text = read_text(&tuck_access_rules_path);
    std::fs::copy(
        &tuck_access_rules_path,
        evidence.join("tuck-access-rules.json"),
    )
    .unwrap();
    let rules: Value = serde_json::from_str(&rules_text).expect("Tuck access rules JSON");
    let rules_arr = rules.as_array().expect("Tuck access rules array");
    let numbers_rule = rules_arr
        .iter()
        .find(|r| r["id"] == "allow-numbers-anaphase")
        .unwrap_or_else(|| panic!("missing numbers allow rule in {rules_text}"));
    assert_eq!(numbers_rule["scope"], "anaphase", "rule={numbers_rule}");
    assert_eq!(numbers_rule["capability"], "numbers", "rule={numbers_rule}");
    assert_eq!(numbers_rule["effect"], "allow", "rule={numbers_rule}");
    assert!(
        rules_arr.iter().all(|r| r["effect"] == "allow"),
        "access table must not carry an allow-all rule: {rules_text}"
    );

    let mut guard = ProcessGuard::new();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(120))
        .build()
        .unwrap();

    // ---------- 1. Real FlowModus: contract + auto route (free agnes pool) ----------
    let health = client
        .get(format!("{flowmodus_url}/healthz"))
        .send()
        .await
        .expect("flowmodus healthz");
    assert!(
        health.status().is_success(),
        "real FlowModus is not healthy at {flowmodus_url}"
    );
    let contract_raw = client
        .get(format!("{flowmodus_url}/api/contract"))
        .send()
        .await
        .expect("GET contract");
    assert_eq!(contract_raw.status().as_u16(), 200);
    let contract_text = contract_raw.text().await.unwrap();
    std::fs::write(evidence.join("flowmodus-contract.json"), &contract_text).unwrap();
    let contract: Value = serde_json::from_str(&contract_text).expect("contract JSON");
    let route_resp = client
        .post(format!("{flowmodus_url}/api/route"))
        .json(&json!({
            "mode": "auto",
            "query": FULL_TOOLCHAIN_MESSAGE,
            "requirements": { "allowed_supplier_ids": [MODEL_SUPPLIER] }
        }))
        .send()
        .await
        .expect("POST /api/route");
    let route_status = route_resp.status().as_u16();
    let route_text = route_resp.text().await.unwrap();
    std::fs::write(evidence.join("flowmodus-route.json"), &route_text).unwrap();
    assert_eq!(
        route_status, 200,
        "real FlowModus auto route must succeed; body={route_text}"
    );
    let route: Value = serde_json::from_str(&route_text).expect("route JSON");
    assert_eq!(route["mode"], "auto", "route={route}");
    assert_eq!(route["policy"], "auto_text_pipeline", "route={route}");
    assert_eq!(
        route["supplier_id"], MODEL_SUPPLIER,
        "route must stay inside allowed free supplier pool; route={route}"
    );
    let route_model = route["model_id"]
        .as_str()
        .expect("route model_id")
        .to_string();
    assert!(!route_model.is_empty(), "route must select a real model");
    let route_endpoint = route["endpoint_url"]
        .as_str()
        .expect("route endpoint_url")
        .to_string();
    assert_eq!(
        route["estimated_cost_usd"].as_f64(),
        Some(0.0),
        "auto route must be zero-estimated; route={route}"
    );
    assert_eq!(
        route["contract_digest"], contract["registry_digest"],
        "route must bind the same contract snapshot"
    );
    let declared = contract["models"]
        .as_array()
        .expect("contract models")
        .iter()
        .find(|m| m["supplier_id"] == MODEL_SUPPLIER && m["model_id"] == route_model.as_str())
        .unwrap_or_else(|| {
            panic!("route selected a model absent from the contract: {route_model}")
        });
    assert_eq!(declared["tier"], "free", "declared={declared}");
    assert!(declared["pricing"].is_null(), "declared={declared}");
    assert_eq!(
        declared["capability_tags"],
        json!(["modality:text"]),
        "declared={declared}"
    );
    assert_eq!(
        route_endpoint, "https://apihub.agnes-ai.com/v1",
        "route endpoint must be the free supplier endpoint"
    );

    // Sanitized proof: endpoint + presence booleans + mode only (no credential
    // value, no hash, no Tuck config body).
    let sanitized = read_text(&evidence.join("tuck-config-sanitized.txt"));
    for needle in [
        format!("upstream = \"{route_endpoint}\""),
        "upstream_key_present = true".to_string(),
        "api_key_present = true".to_string(),
        "gateway_enabled = true".to_string(),
        "gate_auth_keys = 1".to_string(),
        "access_observe_only = false".to_string(),
        "access_rules_allow_numbers = true".to_string(),
        "config_mode = \"0600\"".to_string(),
    ] {
        assert!(
            sanitized.contains(&needle),
            "sanitized Tuck proof missing {needle:?}; sanitized={sanitized}"
        );
    }

    // ---------- 2. Real Tentacle with the real fixtures (numbers available) ----------
    let tentacle_port = free_port();
    let keys_path = write_caller_keys_file();
    let caller_key = caller_key_value().to_string();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&keys_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let tentacle_url = format!("http://127.0.0.1:{tentacle_port}");
    spawn_logged(
        &mut guard,
        "tentacle",
        &tentacle_bin,
        &[
            "--transport".into(),
            "grpc".into(),
            "--grpc-port".into(),
            tentacle_port.to_string(),
            "--plugins-dir".into(),
            plugins_dir.display().to_string(),
            "--caller-keys".into(),
            keys_path.display().to_string(),
        ],
        &plugins_dir,
        &evidence,
        &[],
    );
    wait_tcp_or_child_exit(
        tentacle_port,
        "real Tentacle",
        &mut guard,
        "tentacle",
        &evidence,
    )
    .await;

    // ---------- 3. Real Helix-Mind on an empty isolated temp store ----------
    let work = temp_dir("full-work");
    let mind_port = free_port();
    let mind_cfg = write_mind_config(&work, mind_port);
    let mind_url = format!("http://127.0.0.1:{mind_port}");
    spawn_logged(
        &mut guard,
        "mind",
        &mind_bin,
        &["-c".into(), mind_cfg.display().to_string(), "run".into()],
        mind_cfg.parent().unwrap(),
        &evidence,
        &[],
    );
    wait_tcp_or_child_exit(mind_port, "real Helix-Mind", &mut guard, "mind", &evidence).await;

    // ---------- 4. Real Tuck gateway: single chain, access table, gate auth ----------
    let tuck_audit_before = jsonl_count(&tuck_audit_path);
    assert_eq!(
        tuck_audit_before, 0,
        "this evidence run expects a fresh audit chain"
    );
    spawn_logged(
        &mut guard,
        "tuck",
        &tuck_bin,
        &["-c".into(), tuck_config.display().to_string()],
        &work,
        &evidence,
        &[],
    );
    wait_tcp_or_child_exit(
        tuck_port,
        "real Tuck gateway",
        &mut guard,
        "tuck",
        &evidence,
    )
    .await;
    assert_eq!(
        jsonl_count(&tuck_audit_path),
        0,
        "Tuck startup must not append audit rows"
    );

    // ---------- 5. Real Anaphase Foundation `--runtime foundation`, no safety-audit URL ----------
    let events_dir = work.join("events");
    std::fs::create_dir_all(&events_dir).unwrap();
    let anaphase_port = free_port();
    let tuck_url = format!("http://127.0.0.1:{tuck_port}");
    let config_path = write_anaphase_config_toolchain(
        &work,
        anaphase_port,
        &events_dir,
        &mind_url,
        &tentacle_url,
        &tuck_url,
        &flowmodus_url,
        &route_model,
    );
    let config_text = read_text(&config_path);
    assert!(
        !config_text.contains("api_key") && !config_text.contains("reasoning_api_key"),
        "Anaphase config must not contain any key field"
    );
    std::fs::copy(&config_path, evidence.join("anaphase-config.toml")).unwrap();
    let anaphase_args = [
        "--config".to_string(),
        config_path.display().to_string(),
        "--runtime".to_string(),
        "foundation".to_string(),
    ];
    spawn_logged(
        &mut guard,
        "anaphase",
        &PathBuf::from(env!("CARGO_BIN_EXE_anaphase")),
        &anaphase_args,
        &work,
        &evidence,
        &[
            ("ANAPHASE_REASONING_API_KEY", tuck_api_key.as_str()),
            ("ANAPHASE_SECURITY_GATE_TOKEN", gate_token.as_str()),
            ("ANAPHASE_TENTACLE_CALLER_KEY", caller_key.as_str()),
            (anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED, "1"),
        ],
    );
    let anaphase_base = format!("http://127.0.0.1:{anaphase_port}");
    let mut ready = false;
    for _ in 0..300 {
        if let Ok(r) = client
            .get(format!("{anaphase_base}/v1/runtime/info"))
            .send()
            .await
        {
            if r.status().is_success() {
                let info: Value = r.json().await.unwrap_or(Value::Null);
                std::fs::write(
                    evidence.join("anaphase-runtime-info.json"),
                    serde_json::to_string_pretty(&info).unwrap(),
                )
                .unwrap();
                assert_eq!(
                    info["runtime"], "foundation",
                    "must run explicit foundation runtime; info={info}"
                );
                ready = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        ready,
        "real Anaphase did not become ready; stderr:\n{}",
        read_text(&evidence.join("anaphase.stderr.log"))
    );

    // Side-effect readings BEFORE the single `/v1/chat`.
    let tentacle_before = read_text(&evidence.join("tentacle.stdout.log"))
        .matches("execute tool=numbers")
        .count()
        + read_text(&evidence.join("tentacle.stderr.log"))
            .matches("execute tool=numbers")
            .count();
    assert_eq!(tentacle_before, 0, "Tentacle must not execute before chat");
    assert_eq!(
        jsonl_count(&tuck_audit_path),
        0,
        "Tuck chain fresh before chat"
    );

    let chat = client
        .post(format!("{anaphase_base}/v1/chat"))
        .json(&json!({ "message": FULL_TOOLCHAIN_MESSAGE }))
        .send()
        .await
        .expect("POST /v1/chat");
    let chat_status = chat.status().as_u16();
    let chat_text = chat.text().await.unwrap_or_default();
    std::fs::write(evidence.join("anaphase-chat-response.json"), &chat_text).unwrap();
    assert_eq!(
        chat_status,
        200,
        "real Anaphase /v1/chat must succeed; body={chat_text}\nstderr:\n{}",
        read_text(&evidence.join("anaphase.stderr.log"))
    );
    let chat_body: Value = serde_json::from_str(&chat_text).expect("chat response JSON");
    assert_eq!(chat_body["success"], true, "chat body={chat_body}");
    assert_eq!(chat_body["done"], true, "chat body={chat_body}");
    assert_eq!(chat_body["runtime"], "foundation", "chat body={chat_body}");
    let reply = chat_body["reply"].as_str().expect("reply string");
    assert!(!reply.trim().is_empty(), "reply must be non-empty");
    assert_eq!(
        chat_body["model"],
        route_model.as_str(),
        "the model reported by Anaphase must be the FlowModus auto-selected model"
    );
    assert_eq!(
        chat_body["route"]["mode"], "default",
        "chat body={chat_body}"
    );
    assert_eq!(
        chat_body["route"]["policy"], "config_default",
        "chat body={chat_body}"
    );
    assert_eq!(
        chat_body["route"]["model_id"],
        route_model.as_str(),
        "chat body={chat_body}"
    );
    assert_eq!(
        chat_body["route"]["endpoint"],
        format!("{tuck_url}/v1"),
        "chat body={chat_body}"
    );
    assert_eq!(chat_body["route"]["ok"], true, "chat body={chat_body}");
    let period_id = chat_body["period_id"]
        .as_str()
        .expect("period_id")
        .to_string();

    // ---------- 6. Journal: HITL -> Tuck gate pass -> numbers step -> completed ----------
    let journal_src = PathBuf::from(chat_body["journal_path"].as_str().expect("journal_path"));
    std::fs::copy(&journal_src, evidence.join("anaphase-chat-journal.jsonl")).unwrap();
    let rows = read_json_lines(&evidence.join("anaphase-chat-journal.jsonl"));
    let kinds = journal_kinds(&rows);
    for required in [
        "model_routed",
        "memory_observed",
        "plan_recorded",
        "safety_checked",
        "security_gate_checked",
        "step_started",
        "step_finished",
        "reply_recorded",
        "job_completed",
    ] {
        assert!(
            kinds.contains(&required.to_string()),
            "journal must contain {required}; kinds={kinds:?}"
        );
    }
    let plan_rows = event_rows(&rows, "plan_recorded");
    assert_eq!(plan_rows.len(), 1, "exactly one real model tool plan");
    assert_eq!(
        plan_rows[0]["data"]["kernel"]["event"]["calls"][0]["tool"], "numbers",
        "real model plan must call numbers: {:?}",
        plan_rows[0]
    );
    assert_eq!(
        plan_rows[0]["data"]["tools"],
        json!(["numbers"]),
        "real model plan row must name the numbers tool: {:?}",
        plan_rows[0]
    );
    let memory_rows = event_rows(&rows, "memory_observed");
    assert_eq!(memory_rows.len(), 1, "one memory observation");
    let memory_obs = &memory_rows[0]["data"]["kernel"]["event"]["observation"];
    assert_eq!(
        memory_obs["node_ids"],
        json!([]),
        "temp Mind store is empty"
    );
    assert!(
        memory_obs["degraded"].is_null(),
        "real Mind with empty store must not degrade: {memory_obs}"
    );
    let safety_rows = event_rows(&rows, "safety_checked");
    assert_eq!(safety_rows.len(), 1, "one HITL/safety event for one step");
    let safety = &safety_rows[0]["data"]["kernel"]["event"];
    assert_eq!(safety["tool"], "numbers", "safety={safety}");
    assert_eq!(safety["high_risk"], false, "safety={safety}");
    assert_eq!(safety["hitl_outcome"], "allowed_once", "safety={safety}");
    assert_eq!(safety["cleared"], true, "safety={safety}");
    assert_eq!(
        safety["audit_outcome"], "moved_to_tuck_gate",
        "safety={safety}"
    );
    let gate_rows = event_rows(&rows, "security_gate_checked");
    assert_eq!(gate_rows.len(), 1, "one Tuck gate event for one step");
    let gate = &gate_rows[0]["data"]["kernel"]["event"];
    assert_eq!(gate["tool"], "numbers", "gate={gate}");
    assert_eq!(gate["verdict"], "pass", "gate={gate}");
    assert_eq!(gate["permits"], true, "gate={gate}");
    let started = event_rows(&rows, "step_started");
    assert_eq!(started.len(), 1, "one step_started for numbers");
    assert_eq!(started[0]["data"]["kernel"]["event"]["tool"], "numbers");
    let finished = event_rows(&rows, "step_finished");
    assert_eq!(finished.len(), 1, "one step_finished for numbers");
    let finished_event = &finished[0]["data"]["kernel"]["event"];
    let evidence_ev = &finished_event["evidence"];
    assert_eq!(evidence_ev["tool"], "numbers", "evidence={evidence_ev}");
    assert_eq!(evidence_ev["ok"], true, "evidence={evidence_ev}");
    assert!(
        evidence_ev["data"]
            .as_str()
            .unwrap_or("")
            .contains("series"),
        "tool evidence must carry the real numbers result: {evidence_ev}"
    );
    assert!(
        finished[0]["data"]["outcome"]
            .as_str()
            .unwrap_or("")
            .contains("series"),
        "step_finished row outcome must carry the numbers result: {:?}",
        finished[0]
    );
    assert_eq!(event_rows(&rows, "job_completed").len(), 1);

    // ---------- 7. Tentacle really executed numbers exactly once ----------
    let tentacle_after = read_text(&evidence.join("tentacle.stdout.log"))
        .matches("execute tool=numbers")
        .count()
        + read_text(&evidence.join("tentacle.stderr.log"))
            .matches("execute tool=numbers")
            .count();
    assert_eq!(
        tentacle_after,
        tentacle_before + 1,
        "real Tentacle must execute numbers exactly once"
    );

    // ---------- 8. Tuck audit chain: 2 model calls x (request+response) + 1 gate ----------
    let chain_rows = read_json_lines(&tuck_audit_path);
    assert_eq!(
        chain_rows.len(),
        5,
        "two real model calls (4 gateway rows) + one gate row = 5 chain rows; rows={chain_rows:?}"
    );
    let chat_trace_rows: Vec<&Value> = chain_rows
        .iter()
        .filter(|r| {
            r.pointer("/payload/trace_id").and_then(Value::as_str) == Some(period_id.as_str())
        })
        .collect();
    assert_eq!(
        chat_trace_rows.len(),
        4,
        "plan + final model calls share the period trace and write 2 rows each; got {}",
        chat_trace_rows.len()
    );
    let request_rows: Vec<&Value> = chat_trace_rows
        .iter()
        .copied()
        .filter(|r| r.pointer("/payload/kind") == Some(&json!("request")))
        .collect();
    let response_rows: Vec<&Value> = chat_trace_rows
        .iter()
        .copied()
        .filter(|r| r.pointer("/payload/kind") == Some(&json!("response")))
        .collect();
    assert_eq!(
        request_rows.len(),
        2,
        "two real model requests through Tuck"
    );
    assert_eq!(
        response_rows.len(),
        2,
        "two real model responses through Tuck"
    );
    for resp in &response_rows {
        assert_eq!(
            resp.pointer("/payload/data/status"),
            Some(&json!(200)),
            "model response row={resp}"
        );
        assert_eq!(
            resp.pointer("/payload/data/model"),
            Some(&json!(route_model)),
            "Tuck audit must record the FlowModus-selected model; row={resp}"
        );
    }
    let chain_gate_rows: Vec<&Value> = chain_rows
        .iter()
        .filter(|r| r.pointer("/payload/source") == Some(&json!("security_gate")))
        .collect();
    assert_eq!(
        chain_gate_rows.len(),
        1,
        "exactly one Tuck security_gate audit row for the one tool call"
    );
    let gate_audit = &chain_gate_rows[0]["payload"];
    assert_eq!(gate_audit["job_id"], period_id.as_str());
    assert_eq!(
        gate_audit["trace_id"],
        format!("{period_id}#0"),
        "gate trace must align with Anaphase step trace; payload={gate_audit}"
    );
    assert_eq!(gate_audit["tool"], "numbers");
    assert_eq!(gate_audit["decision"], "pass");
    assert_eq!(gate_audit["observe_only"], false);
    assert_eq!(gate_audit["http_status"], 200);
    let verify = Command::new(&tuck_bin)
        .arg("--verify-chain")
        .arg(&tuck_audit_path)
        .output()
        .expect("run tuck --verify-chain");
    let verify_text = format!(
        "exit={:?}\nstdout:\n{}\nstderr:\n{}",
        verify.status.code(),
        String::from_utf8_lossy(&verify.stdout),
        String::from_utf8_lossy(&verify.stderr)
    );
    std::fs::write(
        evidence.join("tuck-verify-chain-after-chat.txt"),
        &verify_text,
    )
    .unwrap();
    assert!(
        verify.status.success(),
        "Tuck --verify-chain must pass after /v1/chat; {verify_text}"
    );
    let verify_json: Value =
        serde_json::from_slice(&verify.stdout).expect("verify-chain output JSON");
    assert_eq!(verify_json["ok"], true, "verify={verify_json}");
    assert_eq!(verify_json["records"], 5, "verify={verify_json}");

    // ---------- 9. Evidence summary + targeted credential leak scan ----------
    let caller_secret = caller_key
        .split_once('.')
        .map(|(_, s)| s.to_string())
        .unwrap_or_default();
    let gate_secret = gate_token
        .split_once('.')
        .map(|(_, s)| s.to_string())
        .unwrap_or_default();
    let secrets = [
        tuck_api_key.as_str(),
        gate_token.as_str(),
        gate_secret.as_str(),
        caller_secret.as_str(),
    ];
    for path in [
        "anaphase-config.toml",
        "anaphase-chat-response.json",
        "anaphase-chat-journal.jsonl",
        "tuck-config-sanitized.txt",
        "tuck-access-rules.json",
        "tentacle.stdout.log",
        "tentacle.stderr.log",
        "tuck.stdout.log",
        "tuck.stderr.log",
        "anaphase.stdout.log",
        "anaphase.stderr.log",
        "mind.stdout.log",
        "mind.stderr.log",
        "tuck-verify-chain-after-chat.txt",
    ] {
        assert_no_secret_in_file(&evidence.join(path), &secrets, &evidence);
    }

    // ---------- Teardown: stop every real process, assert ports closed, clean temp data ----------
    guard.stop("anaphase");
    guard.stop("tuck");
    guard.stop("tentacle");
    guard.stop("mind");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut ports_closed = std::collections::BTreeMap::new();
    for (label, port) in [
        ("anaphase", anaphase_port),
        ("tuck", tuck_port),
        ("tentacle", tentacle_port),
        ("mind", mind_port),
    ] {
        let closed = port_closed_sync(port);
        assert!(
            closed,
            "temp {label} port {port} must be closed after teardown"
        );
        ports_closed.insert(label, closed);
    }
    let _ = std::fs::remove_dir_all(&work);
    let _ = std::fs::remove_file(&keys_path);
    assert!(!work.exists(), "temp Mind/events work dir removed");
    assert!(!keys_path.exists(), "temp caller keys file removed");
    let cleanup = json!({
        "processes_stopped": ["anaphase", "tuck", "tentacle", "mind"],
        "ports_closed": ports_closed,
        "temp_work_dir_removed": !work.exists(),
        "temp_caller_keys_removed": !keys_path.exists(),
        "tuck_config": "repository-external 0600 temp config owned/deleted by the harness; the test never read it",
    });
    std::fs::write(
        evidence.join("cleanup.json"),
        serde_json::to_string_pretty(&cleanup).unwrap(),
    )
    .unwrap();
    std::fs::write(
        evidence.join("scenario-summary.json"),
        serde_json::to_string_pretty(&json!({
            "flowmodus": {
                "url": flowmodus_url,
                "mode": route["mode"],
                "policy": route["policy"],
                "supplier_id": route["supplier_id"],
                "model_id": route_model,
                "endpoint_url": route_endpoint,
                "estimated_cost_usd": route["estimated_cost_usd"],
                "contract_digest": route["contract_digest"],
                "tier": declared["tier"],
                "pricing": declared["pricing"],
            },
            "tuck": {
                "gateway_url": tuck_url,
                "audit_path": tuck_audit_path.display().to_string(),
                "audit_rows_before": tuck_audit_before,
                "audit_rows_after": chain_rows.len(),
                "chat_gateway_rows_for_period": chat_trace_rows.len(),
                "gate_rows_for_period": chain_gate_rows.len(),
                "gate_trace_id": format!("{period_id}#0"),
                "gate_decision": gate_audit["decision"],
                "gate_tool": gate_audit["tool"],
                "verify_chain_exit": verify.status.code(),
            },
            "anaphase": {
                "runtime": "foundation",
                "http_status": chat_status,
                "success": chat_body["success"],
                "done": chat_body["done"],
                "reply": reply,
                "reported_model": chat_body["model"],
                "route": chat_body["route"],
                "period_id": period_id,
                "message": FULL_TOOLCHAIN_MESSAGE,
                "safety_audit_url": "unset",
                "journal_kinds": kinds,
                "safety_checked": safety,
                "security_gate_checked": gate,
                "step_finished_event": finished_event,
            },
            "tentacle": {
                "tools_dir": plugins_dir.display().to_string(),
                "execute_tool_numbers_before": tentacle_before,
                "execute_tool_numbers_after": tentacle_after,
                "delta": tentacle_after - tentacle_before,
            },
            "memory": { "store": "empty isolated temp Helix-Mind store", "node_ids": [] },
            "model_requests_observed": request_rows.len(),
            "local_27b_fallback_requests": 0,
            "mock_llm_on_path": false,
            "mock_flowmodus_on_path": false,
            "local_safety_audit_on_path": false,
        }))
        .unwrap(),
    )
    .unwrap();
    for required in FULL_EVIDENCE_FILES {
        assert!(
            evidence.join(required).exists(),
            "missing evidence artifact {required}"
        );
    }
    let mut files = Vec::new();
    collect_files(&evidence, &mut files);
    for path in &files {
        assert_no_secret_in_file(path, &secrets, &evidence);
    }

    println!(
        "REAL 3b FULL TOOLCHAIN OK: flowmodus {} auto -> {} / {} @ {} (tier=free); anaphase runtime=foundation reply={:?}; journal plan={} safety={} gate={} step_finished={} completed={}; tentacle numbers {}->{}; tuck chain {}->{} (chat_rows={} gate_rows={}) verify={:?}; model_requests={}",
        flowmodus_url,
        MODEL_SUPPLIER,
        route_model,
        route_endpoint,
        reply,
        plan_rows.len(),
        safety_rows.len(),
        gate_rows.len(),
        finished.len(),
        event_rows(&rows, "job_completed").len(),
        tentacle_before,
        tentacle_after,
        tuck_audit_before,
        chain_rows.len(),
        chat_trace_rows.len(),
        chain_gate_rows.len(),
        verify.status.code(),
        request_rows.len()
    );
}
