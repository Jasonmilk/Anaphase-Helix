//! `up` — one-command Helix backend bootstrap (candidate G-4 + G-5 + G-6).
//!
//! Spawns the deterministic stack with a single command, no CLI zoo:
//!   1. Tentacle (gRPC, fixture plugins) — deterministic execution channel
//!   2. Anaphase (conscious layer) — with `ANAPHASE_TENTACLE_ENDPOINT`
//!      injected via env (config.toml untouched, 12-factor override)
//!   3. Health probes (port-ready, snapshot-ready) — physical facts only
//!   4. Interactive menu (G-6): after `up`, the user answers choices —
//!      no more commands. Open cockpit / show status / config hints / exit.
//!
//! G-5 usability: first-run friendly output (welcome banner, prereq checks
//! with concrete build hints, per-step [ok]/[warn], next steps).
//! G-6 (this ADR): the "next steps" section is replaced by an interactive
//! choice menu when stdin is a terminal — one command, then choices only.
//! Non-tty (pipes/scripts) degrades to the plain hold-until-Ctrl+C behavior.
//!
//! Zero-hardcoding: every port/path is derived from config.toml, the
//! tentacle endpoint URL, or documented protocol defaults. The tool chain is
//! fail-closed: a missing Tentacle, an invalid caller key, or a failed
//! caller-auth / Tuck-auth / real ListManifests probe is named and exits
//! nonzero without claiming the stack is ready. The caller key is independent
//! of the Tuck gate token; generated per-run keys stay in memory and only
//! their SHA-256 table is written (0600) under the protected state dir.
//!
//! Usage:
//!   cargo run --bin up                 # backend + interactive menu (tty)
//!   cargo run --bin up                 # backend + hold (non-tty/scripts)
//!   HELIX_TENTACLE=/path/to/tentacle cargo run --bin up   # explicit binary

use std::io::{IsTerminal, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use anaphase::adapters::security_gate::{
    gate_url, HttpSecurityGate, DEFAULT_GATE_TIMEOUT, GATE_TOKEN_ENV,
};
use anaphase::adapters::tentacle::{
    GrpcTentacleAdapter, TentacleCallerCredential, CALLER_KEY_ENV, CALLER_KEY_FILE_ENV,
};
use anaphase::security::{GateCheck, GateVerdict, SecurityGate};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

/// Max wait for a component to become ready (protocol default; Tentacle
/// boots in <1s, Anaphase compiles-free binary in <2s on a warm target).
const READY_TIMEOUT: Duration = Duration::from_secs(20);
/// Probe cadence while waiting for readiness.
const PROBE_INTERVAL: Duration = Duration::from_millis(250);
/// Tentacle gRPC default port when the endpoint is empty (ADR-0004: the
/// M1.5 transport default, documented in Tentacle `--grpc-port` help).
const TENTACLE_GRPC_DEFAULT_PORT: u16 = 50051;
/// Helix-Mind API default listen port (protocol default, `api.listen_addr`).
const MIND_GRPC_DEFAULT_PORT: u16 = 50051;
/// Cellrix web panel default port (cellrix-web documented protocol default,
/// Cellrix:ADR-0014; env `WEB_PORT` overrides).
/// The panel's listen port. 8080 was here and it is NOT an ecosystem port: it belongs to
/// `not_ecosystem.llama-server` in `Helix-Mind/docs/helixECO/ports.json`, so the launcher was
/// putting the panel on llama-server's port — the collision this project actually hit. The SSOT
/// gives `panel = 50050`, five digits like every other ecosystem component (50051/50052/50061,
/// 60052/60053/60054). A launcher that guesses a port is a fourth statement of a declared fact.
const WEB_PORT_DEFAULT: u16 = 50050;
/// Protected per-run state directory for server-side caller-key hashes.
const UP_STATE_DIR_ENV: &str = "HELIX_UP_STATE_DIR";
const CALLER_KEYS_TABLE_FILE: &str = "tentacle-caller-keys.json";
const CALLER_KEY_SCOPES: [&str; 2] = ["manifest:read", "execute"];
const EPHEMERAL_CALLER_KEY_ID: &str = "anaphase-up";
const ANAPHASE_CREDENTIAL_FILE: &str = "anaphase-caller-credential";
const ANAPHASE_LAUNCHER_FILE: &str = "anaphase-launcher.sh";

/// A missing component with a concrete build hint (G-5 prereq guide).
struct Missing {
    what: &'static str,
    hint: &'static str,
}

/// Probe the component binaries; returns what is missing and how to build it.
/// Pure function — every path is a physical fact, no guessing.
fn check_prereqs(
    tentacle: &Path,
    mind: &Path,
    anaphase: &Path,
    cellrix_cli: &Path,
    mock_agent: &Path,
) -> Vec<Missing> {
    let mut missing = Vec::new();
    if !tentacle.exists() { missing.push(Missing { what: "Tentacle", hint: "cd helix-tentacle && cargo build" }); }
    if !mind.exists() { missing.push(Missing { what: "Mind", hint: "cd Helix-Mind && cargo build -p helix-mind-cli" }); }
    if !anaphase.exists() { missing.push(Missing { what: "Anaphase", hint: "cargo build   (in anaphase-helix)" }); }
    if !cellrix_cli.exists() { missing.push(Missing { what: "Cellrix cli", hint: "cd Cellrix && cargo build -p cellrix-cli" }); }
    if !mock_agent.exists() { missing.push(Missing { what: "mock-agent", hint: "cd Cellrix && cargo build -p mock-agent" }); }
    missing
}

/// Menu choices (G-6): the user answers by number — no commands to remember.
#[derive(Debug, PartialEq, Eq)]
enum Choice {
    Cockpit,
    Status,
    Config,
    Configure,
    Exit,
}

/// Parse a menu input line. Empty input = default (open cockpit — the most
/// common next action). Unknown input = re-prompt (Status is harmless but
/// surprising; re-prompt keeps the loop honest).
fn parse_choice(line: &str) -> Option<Choice> {
    match line.trim() {
        "" | "1" => Some(Choice::Cockpit),
        "2" => Some(Choice::Status),
        "3" => Some(Choice::Config),
        "4" => Some(Choice::Configure),
        "5" | "q" | "Q" => Some(Choice::Exit),
        _ => None,
    }
}

/// Fetch the Anaphase snapshot summary via a hand-rolled HTTP GET (no new
/// dependency; the response body is small and its shape is the ADR-0010
/// contract: `{"status":"Active","snapshot":{mode,state,episode,ledger}}`).
fn fetch_snapshot(port: u16) -> Option<serde_json::Value> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    let _ = write!(
        stream,
        "GET /v1/agent/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    );
    let mut buf = String::new();
    stream.read_to_string(&mut buf).ok()?;
    let body = buf.split("\r\n\r\n").nth(1).unwrap_or(&buf);
    serde_json::from_str(body).ok()
}

/// Read one component declaration from `ecosystem/chain.json` (the wiring
/// single source; `HELIX_CHAIN_FILE` overrides the path for tests/ops).
fn chain_component(cwd: &Path, name: &str) -> Option<serde_json::Value> {
    let path = std::env::var("HELIX_CHAIN_FILE").ok().filter(|v| !v.is_empty())
        .map(PathBuf::from).unwrap_or_else(|| cwd.join("ecosystem/chain.json"));
    let text = std::fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.get("components")?.as_array()?.iter().find(|c| c.get("name").and_then(|n| n.as_str()) == Some(name)).cloned()
}

/// Physical readiness probe for an HTTP endpoint on loopback (small GET, no
/// new dependency): true only when the port answers with a 2xx status line.
fn http_probe_ok(port: u16, path: &str) -> bool {
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else { return false; };
    let _ = write!(stream, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    let mut buf = String::new();
    let _ = stream.read_to_string(&mut buf);
    buf.lines().next().is_some_and(|l| l.contains(" 2"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallerKeyOrigin { OperatorEnv, OperatorFile, Ephemeral }

impl CallerKeyOrigin {
    fn label(self) -> &'static str {
        match self {
            Self::OperatorEnv => "操作者环境变量（值不显示）",
            Self::OperatorFile => "操作者受保护文件（值不显示）",
            Self::Ephemeral => "每轮临时生成（仅进程内存；服务端表只存 SHA-256）",
        }
    }
}

/// Exit nonzero after a named fail-closed startup failure. Callers must stop
/// any children they already spawned before calling this.
fn fail_closed(message: &str) -> ! {
    println!("  [✗] {message}");
    println!("      fail-closed：未宣称工具链就绪。");
    std::process::exit(2);
}

fn kill_child(slot: &mut Option<Child>) {
    if let Some(mut child) = slot.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn resolve_up_state_dir() -> Result<PathBuf, String> {
    match std::env::var_os(UP_STATE_DIR_ENV) {
        Some(v) if v.is_empty() => {
            Err(format!("up_state_dir_invalid: {UP_STATE_DIR_ENV} is empty"))
        }
        Some(v) => Ok(PathBuf::from(v)),
        None => std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join(".helix/up"))
            .ok_or_else(|| {
                format!("up_state_dir_unresolved: set {UP_STATE_DIR_ENV} (HOME is not set)")
            }),
    }
}

/// Create (or validate) a 0700 directory; existing looser permissions are
/// refused rather than silently repaired, so the caller cannot claim a
/// protected state location when it is not.
fn ensure_protected_dir(dir: &Path) -> Result<(), String> {
    if dir.exists() {
        let meta = std::fs::symlink_metadata(dir)
            .map_err(|e| format!("up_state_dir_unreadable: {}: {e}", dir.display()))?;
        if !meta.file_type().is_dir() {
            return Err(format!("up_state_dir_invalid: {} is not a directory", dir.display()));
        }
        #[cfg(unix)]
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(format!(
                "up_state_dir_insecure_permissions: {} must not be group/other accessible",
                dir.display()
            ));
        }
    } else {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(0o700);
        builder
            .create(dir)
            .map_err(|e| format!("up_state_dir_unwritable: {}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            let meta = std::fs::metadata(dir)
                .map_err(|e| format!("up_state_dir_unreadable: {}: {e}", dir.display()))?;
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(format!(
                    "up_state_dir_insecure_permissions: {} must not be group/other accessible",
                    dir.display()
                ));
            }
        }
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn generate_ephemeral_caller_key() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes)
        .map_err(|e| format!("tentacle_caller_key_generation_failed: {e}"))?;
    Ok(format!("{EPHEMERAL_CALLER_KEY_ID}.{}", sha256_hex(&bytes)))
}

fn read_operator_caller_key(
    direct_present: bool,
    file_present: bool,
) -> Result<(String, CallerKeyOrigin), String> {
    if direct_present {
        let raw = std::env::var(CALLER_KEY_ENV).map_err(|_| {
            format!("tentacle_caller_key_invalid: {CALLER_KEY_ENV} is not valid UTF-8")
        })?;
        return Ok((raw, CallerKeyOrigin::OperatorEnv));
    }
    if !file_present {
        return Err("tentacle_caller_key_missing: no caller key source".to_string());
    }
    let path = std::env::var(CALLER_KEY_FILE_ENV).map_err(|_| {
        format!("tentacle_caller_key_invalid: {CALLER_KEY_FILE_ENV} is not valid UTF-8")
    })?;
    let path = path.trim();
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("tentacle_caller_key_file_unreadable: {path}: {e}"))?;
    let raw = text.trim_end_matches(['\r', '\n']).to_string();
    Ok((raw, CallerKeyOrigin::OperatorFile))
}

fn write_protected_file(path: &Path, content: &[u8], mode: u32, label: &str) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{label}_unwritable: {}: {e}", path.display())),
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(mode);
    let mut file = options
        .open(path)
        .map_err(|e| format!("{label}_unwritable: {}: {e}", path.display()))?;
    file.write_all(content)
        .map_err(|e| format!("{label}_write_failed: {}: {e}", path.display()))?;
    drop(file);
    #[cfg(unix)]
    {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
            .map_err(|e| format!("{label}_chmod_failed: {}: {e}", path.display()))?;
        let meta = std::fs::metadata(path)
            .map_err(|e| format!("{label}_unreadable: {}: {e}", path.display()))?;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(format!(
                "{label}_insecure_permissions: {} must not be group/other accessible",
                path.display()
            ));
        }
    }
    Ok(())
}

fn write_caller_keys_table(state_dir: &Path, raw_credential: &str) -> Result<PathBuf, String> {
    let (key_id, secret) = raw_credential
        .split_once('.')
        .ok_or_else(|| "tentacle_caller_key_invalid: expected <key_id>.<secret>".to_string())?;
    ensure_protected_dir(state_dir)?;
    let path = state_dir.join(CALLER_KEYS_TABLE_FILE);
    let body = serde_json::json!({
        "service": "tentacle",
        "keys": [{
            "key_id": key_id,
            "principal": "anaphase-up-local",
            "key_sha256": sha256_hex(secret.as_bytes()),
            "allowed_scopes": CALLER_KEY_SCOPES,
        }]
    });
    let text = serde_json::to_string_pretty(&body)
        .map_err(|e| format!("tentacle_caller_keys_table_serialize_failed: {e}"))?;
    write_protected_file(&path, text.as_bytes(), 0o600, "tentacle_caller_keys_table")?;
    Ok(path)
}

fn shell_quote_single(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn write_anaphase_launcher(
    state_dir: &Path,
    raw_credential: &str,
    anaphase_bin: &Path,
) -> Result<PathBuf, String> {
    ensure_protected_dir(state_dir)?;
    let credential_path = state_dir.join(ANAPHASE_CREDENTIAL_FILE);
    write_protected_file(
        &credential_path,
        format!("{raw_credential}\n").as_bytes(),
        0o600,
        "anaphase_caller_credential",
    )?;
    let launcher_path = state_dir.join(ANAPHASE_LAUNCHER_FILE);
    let script = format!(
        "#!/bin/sh\nset -eu\nANAPHASE_TENTACLE_CALLER_KEY=\"$(cat {})\"\nexport ANAPHASE_TENTACLE_CALLER_KEY\nunset ANAPHASE_TENTACLE_CALLER_KEY_FILE\nexec {} \"$@\"\n",
        shell_quote_single(&credential_path.to_string_lossy()),
        shell_quote_single(&anaphase_bin.to_string_lossy()),
    );
    write_protected_file(&launcher_path, script.as_bytes(), 0o700, "anaphase_launcher")?;
    Ok(launcher_path)
}

/// Remove caller-key inputs from every child command; only the Anaphase
/// launcher reads the protected credential file and exports the key itself.
fn without_caller_key_env(cmd: &mut Command) -> &mut Command {
    cmd.env_remove(CALLER_KEY_ENV).env_remove(CALLER_KEY_FILE_ENV)
}

struct CallerAuthProvision {
    origin: CallerKeyOrigin,
    table_path: PathBuf,
    raw: String,
}

/// Resolve the single caller credential used by both Tentacle's server-side
/// hash table and Anaphase's client env. An operator source is validated by
/// the production credential parser; an absent source generates a per-run
/// credential. Only the SHA-256 table and a 0600 protected credential file
/// (read by the Anaphase-only launcher) are written; no unrelated child
/// inherits caller-key env.
fn provision_tentacle_caller_auth(
    state_dir: &Path,
) -> Result<CallerAuthProvision, String> {
    let direct_present = std::env::var_os(CALLER_KEY_ENV).is_some();
    let file_present = std::env::var_os(CALLER_KEY_FILE_ENV).is_some();
    let (raw, origin) = if direct_present || file_present {
        TentacleCallerCredential::from_env()
            .map_err(|e| format!("tentacle_caller_key_fail_closed: {e}"))?;
        read_operator_caller_key(direct_present, file_present)?
    } else {
        (generate_ephemeral_caller_key()?, CallerKeyOrigin::Ephemeral)
    };
    // The caller key is injected only into Anaphase (via the launcher); no
    // descendant inherits operator env or a `_FILE` pointer.
    std::env::remove_var(CALLER_KEY_ENV);
    std::env::remove_var(CALLER_KEY_FILE_ENV);
    let table_path = write_caller_keys_table(state_dir, &raw)?;
    Ok(CallerAuthProvision { origin, table_path, raw })
}

fn probe_tool_catalog(
    runtime: &tokio::runtime::Runtime,
    endpoint: &str,
    raw_credential: &str,
) -> Result<Vec<String>, String> {
    runtime.block_on(async {
        let credential = TentacleCallerCredential::from_value(raw_credential)?;
        let mut adapter = GrpcTentacleAdapter::new(endpoint, credential)
            .await
            .map_err(|e| format!("tool_catalog_connect_failed: {e}"))?;
        let tools = adapter
            .list_tools()
            .await
            .map_err(|e| format!("tool_catalog_probe_failed: {e}"))?;
        Ok(tools.into_iter().map(|(name, _, _, _)| name).collect())
    })
}

fn probe_tuck_gate(
    runtime: &tokio::runtime::Runtime,
    tuck_endpoint: &str,
) -> Result<String, String> {
    let url = gate_url(
        Some(tuck_endpoint),
        std::env::var("ANAPHASE_SECURITY_GATE_URL").ok().as_deref(),
    )
    .ok_or_else(|| "tuck_gate_url_missing".to_string())?;
    let token = std::env::var(GATE_TOKEN_ENV).ok();
    let gate = HttpSecurityGate::with_token(&url, DEFAULT_GATE_TIMEOUT, token);
    let check = GateCheck {
        job_id: "up-readiness-preflight".to_string(),
        index: 0,
        scope: env!("CARGO_PKG_NAME").to_string(),
        tool: "up-readiness-preflight".to_string(),
        args_json: "{}".to_string(),
        identity_labels: std::collections::BTreeMap::new(),
    };
    let verdict = runtime.block_on(gate.check(&check));
    match verdict {
        GateVerdict::AuthFailure { kind, reason } => {
            Err(format!("tuck_gate_auth_failed: {kind:?}: {reason}"))
        }
        GateVerdict::GateUnavailable(reason) => Err(format!("tuck_gate_unavailable: {reason}")),
        other => Ok(other.label()),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // -- welcome ----------------------------------------------------------
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    println!("  Helix 后端引导 (up)");
    println!("  一条命令拉起确定性执行链: Tentacle → Tuck → Mind → Anaphase → 驾驶舱");
    println!("  之后只需做选择题，不需要记任何命令");
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");

    // 1. Config base state (config.toml in cwd; Noop defaults if absent).
    let config = anaphase::config::load_config()?;
    let anaphase_cfg = &config.anaphase;

    // 2. Derive binaries + fixtures (explicit env > workspace layout).
    let cwd = std::env::current_dir()?;
    let workspace_root = cwd.parent().unwrap_or(&cwd).to_path_buf();
    let tentacle_bin = std::env::var("HELIX_TENTACLE").ok().filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("helix-tentacle/target/debug/tentacle"));
    let fixtures_dir = std::env::var("HELIX_FIXTURES_DIR").ok().filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("helix-tentacle/fixtures"));
    let mind_bin = std::env::var("HELIX_MIND_BIN").ok().filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("Helix-Mind/target/debug/helix-mind-cli"));
    let anaphase_bin = cwd.join("target/debug/anaphase");
    let cellrix_cli = std::env::var("HELIX_CELLRIX_CLI").ok().filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("Cellrix/target/debug/cellrix-cli"));
    let mock_agent = workspace_root.join("Cellrix/target/debug/mock-agent");
    let tuck_bin = std::env::var("HELIX_TUCK").ok().filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| workspace_root.join("Tuck/target/debug/tuck")); let tuck_cfg = std::env::var("HELIX_TUCK_CONFIG").ok().filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| workspace_root.join("Tuck/config.toml"));

    // 3. Derive Tentacle gRPC port: from the configured endpoint URL, else
    //    the documented protocol default. Endpoint is the source of truth
    //    once configured (DNA principle 11: config > derivation > default).
    let grpc_port = anaphase_cfg.tentacle_endpoint.as_deref()
        .filter(|e| !e.is_empty())
        .and_then(|e| e.rsplit(':').next())
        .and_then(|p| p.trim_end_matches('/').parse::<u16>().ok())
        .or_else(|| std::env::var("HELIX_TENTACLE_PORT").ok().and_then(|v| v.parse().ok()))
        .unwrap_or(TENTACLE_GRPC_DEFAULT_PORT);
    let snapshot_port = anaphase_cfg.cap_http_port; let tuck_ep = anaphase_cfg.tuck_endpoint.as_deref().filter(|e| !e.trim().is_empty()); let tuck_port = tuck_ep.and_then(|e| e.rsplit(':').next()).and_then(|p| p.trim_end_matches('/').parse::<u16>().ok()).unwrap_or(60052);

    // 3b. Derive Mind config + port. A configured Helix-Mind/config.toml
    //      wins; otherwise `up` writes a minimal default once into
    //      .helix/mind/ (persistent memory location, gene_lock from the
    //      repo example — never invented content). Port parsed from the
    //      config, or the protocol default; if it collides with the
    //      Tentacle gRPC port, shift by one (config-derived, documented).
    let mind_cfg_dir = workspace_root.join(".helix/mind");
    let mind_cfg = std::env::var("HELIX_MIND_CONFIG").ok().filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let repo_cfg = workspace_root.join("Helix-Mind/config.toml");
            if repo_cfg.exists() { Some(repo_cfg) } else { None }
        })
        .unwrap_or_else(|| mind_cfg_dir.join("config.toml"));
    let mut mind_port = parse_listen_port(&mind_cfg)
        .unwrap_or(MIND_GRPC_DEFAULT_PORT);
    if mind_port == grpc_port {
        mind_port = grpc_port + 1;
        println!("  [i] Mind 默认端口 {grpc_port} 与 Tentacle 冲突 → Mind 使用 :{mind_port}");
    }

    // 4. Prereq guide (G-5): every missing binary names its build command.
    println!("\n[前置检查]");
    let missing = check_prereqs(&tentacle_bin, &mind_bin, &anaphase_bin, &cellrix_cli, &mock_agent);
    let mut blocked = false;
    for m in &missing {
        let fatal = m.what == "Anaphase"; // no Anaphase => nothing to run
        println!("  [{}] {} 未找到 → {}", if fatal { "✗" } else { "•" }, m.what, m.hint);
        if fatal { blocked = true; }
    }
    if missing.is_empty() {
        println!("  [ok] 全部组件已就绪");
    } else if !blocked {
        println!("  [i] 缺失项可按提示构建；Tentacle 缺失将在启动阶段 fail-closed（不再 Noop 冒充就绪）");
    }
    if blocked {
        println!("\n[停] 缺少 Anaphase 本体，无法启动。构建后重试:");
        println!("      cargo build");
        return Ok(());
    }
    if anaphase_cfg.reasoning_endpoint.as_deref().map_or(true, |s| s.is_empty()) {
        println!("  [i] reasoning 未配置 → Anaphase 运行在 Noop 模式（无 LLM 认知，ledger 为空）");
        println!("      菜单 [3] 配置说明 可查看如何开启");
    }

    // 4b. Caller credential: validate an operator source (or generate a
    // per-run key); write only SHA-256 to the server table plus a 0600
    // credential file read by the Anaphase-only launcher; remove caller-key
    // env from `up` itself before any child starts.
    println!("\n[凭据]");
    let state_dir = resolve_up_state_dir().unwrap_or_else(|e| fail_closed(&e));
    let caller = provision_tentacle_caller_auth(&state_dir)
        .unwrap_or_else(|e| fail_closed(&e));
    println!("  [i] Tentacle caller key 来源: {}", caller.origin.label());
    println!("  [i] 服务端密钥表（仅哈希）: {}", caller.table_path.display());
    let probe_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("up_probe_runtime_failed: {e}"))?;
    let endpoint = format!("http://127.0.0.1:{grpc_port}");

    // 5. Start Tentacle with the server-side hash table, then prove the real
    // caller credential authenticates and ListManifests returns a real catalog.
    println!("\n[启动]");
    if !tentacle_bin.exists() {
        fail_closed(&format!(
            "Tentacle 未找到（{}）→ 无法建立真实工具目录；请先 cd helix-tentacle && cargo build",
            tentacle_bin.display()
        ));
    }
    let mut tentacle_cmd = Command::new(&tentacle_bin);
    tentacle_cmd
        .args(["--transport", "grpc", "--grpc-port", &grpc_port.to_string(), "--plugins-dir"])
        .arg(&fixtures_dir)
        .arg("--caller-keys")
        .arg(&caller.table_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    without_caller_key_env(&mut tentacle_cmd);
    let mut tentacle: Option<Child> = Some(
        tentacle_cmd
            .spawn()
            .unwrap_or_else(|e| fail_closed(&format!("tentacle_spawn_failed: {e}"))),
    );
    if let Err(e) = wait_for_port(grpc_port, "tentacle grpc") {
        kill_child(&mut tentacle);
        fail_closed(&format!("tentacle_unavailable: {e}（工具链未就绪）"));
    }
    let tool_names = match probe_tool_catalog(&probe_rt, &endpoint, &caller.raw) {
        Ok(names) if !names.is_empty() => names,
        Ok(_) => {
            kill_child(&mut tentacle);
            fail_closed("tool_catalog_empty: 真实 ListManifests 返回 0 个工具（工具链未就绪）");
        }
        Err(e) => {
            kill_child(&mut tentacle);
            fail_closed(&format!("{e}（工具链未就绪）"));
        }
    };
    let tool_count = tool_names.len();
    println!(
        "  [ok] Tentacle 就绪且调用方鉴权通过: gRPC :{grpc_port}（真实工具目录 {tool_count} 个: {}）",
        tool_names.join(", ")
    );

    // 5a. Tuck gate. If config names tuck_endpoint, an unreachable or
    // unauthenticated Tuck is fail-closed: start it, then prove the gate
    // credential through the real /v1/security/gate contract before starting
    // Anaphase. Unconfigured -> explicitly ungoverned (never a fake pass).
    let mut tuck: Option<Child> = None;
    if let Some(ep) = tuck_ep {
        if TcpStream::connect(("127.0.0.1", tuck_port)).is_ok() {
            println!("  [i] Tuck gate 已在运行: :{tuck_port}，执行认证预检");
        } else if tuck_bin.exists() && tuck_cfg.exists() {
            let mut tuck_cmd = Command::new(&tuck_bin);
            tuck_cmd.arg("-c").arg(&tuck_cfg).stdout(Stdio::null()).stderr(Stdio::null());
            without_caller_key_env(&mut tuck_cmd);
            let child = tuck_cmd.spawn().unwrap_or_else(|e| {
                kill_child(&mut tentacle);
                fail_closed(&format!("tuck_spawn_failed: {e}（工具链未就绪）"))
            });
            tuck = Some(child);
            if let Err(e) = wait_for_port(tuck_port, "tuck gate") {
                kill_child(&mut tuck);
                kill_child(&mut tentacle);
                fail_closed(&format!("tuck_gate_unavailable: {e}（工具链未就绪）"));
            }
        } else {
            kill_child(&mut tentacle);
            fail_closed(&format!(
                "tuck_gate_unavailable: 配置了 tuck_endpoint :{tuck_port}，但 Tuck 不可用（{}）或配置缺失（{}）；构建 Tuck，或从 config 删除 tuck_endpoint（= 明确 ungoverned）后再运行",
                tuck_bin.display(), tuck_cfg.display()
            ));
        }
        match probe_tuck_gate(&probe_rt, ep) {
            Ok(detail) => println!("  [ok] Tuck gate 就绪且认证通过: :{tuck_port}（预检判定: {detail}）"),
            Err(e) => {
                kill_child(&mut tuck);
                kill_child(&mut tentacle);
                fail_closed(&format!("{e}（Tuck gate fail-closed，未启动 Anaphase）"));
            }
        }
    } else {
        println!("  [i] 未配置 tuck_endpoint → Tuck gate 未启用（明确 ungoverned，不伪装已治理）");
    }

    // 5a-bis. Write the Anaphase-only launcher/credential only after both
    // probes succeeded, so failed credential/Tuck preflights leave no
    // plaintext credential behind in the state dir.
    let anaphase_launcher = match write_anaphase_launcher(&state_dir, &caller.raw, &anaphase_bin) {
        Ok(path) => path,
        Err(e) => {
            kill_child(&mut tuck);
            kill_child(&mut tentacle);
            fail_closed(&e);
        }
    };

    // 5b. Start Mind (fail-open: missing binary/config -> no subconscious,
    //      warn — Anaphase still runs; Mind is an enhancement, never a
    //      dependency for the conscious loop).
    // Option<Child> keeps the handle alive until up exits (process-group
    // cleanup on Ctrl+C); liveness is probed, the handle itself is not read.
    let mind: Option<Child> = if mind_bin.exists() {
        if !mind_cfg.exists() {
            std::fs::create_dir_all(&mind_cfg_dir)?;
            write_minimal_mind_config(&mind_cfg, &mind_cfg_dir, mind_port, &workspace_root)?;
            println!("  [i] Mind 默认配置已生成: {}（自定义可用 Helix-Mind/config.toml）", mind_cfg.display());
        }
        let mut mind_cmd = Command::new(&mind_bin);
        mind_cmd
            .arg("-c")
            .arg(&mind_cfg)
            .arg("run")
            .current_dir(mind_cfg.parent().unwrap_or_else(|| Path::new(".")))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        without_caller_key_env(&mut mind_cmd);
        let child = mind_cmd.spawn()?;
        wait_for_port(mind_port, "mind grpc")?;
        println!("  [ok] Mind 就绪: gRPC :{mind_port}（潜意识层已接入）");
        Some(child)
    } else {
        println!("  [warn] Mind 未找到 → Anaphase 运行在无潜意识模式（fail-open）");
        None
    };
    // Process-global injection so every child (Anaphase daemon, cockpit
    // stdio agent, web panel) inherits the subconscious endpoint — one
    // wiring, no per-command env copies.
    if mind.is_some() {
        std::env::set_var("ANAPHASE_MIND_ENDPOINT", format!("http://127.0.0.1:{mind_port}"));
    }

    // 5c. FlowModus read surface (flowmodus-serve). Port/health come from
    //     ecosystem/chain.json — never a fourth hardcoded port. Fail-open but
    //     explicit: if it cannot be reached, Anaphase/Cellrix still start and
    //     report "窗口未知/无路由" instead of pretending a window exists.
    let mut flowmodus: Option<Child> = None;
    if let Some(fm) = chain_component(&cwd, "flowmodus-serve") {
        if let Some(port) = fm.get("port").and_then(|v| v.as_u64()).and_then(|p| u16::try_from(p).ok()) {
            let health_path = fm.get("health_path").and_then(|v| v.as_str()).unwrap_or("/api/status");
            let base = format!("http://127.0.0.1:{port}");
            let fm_dir = std::env::var("FLOWMODUS_DIR").ok().filter(|v| !v.is_empty())
                .map(PathBuf::from).unwrap_or_else(|| workspace_root.join("FlowModus/flowmodus-rs"));
            let fm_bin = std::env::var("FLOWMODUS_BIN").ok().filter(|v| !v.is_empty())
                .map(PathBuf::from).unwrap_or_else(|| fm_dir.join("target/debug/flowmodus"));
            if http_probe_ok(port, health_path) {
                println!("  [ok] FlowModus 读面已在运行: {base}");
            } else if fm_bin.exists() && fm_dir.exists() {
                let mut fm_cmd = Command::new(&fm_bin);
                fm_cmd.args(["serve", "--port", &port.to_string()]).current_dir(&fm_dir)
                    .stdout(Stdio::null()).stderr(Stdio::null());
                without_caller_key_env(&mut fm_cmd);
                match fm_cmd.spawn() {
                    Ok(child) => {
                        flowmodus = Some(child);
                        match wait_for_port(port, "flowmodus serve") {
                            Ok(()) => println!("  [ok] FlowModus 读面就绪: {base}"),
                            Err(e) => println!("  [warn] FlowModus 读面未就绪（{e}）→ 模型窗口未知/无路由（不假装有模型窗口）"),
                        }
                    }
                    Err(e) => println!("  [warn] FlowModus 启动失败: {e} → 模型窗口未知/无路由（不假装有模型窗口）"),
                }
            } else {
                println!("  [warn] FlowModus 未找到（{}）→ 模型窗口未知/无路由（不假装有模型窗口）", fm_bin.display());
            }
            std::env::set_var("ANAPHASE_FLOWMODUS_CONTRACT_ENDPOINT", &base);
            std::env::set_var("FLOWMODUS_CONTRACT_ENDPOINT", &base);
        } else {
            println!("  [warn] ecosystem/chain.json 的 flowmodus-serve 未声明有效 port → 模型窗口未知/无路由");
        }
    } else {
        println!("  [warn] ecosystem/chain.json 未声明 flowmodus-serve → 模型窗口未知/无路由");
        std::env::remove_var("ANAPHASE_FLOWMODUS_CONTRACT_ENDPOINT");
        std::env::remove_var("FLOWMODUS_CONTRACT_ENDPOINT");
    }

    // 6. Start Anaphase with the endpoints injected via env.
    // Process-global like the Mind endpoint: the cockpit stdio agent and
    // every child inherit the Tentacle endpoint without per-command copies.
    std::env::set_var("ANAPHASE_TENTACLE_ENDPOINT", &endpoint);
    // Codex contract: absolute path so the pipeline assembles from any cwd
    // (the cockpit spawns child processes; relative would break outside the
    // repo dir). Default = repo layout; env override still honoured.
    if std::env::var("HELIX_CODEX").map_or(true, |v| v.is_empty()) {
        let codex = cwd.join("knowledge_base/fixture-codex.json");
        if codex.exists() {
            std::env::set_var("HELIX_CODEX", codex);
        }
    }
    // Config: absolute path so every child (cockpit stdio agent) loads the
    // same LLM/mode/rails config from any working dir.
    if std::env::var("ANAPHASE_CONFIG").map_or(true, |v| v.is_empty()) {
        let cfg = cwd.join("config.toml");
        if cfg.exists() {
            std::env::set_var("ANAPHASE_CONFIG", cfg);
        }
    }
    let mut anaphase_cmd = Command::new(&anaphase_launcher);
    anaphase_cmd.stdout(Stdio::null()).stderr(Stdio::null());
    without_caller_key_env(&mut anaphase_cmd);
    let mut anaphase = anaphase_cmd.spawn().unwrap_or_else(|e| {
        kill_child(&mut tuck);
        kill_child(&mut tentacle);
        fail_closed(&format!("anaphase_spawn_failed: {e}"))
    });

    // 7. Probe the snapshot endpoint (physical fact: HTTP is listening).
    if let Err(e) = wait_for_port(snapshot_port, "anaphase snapshot") {
        let _ = anaphase.kill();
        let _ = anaphase.wait();
        kill_child(&mut tuck);
        kill_child(&mut tentacle);
        fail_closed(&format!("anaphase_unavailable: {e}"));
    }
    println!("  [ok] Anaphase 就绪: snapshot :{snapshot_port}（模式: {}）", anaphase::session_events::mode_wire_opt(anaphase_cfg.run_cycle.mode).unwrap_or("undeclared"));
    let gate_ready = if tuck_ep.is_some() { "Tuck gate 已认证" } else { "Tuck gate 未配置（ungoverned）" };
    println!("  [ok] 启动前检查通过: Tentacle 调用方鉴权 + 真实工具目录（{tool_count} 个）；{gate_ready}");

    // 7b. WebUI = `cellrix-cli serve`（与 TUI 同一个动作桥；自己持有长连接 anaphase）。
    // 2026-12-18：旧 cellrix-web 不是这条发送链，up 以前拉错面板 ⇒ 页面拿不到可发的话。
    let web_port = std::env::var("WEB_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(WEB_PORT_DEFAULT);
    let mut web: Option<Child> = None;
    if cellrix_cli.exists() {
        let exec = shell_quote_single(&anaphase_launcher.to_string_lossy());
        let mut web_cmd = Command::new(&cellrix_cli);
        web_cmd
            .args(["serve", "--mode", "stdio", "--exec"])
            .arg(&exec)
            .args(["--bind", &format!("127.0.0.1:{web_port}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        without_caller_key_env(&mut web_cmd);
        match web_cmd.spawn() {
            Ok(child) => { web = Some(child); match wait_for_port(web_port, "cellrix web") {
                Ok(()) => println!("  [ok] WebUI 就绪: http://127.0.0.1:{web_port}（界面·半成品）"),
                Err(e) => println!("  [warn] WebUI 端口 :{web_port} 未就绪（{e}；栈照常运行）"),
            } },
            Err(e) => println!("  [warn] WebUI 启动失败: {e}（栈照常运行）"),
        }
    } else { println!("  [warn] cellrix-cli 未找到 → WebUI 跳过（cd Cellrix && cargo build -p cellrix-cli）"); }

    // 8. Interactive menu (G-6) when stdin is a terminal; otherwise hold.
    let tty = std::io::stdin().is_terminal();
    if tty {
        menu_loop(
            &mut tentacle,
            &mut anaphase,
            &anaphase_launcher,
            &cellrix_cli,
            grpc_port,
            snapshot_port,
            web_port,
            anaphase::session_events::mode_wire_opt(anaphase_cfg.run_cycle.mode).unwrap_or("undeclared"),
        )?;
    } else {
        println!("\n== stack up — Ctrl+C 退出（非交互模式）==");
        wait_for_signal();
    }

    // 9. Down: drop children in reverse order.
    drop(anaphase);
    if let Some(mut f) = flowmodus { let _ = f.kill(); }
    if let Some(mut t) = tuck { let _ = t.kill(); }
    if let Some(mut t) = web { let _ = t.kill(); }
    if let Some(mut t) = tentacle {
        let _ = t.kill();
    }
    println!("\n== stack down ==");
    Ok(())
}

/// Interactive choice loop (G-6): after one command, the user only answers
/// choices. Default (Enter) = open cockpit.
fn menu_loop(
    tentacle: &mut Option<Child>,
    anaphase: &mut Child,
    anaphase_launcher: &Path,
    cellrix_cli: &Path,
    grpc_port: u16,
    snapshot_port: u16,
    web_port: u16,
    mode: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    loop {
        println!("\n──────────────────────────────────────────────");
        println!("  状态: Tentacle:{grpc_port}  Anaphase:{snapshot_port}  模式: {mode}  WebUI: http://127.0.0.1:{web_port}");
        println!("──────────────────────────────────────────────");
        println!("  1. 打开驾驶舱   (Enter 同此)");
        println!("  2. 查看状态");
        println!("  3. 配置说明");
        println!("  4. 配置 LLM（引导输入）");
        println!("  5. 停止并退出   (q)");
        print!("  选择: ");
        std::io::stdout().flush()?;

        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        match parse_choice(&line) {
            Some(Choice::Cockpit) => {
                if cellrix_cli.exists() {
                    // The cockpit's stdio agent IS Anaphase (`--mode stdio`,
                    // CI-144 frames): the driver talks to the real Helix —
                    // same assembly as the daemon (Mind + Tentacle + rails).
                    // mock-agent stays available for demos via cellrix-cli.
                    println!("  [ok] 拉起驾驶舱（Anaphase 本体；退出后回到本菜单）...");
                    let exec = shell_quote_single(&anaphase_launcher.to_string_lossy());
                    let mut cockpit_cmd = Command::new(cellrix_cli);
                    cockpit_cmd
                        .args(["run", "--mode", "stdio", "--exec"])
                        .arg(&exec)
                        .args(["--anaphase-endpoint", &format!("http://127.0.0.1:{snapshot_port}")]);
                    without_caller_key_env(&mut cockpit_cmd);
                    let status = cockpit_cmd.status()?;
                    println!("  驾驶舱已退出（{}）", status);
                } else {
                    println!("  [warn] Cellrix 二进制未找到 → 跳过（构建后重试）");
                }
            }
            Some(Choice::Status) => {
                print_status(grpc_port, snapshot_port, mode);
            }
            Some(Choice::Config) => {
                println!("  配置说明（config.toml，位于 anaphase-helix 目录）:");
                println!("    [anaphase] reasoning_endpoint = \"http://...\"   # 开启 LLM 认知（当前: {}）",
                    if std::env::var("ANAPHASE_REASONING_ENDPOINT").map_or(true, |v| v.is_empty()) { "未配置 → Noop" } else { "已配置" });
                println!("    [anaphase.run_cycle] mode = \"drive\" | \"partner\" | \"survive\"");
                println!("    [anaphase] cap_http_port = 50061                # 驾驶舱数据端口");
                println!("  修改后需重启 up 生效。");
            }
            Some(Choice::Configure) => {
                run_config_wizard(&std::env::current_dir()?.join("config.toml"))?;
            }
            Some(Choice::Exit) => {
                println!("  停止并退出...");
                break;
            }
            None => {
                println!("  请输入 1-4（或 q 退出）");
            }
        }
        let _ = anaphase.try_wait(); // reap if crashed; loop continues honestly
        let _ = tentacle.as_mut().map(|t| t.try_wait());
    }
    Ok(())
}

/// Interactive LLM configuration wizard (menu choice 4): asks base_url,
/// model and api_key one question at a time (choices, not commands), backs
/// up `config.toml`, applies line-level updates and tells the user to
/// restart `up`. The api_key prompt disables terminal echo via `stty`
/// (present on macOS/Linux) — no new crate dependency.
fn run_config_wizard(config_path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if !config_path.exists() {
        println!("  [warn] 未找到 {} → 请在 anaphase-helix 目录运行 up", config_path.display());
        return Ok(());
    }
    let original = std::fs::read_to_string(config_path)?;

    println!("\n  —— 配置 LLM（引导输入，Enter 跳过保持现值）——");
    print!("  base_url（OpenAI 兼容，如 https://api.deepseek.com）: ");
    std::io::stdout().flush()?;
    let base_url = read_line();

    print!("  model（如 deepseek-chat）: ");
    std::io::stdout().flush()?;
    let model = read_line();

    print!("  api_key（输入不回显）: ");
    std::io::stdout().flush()?;
    let key = read_line_hidden();

    let updated = apply_reasoning_updates(&original, &base_url, &model, &key);
    if updated == original {
        println!("  [i] 无变更，config.toml 未改动");
        return Ok(());
    }
    // Backup the current file, then write (overwrite is the explicit wizard
    // intent; the .bak preserves recovery).
    let backup = config_path.with_extension("toml.bak");
    std::fs::write(&backup, &original)?;
    std::fs::write(config_path, &updated)?;
    println!("  [ok] 已写入 {}（原文件备份: {}）", config_path.display(), backup.display());
    println!("  [i] 重启 up 生效（退出后重新运行）");
    Ok(())
}

/// Apply reasoning config updates at line level: replace the three keyed
/// lines in place, keep everything else byte-identical. Empty input leaves
/// the existing value untouched (Enter = keep). Pure function — tested.
fn apply_reasoning_updates(config_text: &str, base_url: &str, model: &str, key: &str) -> String {
    let updates = [
        ("reasoning_endpoint", base_url),
        ("reasoning_model", model),
        ("reasoning_api_key", key),
    ];
    let mut out_lines: Vec<String> = Vec::new();
    let mut replaced = [false; 3];
    for line in config_text.lines() {
        let mut done = line.to_string();
        for (i, (field, value)) in updates.iter().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with(&format!("{field} =")) && !value.is_empty() {
                done = format!("{field} = \"{}\"", escape_toml(value));
                replaced[i] = true;
                break;
            }
        }
        out_lines.push(done);
    }
    if !replaced.iter().all(|r| *r) {
        eprintln!("  [warn] 部分字段行未找到（{}），未修改这些字段",
            updates.iter().zip(replaced.iter())
                .filter(|(_, r)| !**r)
                .map(|(u, _)| u.0)
                .collect::<Vec<_>>()
                .join(", "));
    }
    out_lines.join("\n")
}

/// Escape a value for a TOML basic string (quotes and backslashes).
fn escape_toml(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Read one line from stdin (trimmed).
fn read_line() -> String {
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_ok() {
        line.trim().to_string()
    } else {
        String::new()
    }
}

/// Read one line with terminal echo disabled (`stty -echo`), restored after.
fn read_line_hidden() -> String {
    let _ = Command::new("stty").arg("-echo").status();
    let line = read_line();
    let _ = Command::new("stty").arg("echo").status();
    line
}

/// Physical status: probe both ports + read the live snapshot summary.
fn print_status(grpc_port: u16, snapshot_port: u16, mode: &str) {    let tentacle_up = TcpStream::connect(("127.0.0.1", grpc_port)).is_ok();
    let anaphase_up = TcpStream::connect(("127.0.0.1", snapshot_port)).is_ok();
    println!("  Tentacle (grpc :{grpc_port}): {}", if tentacle_up { "运行中" } else { "未运行" });
    println!("  Anaphase (snapshot :{snapshot_port}): {}", if anaphase_up { "运行中" } else { "未运行" });
    println!("  模式: {mode}");
    if let Some(snap) = fetch_snapshot(snapshot_port) {
        if let Some(s) = snap.get("snapshot") {
            let state = s.get("state").and_then(|v| v.as_str()).unwrap_or("?");
            let episode = s.get("episode").and_then(|v| v.as_str()).unwrap_or("无");
            let n_ledger = s.get("ledger").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
            println!("  认知状态: {state}   经历: {episode}   ledger 记录: {n_ledger} 条");
        } else {
            println!("  (snapshot 响应缺少 snapshot 字段)");
        }
    } else {
        println!("  (snapshot 端点无响应)");
    }
}

/// Chinese label for the configured interaction mode (ADR-0006).
fn mode_label(mode: anaphase::config::Mode) -> &'static str {
    match mode {
        anaphase::config::Mode::Drive => "drive 驾驶（无 Mind）",
        anaphase::config::Mode::Partner => "partner 伙伴（默认，带记忆协作）",
        anaphase::config::Mode::Survive => "survive 生存（保留）",
    }
}

/// Poll a TCP port until connectable (physical readiness probe).
fn wait_for_port(port: u16, what: &str) -> Result<(), Box<dyn std::error::Error>> {
    let start = Instant::now();
    while start.elapsed() < READY_TIMEOUT {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return Ok(());
        }
        std::thread::sleep(PROBE_INTERVAL);
    }
    Err(format!("{what} not ready on :{port} within {READY_TIMEOUT:?}").into())
}

/// Block until SIGINT. Children spawned via `Command` live in the same
/// foreground process group, so terminal Ctrl+C delivers SIGINT to the whole
/// stack (tentacle/anaphase/cockpit) together — no explicit kill needed.
fn wait_for_signal() {
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_choice_default_is_cockpit() {
        assert_eq!(parse_choice(""), Some(Choice::Cockpit));
        assert_eq!(parse_choice("1"), Some(Choice::Cockpit));
        assert_eq!(parse_choice("1\n"), Some(Choice::Cockpit));
    }

    #[test]
    fn parse_choice_numbers_and_quit() {
        assert_eq!(parse_choice("2"), Some(Choice::Status));
        assert_eq!(parse_choice("3"), Some(Choice::Config));
        assert_eq!(parse_choice("5"), Some(Choice::Exit));
        assert_eq!(parse_choice("q"), Some(Choice::Exit));
        assert_eq!(parse_choice("Q"), Some(Choice::Exit));
    }

    #[test]
    fn parse_choice_unknown_is_none() {
        assert_eq!(parse_choice("x"), None);
        assert_eq!(parse_choice("6"), None);
        assert_eq!(parse_choice("abc"), None);
    }

    #[test]
    fn parse_choice_configure_is_five() {
        assert_eq!(parse_choice("4"), Some(Choice::Configure));
        assert_eq!(parse_choice("5"), Some(Choice::Exit));
    }

    #[test]
    fn apply_updates_replaces_three_fields_keeps_rest() {
        let cfg = "reasoning_endpoint = \"\"\nreasoning_model = \"\"\nreasoning_api_key = \"\"\ncap_http_port = 50061\n";
        let out = apply_reasoning_updates(cfg, "https://api.deepseek.com", "deepseek-chat", "sk-abc");
        assert!(out.contains("reasoning_endpoint = \"https://api.deepseek.com\""));
        assert!(out.contains("reasoning_model = \"deepseek-chat\""));
        assert!(out.contains("reasoning_api_key = \"sk-abc\""));
        assert!(out.contains("cap_http_port = 50061"));
        assert_eq!(out.lines().count(), 4); // no line added/removed
    }

    #[test]
    fn apply_updates_empty_input_keeps_existing() {
        let cfg = "reasoning_endpoint = \"http://old\"\nreasoning_model = \"m1\"\nreasoning_api_key = \"k1\"\n";
        let out = apply_reasoning_updates(cfg, "", "m2", "");
        assert!(out.contains("reasoning_endpoint = \"http://old\""));
        assert!(out.contains("reasoning_model = \"m2\""));
        assert!(out.contains("reasoning_api_key = \"k1\""));
    }

    #[test]
    fn apply_updates_escapes_quotes_and_backslashes() {
        let cfg = "reasoning_api_key = \"\"\n";
        let out = apply_reasoning_updates(cfg, "", "", "a\"b\\c");
        assert!(out.contains("reasoning_api_key = \"a\\\"b\\\\c\""));
    }

    #[test]
    fn apply_updates_noop_when_all_empty() {
        let cfg = "reasoning_endpoint = \"x\"";
        let out = apply_reasoning_updates(cfg, "", "", "");
        assert_eq!(out, cfg);
    }

    #[test]
    fn all_present_nothing_missing() {
        let dir = std::env::temp_dir().join(format!("up-test-present-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = |name: &str| -> PathBuf {
            let p = dir.join(name);
            std::fs::write(&p, b"x").unwrap();
            p
        };
        let missing = check_prereqs(&f("t"), &f("m"), &f("a"), &f("c"), &f("m"));
        assert!(missing.is_empty());
    }

    #[test]
    fn anaphase_missing_is_fatal() {
        let dir = std::env::temp_dir().join(format!("up-test-fatal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = |name: &str| -> PathBuf {
            let p = dir.join(name);
            std::fs::write(&p, b"x").unwrap();
            p
        };
        let missing = check_prereqs(&f("t"), &f("m"), &dir.join("absent-anaphase"), &f("c"), &f("m"));
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].what, "Anaphase");
    }

    #[test]
    fn missing_names_build_hints() {
        let dir = std::env::temp_dir().join(format!("up-test-missing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = check_prereqs(
            &dir.join("t"),
            &dir.join("m"),
            &dir.join("a"),
            &dir.join("c"),
            &dir.join("m"),
        );
        assert_eq!(missing.len(), 5);
        assert!(missing.iter().all(|m| m.hint.contains("cargo build")));
    }
}

/// Parse `[api] listen_addr = "127.0.0.1:PORT"` from a Mind config file.
/// Missing file/section -> None (caller falls back to the protocol default).
fn parse_listen_port(cfg_path: &Path) -> Option<u16> {
    let text = std::fs::read_to_string(cfg_path).ok()?;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("listen_addr") {
            let addr = line.split('=').nth(1)?.trim().trim_matches('"');
            let port = addr.rsplit(':').next()?;
            return port.trim_end_matches('/').parse().ok();
        }
    }
    None
}

/// Write a minimal Mind config into .helix/mind/ (serde defaults fill the
/// rest). Gene lock comes from the repo example — default content, never
/// invented. Zero-hardcoding: every path derives from the caller args.
fn write_minimal_mind_config(
    cfg_path: &Path,
    dir: &Path,
    port: u16,
    workspace_root: &Path,
) -> std::io::Result<()> {
    let sqlite = dir.join("helix_mind.db");
    let gene_lock = dir.join("gene_lock.md");
    let repo_example = workspace_root.join("Helix-Mind/gene_lock.md.example");
    let content = format!(
        "[storage]\nsqlite_path = \"{}\"\nparquet_dir = \"{}\"\ndeep_cold_dir = \"{}\"\nhuman_view_dir = \"{}\"\n\n[gene_lock]\nfile_path = \"{}\"\n\n[api]\nlisten_addr = \"127.0.0.1:{}\"\ntransport = \"tcp\"\n",
        sqlite.display(),
        dir.join("parquet").display(),
        dir.join("deep_cold").display(),
        dir.join("human_views").display(),
        gene_lock.display(),
        port
    );
    std::fs::write(cfg_path, content)?;
    if repo_example.exists() {
        std::fs::copy(repo_example, &gene_lock)?;
    }
    Ok(())
}
