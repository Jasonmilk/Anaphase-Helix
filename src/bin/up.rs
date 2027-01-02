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
//!   HELIX_TENTACLE_OPERATOR=/path/to/tentacle-operator cargo run --bin up

use anaphase::adapters::security_gate::{gate_url, HttpSecurityGate, DEFAULT_GATE_TIMEOUT, GATE_TOKEN_ENV};
use anaphase::adapters::tentacle::{GrpcTentacleAdapter, TentacleCallerCredential, CALLER_KEY_ENV, CALLER_KEY_FILE_ENV};
use anaphase::runtime::approval::{operator_command, OPERATOR_COMMAND_ENV, SECURITY_STATE_DIR_ENV};
use anaphase::security::{GateCheck, GateVerdict, SecurityGate};
use sha2::{Digest, Sha256};
use std::io::{IsTerminal, Read, Write};
use std::net::TcpStream;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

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
/// Subdirectory under the up state dir holding Tentacle's persistent security
/// state (approval ledger, freeze, operator socket). Never deleted by `up`.
const TENTACLE_SECURITY_STATE_SUBDIR: &str = "security-state";
/// Optional operator-provided Critical policy path, passed through verbatim.
const CRITICAL_POLICY_ENV: &str = "HELIX_CRITICAL_POLICY";
/// Optional explicit `tentacle-operator` binary path; when absent, `up`
/// resolves the sibling of `tentacle_bin`.
const TENTACLE_OPERATOR_ENV: &str = "HELIX_TENTACLE_OPERATOR";
const CALLER_KEYS_TABLE_FILE: &str = "tentacle-caller-keys.json";
const CALLER_KEY_SCOPES: [&str; 2] = ["manifest:read", "execute"];
const EPHEMERAL_CALLER_KEY_ID: &str = "anaphase-up";
const ANAPHASE_CREDENTIAL_FILE: &str = "anaphase-caller-credential";
const ANAPHASE_LAUNCHER_FILE: &str = "anaphase-launcher.sh";
/// Orderly-shutdown poll cadence and force-kill grace for dependency children.
const SHUTDOWN_POLL: Duration = Duration::from_millis(100);
const DEPENDENCY_STOP_WAIT: Duration = Duration::from_secs(5);
/// Signals captured by `up` (Unix numbers; 0 = none).
const SIGINT_NUM: i32 = 2;
const SIGTERM_NUM: i32 = 15;
static SIGNAL_RECEIVED: AtomicI32 = AtomicI32::new(0);

/// A missing component with a concrete build hint (G-5 prereq guide).
struct Missing {
    what: &'static str,
    hint: &'static str,
}

/// Probe the component binaries; returns what is missing and how to build it.
/// Pure function — every path is a physical fact, no guessing.
fn check_prereqs(tentacle: &Path, mind: &Path, anaphase: &Path, cellrix_cli: &Path, mock_agent: &Path) -> Vec<Missing> {
    let mut missing = Vec::new();
    if !tentacle.exists() {
        missing.push(Missing { what: "Tentacle", hint: "cd helix-tentacle && cargo build" });
    }
    if !mind.exists() {
        missing.push(Missing { what: "Mind", hint: "cd Helix-Mind && cargo build -p helix-mind-cli" });
    }
    if !anaphase.exists() {
        missing.push(Missing { what: "Anaphase", hint: "cargo build   (in anaphase-helix)" });
    }
    if !cellrix_cli.exists() {
        missing.push(Missing { what: "Cellrix cli", hint: "cd Cellrix && cargo build -p cellrix-cli" });
    }
    if !mock_agent.exists() {
        missing.push(Missing { what: "mock-agent", hint: "cd Cellrix && cargo build -p mock-agent" });
    }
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
    let _ = write!(stream, "GET /v1/agent/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    let mut buf = String::new();
    stream.read_to_string(&mut buf).ok()?;
    let body = buf.split("\r\n\r\n").nth(1).unwrap_or(&buf);
    serde_json::from_str(body).ok()
}

/// Read one component declaration from `ecosystem/chain.json` (the wiring
/// single source; `HELIX_CHAIN_FILE` overrides the path for tests/ops).
fn chain_component(cwd: &Path, name: &str) -> Option<serde_json::Value> {
    let path = std::env::var("HELIX_CHAIN_FILE")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.join("ecosystem/chain.json"));
    let text = std::fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.get("components")?.as_array()?.iter().find(|c| c.get("name").and_then(|n| n.as_str()) == Some(name)).cloned()
}

#[derive(Clone)]
struct FlowModusSpec {
    port: u16,
    health_path: String,
    base: String,
    dir: PathBuf,
    bin: PathBuf,
}

/// Resolve the optional `flowmodus-serve` read surface from
/// ecosystem/chain.json (single source for port/health; env overrides binary
/// location only). Returns None when the chain does not declare it.
fn flowmodus_spec(cwd: &Path, workspace_root: &Path) -> Option<FlowModusSpec> {
    let fm = chain_component(cwd, "flowmodus-serve")?;
    let port = fm.get("port")?.as_u64().and_then(|p| u16::try_from(p).ok())?;
    let health_path = fm
        .get("health_path")
        .and_then(|v| v.as_str())
        .unwrap_or("/api/status")
        .to_string();
    let dir = std::env::var("FLOWMODUS_DIR")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("FlowModus/flowmodus-rs"));
    let bin = std::env::var("FLOWMODUS_BIN")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.join("target/debug/flowmodus"));
    Some(FlowModusSpec {
        port,
        health_path,
        base: format!("http://127.0.0.1:{port}"),
        dir,
        bin,
    })
}

/// Start a temporary FlowModus read surface only to satisfy tuck-binding
/// contract preflight when it is not already reachable. Returns the child to
/// keep (None if it was already up); callers must kill/cleanup on later
/// failure. No upstream/model call happens here.
fn start_flowmodus_for_preflight(spec: &FlowModusSpec) -> Result<Option<Child>, String> {
    if http_probe_ok(spec.port, &spec.health_path) {
        return Ok(None);
    }
    if !spec.bin.exists() || !spec.dir.exists() {
        return Err(format!(
            "flowmodus_unavailable: 无法启动 FlowModus 读面（{}）以完成 tuck 绑定对账",
            spec.bin.display()
        ));
    }
    let mut cmd = Command::new(&spec.bin);
    cmd.args(["serve", "--port", &spec.port.to_string()])
        .current_dir(&spec.dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    without_caller_key_env(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("flowmodus_unreachable: spawn flowmodus serve: {e}"))?;
    if let Err(e) = wait_for_port(spec.port, "flowmodus serve") {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("flowmodus_unreachable: {e}"));
    }
    Ok(Some(child))
}

/// Physical readiness probe for an HTTP endpoint on loopback (small GET, no
/// new dependency): true only when the port answers with a 2xx status line.
fn http_probe_ok(port: u16, path: &str) -> bool {
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = write!(stream, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    let mut buf = String::new();
    let _ = stream.read_to_string(&mut buf);
    buf.lines().next().is_some_and(|l| l.contains(" 2"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallerKeyOrigin {
    OperatorEnv,
    OperatorFile,
    Ephemeral,
}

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

/// Install SIGTERM/SIGINT capture with a direct async-signal-safe handler
/// (only stores the signal number in an AtomicI32; menu/hold loops poll it).
#[cfg(unix)]
extern "C" fn record_up_signal(sig: i32) {
    SIGNAL_RECEIVED.store(sig, Ordering::SeqCst);
}

#[cfg(unix)]
fn install_signal_capture() {
    anaphase::shutdown::unblock_shutdown_signals();
    extern "C" {
        fn signal(sig: i32, handler: usize) -> usize;
    }
    unsafe {
        signal(SIGTERM_NUM, record_up_signal as *const () as usize);
        signal(SIGINT_NUM, record_up_signal as *const () as usize);
    }
}

#[cfg(not(unix))]
fn install_signal_capture() {}

fn signal_received() -> Option<&'static str> {
    match SIGNAL_RECEIVED.load(Ordering::SeqCst) {
        SIGTERM_NUM => Some("SIGTERM"),
        SIGINT_NUM => Some("SIGINT"),
        _ => None,
    }
}

#[cfg(unix)]
fn send_signal_to(pid: i32, sig: i32) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    unsafe { kill(pid, sig) == 0 }
}

#[cfg(not(unix))]
fn send_signal_to(_pid: i32, _sig: i32) -> bool {
    false
}

fn anaphase_wait_window() -> Duration {
    let anaphase_grace = std::env::var(anaphase::shutdown::GRACE_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(anaphase::shutdown::DEFAULT_GRACE_SECS);
    Duration::from_secs(anaphase_grace.saturating_add(5))
}

/// Stop one child with SIGTERM, poll until exit, and only SIGKILL after the
/// finite wait. Returns false when force-kill was required.
fn stop_child_gracefully(slot: &mut Option<Child>, name: &str, wait: Duration) -> bool {
    let Some(child) = slot.as_mut() else {
        println!("[shutdown] {name}: not running");
        return true;
    };
    if let Ok(Some(status)) = child.try_wait() {
        println!("[shutdown] {name} stopped (already exited: {status})");
        *slot = None;
        return true;
    }
    #[cfg(unix)]
    let _ = send_signal_to(child.id() as i32, SIGTERM_NUM);
    #[cfg(not(unix))]
    let _ = child.kill();
    let deadline = Instant::now() + wait;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            println!("[shutdown] {name} stopped (graceful: {status})");
            *slot = None;
            return true;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(SHUTDOWN_POLL);
    }
    eprintln!("[shutdown] timeout: {name} did not exit within {}s — forcing SIGKILL", wait.as_secs());
    let _ = child.kill();
    let _ = child.wait();
    *slot = None;
    false
}

/// Send SIGTERM to the main Anaphase daemon and wait for its own graceful
/// drain (HTTP server drains in-flight requests/SSE within its grace window).
/// Returns (exited_without_force, exit_code).
fn stop_anaphase_gracefully(child: &mut Child, wait: Duration) -> (bool, Option<i32>) {
    if let Ok(Some(status)) = child.try_wait() {
        println!("[shutdown] Anaphase stopped (already exited: {status})");
        return (true, status.code());
    }
    #[cfg(unix)]
    let _ = send_signal_to(child.id() as i32, SIGTERM_NUM);
    #[cfg(not(unix))]
    let _ = child.kill();
    let deadline = Instant::now() + wait;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            match status.code() {
                Some(0) => println!("[shutdown] Anaphase stopped (graceful: {status})"),
                Some(code) if code == anaphase::shutdown::TIMEOUT_EXIT_CODE => {
                    eprintln!(
                        "[shutdown] Anaphase drain timeout (exit code {}) — named timeout; stopping dependencies next",
                        anaphase::shutdown::TIMEOUT_EXIT_CODE
                    );
                }
                Some(code) => {
                    eprintln!("[shutdown] Anaphase stopped (nonzero exit code {code}: {status}) — propagating exit code {code}");
                }
                None => {
                    eprintln!(
                        "[shutdown] Anaphase stopped (terminated by signal: {status}) — propagating exit code {}",
                        anaphase::shutdown::TIMEOUT_EXIT_CODE
                    );
                }
            }
            return (true, status.code());
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(SHUTDOWN_POLL);
    }
    eprintln!("[shutdown] timeout: Anaphase did not exit within {}s — forcing SIGKILL", wait.as_secs());
    let _ = child.kill();
    let _ = child.wait();
    (false, None)
}

#[cfg(unix)]
fn process_group_alive(pgid: u32) -> bool {
    send_signal_to(-(pgid as i32), 0)
}

/// Stop Cellrix WebUI (its own process group) and wait for its `--exec` stdio
/// Anaphase child to exit after stdin closes; force-kill only on timeout.
/// Returns `(clean, confirmed_stopped)`: `clean` is false when grace timed out
/// or SIGKILL was needed (exit-code accounting); `confirmed_stopped` is true
/// only after the whole process group is observed gone (gates artifact cleanup).
fn stop_cellrix_group(slot: &mut Option<Child>, wait: Duration) -> (bool, bool) {
    let Some(pgid) = slot.as_ref().map(|c| c.id()) else {
        println!("[shutdown] Cellrix: not running");
        return (true, true);
    };
    let mut one = slot.take();
    /* The WebUI owns its own process group (`web_cmd.process_group(0)`).
     * Signal the whole group, not only the `cellrix-cli serve` leader:
     * `--exec` children (live-agent, Anaphase stdio) are group members and
     * live-agent deliberately stays alive on stdin EOF, so leader-only
     * SIGTERM used to force a SIGKILL five seconds later (exit 4). */
    #[cfg(unix)]
    let _ = send_signal_to(-(pgid as i32), SIGTERM_NUM);
    #[cfg(not(unix))]
    if let Some(child) = one.as_mut() {
        let _ = child.kill();
    }
    let deadline = Instant::now() + wait;
    let mut main_exited = false;
    loop {
        if !main_exited {
            if let Ok(Some(status)) = one.as_mut().expect("cellrix child slot").try_wait() {
                println!("[shutdown] Cellrix stopped (graceful: {status})");
                main_exited = true;
            }
        }
        #[cfg(unix)]
        let group_alive = process_group_alive(pgid);
        #[cfg(not(unix))]
        let group_alive = !main_exited;
        if main_exited && !group_alive {
            return (true, true);
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(SHUTDOWN_POLL);
    }
    if !main_exited {
        eprintln!("[shutdown] timeout: Cellrix did not exit within {}s — forcing SIGKILL", wait.as_secs());
        if let Some(child) = one.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    } else {
        eprintln!("[shutdown] timeout: Cellrix descendants did not exit within {}s — forcing SIGKILL to group {pgid}", wait.as_secs());
    }
    #[cfg(unix)]
    {
        let _ = send_signal_to(-(pgid as i32), 9);
        let confirm_deadline = Instant::now() + Duration::from_secs(5);
        while process_group_alive(pgid) && Instant::now() < confirm_deadline {
            std::thread::sleep(SHUTDOWN_POLL);
        }
        if process_group_alive(pgid) {
            eprintln!("[shutdown] error: Cellrix process group {pgid} still alive after SIGKILL — descendants NOT confirmed stopped");
            return (false, false);
        }
        eprintln!("[shutdown] Cellrix process group {pgid} confirmed gone after SIGKILL");
    }
    (false, true)
}

/// Anaphase's own exit code must be propagated: 0 stays success, 3 stays the
/// named timeout, any other nonzero (e.g. drain server error 1) must not be
/// flattened to 0. A signal death / forced kill maps to the named timeout 3.
fn anaphase_exit_code(own_exit: bool, code: Option<i32>) -> i32 {
    if !own_exit {
        return anaphase::shutdown::TIMEOUT_EXIT_CODE;
    }
    match code {
        Some(0) => 0,
        Some(c) => c,
        None => anaphase::shutdown::TIMEOUT_EXIT_CODE,
    }
}

fn cleanup_caller_artifacts(state_dir: &Path) -> Result<(), String> {
    let mut failed = Vec::new();
    for name in [ANAPHASE_CREDENTIAL_FILE, ANAPHASE_LAUNCHER_FILE] {
        let path = state_dir.join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => failed.push(format!("{name}: {e}")),
        }
    }
    if failed.is_empty() {
        println!("[shutdown] cleared caller credential and launcher");
        Ok(())
    } else {
        Err(failed.join("; "))
    }
}

/// Ordered shutdown shared by signal, menu exit and EOF: Anaphase drains
/// first, then Cellrix/Mind/FlowModus/Tuck/Tentacle, and only after every
/// descendant is gone are the protected credential + launcher deleted.
fn shutdown_stack(
    signal: Option<&str>,
    state_dir: &Path,
    anaphase: &mut Child,
    web: &mut Option<Child>,
    mind: &mut Option<Child>,
    flowmodus: &mut Option<Child>,
    tuck: &mut Option<Child>,
    tentacle: &mut Option<Child>,
) -> i32 {
    println!("[shutdown] begin signal={}", signal.unwrap_or("menu-exit"));
    let (own_exit, code) = stop_anaphase_gracefully(anaphase, anaphase_wait_window());
    let mut exit_code = anaphase_exit_code(own_exit, code);
    let mut deps_ok = true;
    let (cellrix_clean, cellrix_stopped) = stop_cellrix_group(web, DEPENDENCY_STOP_WAIT);
    deps_ok &= cellrix_clean;
    let all_stopped = cellrix_stopped;
    deps_ok &= stop_child_gracefully(mind, "Mind", DEPENDENCY_STOP_WAIT);
    deps_ok &= stop_child_gracefully(flowmodus, "FlowModus", DEPENDENCY_STOP_WAIT);
    deps_ok &= stop_child_gracefully(tuck, "Tuck", DEPENDENCY_STOP_WAIT);
    deps_ok &= stop_child_gracefully(tentacle, "Tentacle", DEPENDENCY_STOP_WAIT);
    if !deps_ok && exit_code == 0 {
        exit_code = 4;
    }
    if all_stopped {
        if let Err(e) = cleanup_caller_artifacts(state_dir) {
            eprintln!("[shutdown] cleanup_failed: {e}");
            if exit_code == 0 {
                exit_code = 5;
            }
        }
        println!("[shutdown] all descendants stopped");
    } else {
        eprintln!("[shutdown] cleanup skipped: descendants not confirmed stopped");
    }
    exit_code
}

fn kill_child(slot: &mut Option<Child>) {
    if let Some(mut child) = slot.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn resolve_up_state_dir() -> Result<PathBuf, String> {
    match std::env::var_os(UP_STATE_DIR_ENV) {
        Some(v) if v.is_empty() => Err(format!("up_state_dir_invalid: {UP_STATE_DIR_ENV} is empty")),
        Some(v) => Ok(PathBuf::from(v)),
        None => std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join(".helix/up"))
            .ok_or_else(|| format!("up_state_dir_unresolved: set {UP_STATE_DIR_ENV} (HOME is not set)")),
    }
}

/// Create (or validate) a 0700 directory; existing looser permissions are
/// refused rather than silently repaired, so the caller cannot claim a
/// protected state location when it is not.
fn ensure_protected_dir(dir: &Path) -> Result<(), String> {
    if dir.exists() {
        let meta = std::fs::symlink_metadata(dir).map_err(|e| format!("up_state_dir_unreadable: {}: {e}", dir.display()))?;
        if !meta.file_type().is_dir() {
            return Err(format!("up_state_dir_invalid: {} is not a directory", dir.display()));
        }
        #[cfg(unix)]
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(format!("up_state_dir_insecure_permissions: {} must not be group/other accessible", dir.display()));
        }
    } else {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(dir).map_err(|e| format!("up_state_dir_unwritable: {}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            let meta = std::fs::metadata(dir).map_err(|e| format!("up_state_dir_unreadable: {}: {e}", dir.display()))?;
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(format!("up_state_dir_insecure_permissions: {} must not be group/other accessible", dir.display()));
            }
        }
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Tentacle binds `<security-state-dir>/operator.sock`; macOS `sun_path` is
/// 104 bytes including NUL. Fail closed with an actionable message instead of
/// starting a half-ready stack whose operator socket cannot bind.
fn check_operator_socket_path_budget(security_state_dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let socket = security_state_dir.join("operator.sock");
        let len = socket.as_os_str().as_bytes().len();
        if len >= 104 {
            return Err(format!("tentacle_security_state_socket_path_too_long: {} bytes (max 103): use a shorter {UP_STATE_DIR_ENV}", len));
        }
    }
    Ok(())
}

/// Resolve the real operator binary before any stack starts. Explicit
/// `HELIX_TENTACLE_OPERATOR` wins; otherwise use the sibling of the resolved
/// Tentacle binary. The returned path is absolute and verified executable, so
/// the printed command is directly copyable from any shell/PATH.
fn resolve_tentacle_operator_bin(tentacle_bin: &Path) -> Result<PathBuf, String> {
    let candidate = match std::env::var_os(TENTACLE_OPERATOR_ENV).filter(|value| !value.is_empty()) {
        Some(value) => PathBuf::from(value),
        None => {
            let parent = tentacle_bin.parent().filter(|p| !p.as_os_str().is_empty()).ok_or_else(|| {
                format!("tentacle_operator_missing: cannot derive sibling of {}", tentacle_bin.display())
            })?;
            parent.join("tentacle-operator")
        }
    };
    let absolute = if candidate.is_absolute() {
        candidate
    } else {
        std::env::current_dir()
            .map_err(|e| format!("tentacle_operator_path_unresolved: {}: {e}", candidate.display()))?
            .join(candidate)
    };
    let metadata = std::fs::metadata(&absolute)
        .map_err(|e| format!("tentacle_operator_missing: {}: {e}", absolute.display()))?;
    if !metadata.is_file() {
        return Err(format!("tentacle_operator_not_executable: {} is not a regular file", absolute.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(format!("tentacle_operator_not_executable: {}", absolute.display()));
        }
    }
    Ok(absolute)
}

/// Create the persistent 0700 security state directory under the up state dir
/// and derive the copyable operator command from the same single source used
/// by Anaphase pending payloads.
fn prepare_tentacle_security_state_dir(state_dir: &Path, tentacle_bin: &Path) -> Result<(PathBuf, String), String> {
    let dir = state_dir.join(TENTACLE_SECURITY_STATE_SUBDIR);
    check_operator_socket_path_budget(&dir)?;
    let operator_bin = resolve_tentacle_operator_bin(tentacle_bin)?;
    ensure_protected_dir(&dir)?;
    let command = operator_command(&operator_bin.to_string_lossy(), Some(&dir.to_string_lossy()));
    Ok((dir, command))
}

fn critical_policy_from_value(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.filter(|value| !value.is_empty()).map(PathBuf::from)
}

fn critical_policy_from_env() -> Option<PathBuf> {
    critical_policy_from_value(std::env::var_os(CRITICAL_POLICY_ENV))
}

fn append_critical_policy_arg(cmd: &mut Command, policy: Option<&Path>) {
    if let Some(policy) = policy {
        cmd.arg("--critical-policy").arg(policy);
    }
}

fn generate_ephemeral_caller_key() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|e| format!("tentacle_caller_key_generation_failed: {e}"))?;
    Ok(format!("{EPHEMERAL_CALLER_KEY_ID}.{}", sha256_hex(&bytes)))
}

fn read_operator_caller_key(direct_present: bool, file_present: bool) -> Result<(String, CallerKeyOrigin), String> {
    if direct_present {
        let raw = std::env::var(CALLER_KEY_ENV).map_err(|_| format!("tentacle_caller_key_invalid: {CALLER_KEY_ENV} is not valid UTF-8"))?;
        return Ok((raw, CallerKeyOrigin::OperatorEnv));
    }
    if !file_present {
        return Err("tentacle_caller_key_missing: no caller key source".to_string());
    }
    let path =
        std::env::var(CALLER_KEY_FILE_ENV).map_err(|_| format!("tentacle_caller_key_invalid: {CALLER_KEY_FILE_ENV} is not valid UTF-8"))?;
    let path = path.trim();
    let text = std::fs::read_to_string(path).map_err(|e| format!("tentacle_caller_key_file_unreadable: {path}: {e}"))?;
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
    let mut file = options.open(path).map_err(|e| format!("{label}_unwritable: {}: {e}", path.display()))?;
    file.write_all(content).map_err(|e| format!("{label}_write_failed: {}: {e}", path.display()))?;
    drop(file);
    #[cfg(unix)]
    {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
            .map_err(|e| format!("{label}_chmod_failed: {}: {e}", path.display()))?;
        let meta = std::fs::metadata(path).map_err(|e| format!("{label}_unreadable: {}: {e}", path.display()))?;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(format!("{label}_insecure_permissions: {} must not be group/other accessible", path.display()));
        }
    }
    Ok(())
}

fn write_caller_keys_table(state_dir: &Path, raw_credential: &str) -> Result<PathBuf, String> {
    let (key_id, secret) =
        raw_credential.split_once('.').ok_or_else(|| "tentacle_caller_key_invalid: expected <key_id>.<secret>".to_string())?;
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
    let text = serde_json::to_string_pretty(&body).map_err(|e| format!("tentacle_caller_keys_table_serialize_failed: {e}"))?;
    write_protected_file(&path, text.as_bytes(), 0o600, "tentacle_caller_keys_table")?;
    Ok(path)
}

fn shell_quote_single(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Live-agent binary for the default Foundation WebUI; default is the sibling
/// workspace build output. Required by default since R4-A (ADR-0062); only an
/// explicit `ANAPHASE_RUNTIME=legacy` opt-in skips it.
const LIVE_AGENT_ENV: &str = "HELIX_LIVE_AGENT";

fn foundation_web_enabled() -> Result<bool, String> {
    match anaphase::foundation_entry::validate_runtime_mode() {
        Ok(anaphase::foundation_entry::RuntimeKind::Foundation) => Ok(true),
        Ok(anaphase::foundation_entry::RuntimeKind::Legacy) => Ok(false),
        Err(e) => Err(format!("up_runtime_invalid: {e}")),
    }
}

fn resolve_live_agent_bin(workspace_root: &Path) -> PathBuf {
    std::env::var(LIVE_AGENT_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("Cellrix/target/debug/live-agent"))
}

fn validate_live_agent_bin(path: &Path) -> Result<(), String> {
    let hint = "cd Cellrix && cargo build -p live-agent";
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!(
                "live_agent_missing: {} 不存在；默认 Foundation WebUI 需要真实 live-agent，请先运行 `{hint}`（或设 {LIVE_AGENT_ENV}；仅显式 ANAPHASE_RUNTIME=legacy 才可跳过）",
                path.display()
            ));
        }
        Err(e) => return Err(format!("live_agent_unreadable: {}: {e}", path.display())),
    };
    if !meta.is_file() {
        return Err(format!("live_agent_not_file: {} 不是可执行文件；请运行 `{hint}`", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(format!(
                "live_agent_not_executable: {} 没有执行权限；请运行 `{hint}` 或 chmod +x",
                path.display()
            ));
        }
    }
    Ok(())
}

fn live_agent_exec_command(live_agent: &Path, endpoint: &str) -> String {
    format!(
        "{} --mode stdio {}",
        shell_quote_single(&live_agent.to_string_lossy()),
        shell_quote_single(endpoint)
    )
}

/// ADR-0059/SD-09: `up` explicitly starts only the main Anaphase process in
/// loopback local-dev unauthenticated mode. The env vars are attached only to
/// the main Anaphase command (never exported process-globally), so unrelated
/// children (Tentacle/Tuck/Mind/FlowModus/Cellrix/stdio) never inherit them.
fn apply_cap_http_local_dev_env(cmd: &mut Command, resolved: &anaphase::http_auth::ResolvedCapHttp) {
    cmd.env(anaphase::http_auth::ENV_CAP_HTTP_BIND, resolved.bind.ip().to_string());
    cmd.env(anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED, "1");
}

fn write_anaphase_launcher(state_dir: &Path, raw_credential: &str, anaphase_bin: &Path) -> Result<PathBuf, String> {
    ensure_protected_dir(state_dir)?;
    let credential_path = state_dir.join(ANAPHASE_CREDENTIAL_FILE);
    write_protected_file(&credential_path, format!("{raw_credential}\n").as_bytes(), 0o600, "anaphase_caller_credential")?;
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
fn provision_tentacle_caller_auth(state_dir: &Path) -> Result<CallerAuthProvision, String> {
    let direct_present = std::env::var_os(CALLER_KEY_ENV).is_some();
    let file_present = std::env::var_os(CALLER_KEY_FILE_ENV).is_some();
    let (raw, origin) = if direct_present || file_present {
        TentacleCallerCredential::from_env().map_err(|e| format!("tentacle_caller_key_fail_closed: {e}"))?;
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

fn probe_tool_catalog(runtime: &tokio::runtime::Runtime, endpoint: &str, raw_credential: &str) -> Result<Vec<String>, String> {
    runtime.block_on(async {
        let credential = TentacleCallerCredential::from_value(raw_credential)?;
        let mut adapter = GrpcTentacleAdapter::new(endpoint, credential).await.map_err(|e| format!("tool_catalog_connect_failed: {e}"))?;
        let tools = adapter.list_tools().await.map_err(|e| format!("tool_catalog_probe_failed: {e}"))?;
        Ok(tools.into_iter().map(|(name, _, _, _)| name).collect())
    })
}

fn probe_tuck_gate(runtime: &tokio::runtime::Runtime, tuck_endpoint: &str) -> Result<String, String> {
    let url = gate_url(Some(tuck_endpoint), std::env::var("ANAPHASE_SECURITY_GATE_URL").ok().as_deref())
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
        GateVerdict::AuthFailure { kind, reason } => Err(format!("tuck_gate_auth_failed: {kind:?}: {reason}")),
        GateVerdict::GateUnavailable(reason) => Err(format!("tuck_gate_unavailable: {reason}")),
        other => Ok(other.label()),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    install_signal_capture();
    // -- welcome ----------------------------------------------------------
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    println!("  Helix 后端引导 (up)");
    println!("  一条命令拉起确定性执行链: Tentacle → Tuck → Mind → Anaphase → 驾驶舱");
    println!("  之后只需做选择题，不需要记任何命令");
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");

    // 1. Config base state (config.toml in cwd; Noop defaults if absent).
    let config = anaphase::config::load_config()?;
    let anaphase_cfg = &config.anaphase;
    // ADR-0059/SD-09: resolve the CAP HTTP bind before any child starts and
    // fail closed if it is non-loopback (up's main Anaphase runs in the
    // explicit loopback-only local-dev unauthenticated mode). Scrub the env
    // from up's own process now; only the main Anaphase Command below gets it.
    let cap_http_local_dev = anaphase::http_auth::resolve_up_local_dev(anaphase_cfg)
        .unwrap_or_else(|e| fail_closed(&e));
    std::env::remove_var(anaphase::http_auth::ENV_CAP_HTTP_BIND);
    std::env::remove_var(anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED);

    // 2. Derive binaries + fixtures (explicit env > workspace layout).
    let cwd = std::env::current_dir()?;
    let workspace_root = cwd.parent().unwrap_or(&cwd).to_path_buf();
    let foundation_web = foundation_web_enabled().unwrap_or_else(|e| fail_closed(&e));
    let mut live_agent_bin = resolve_live_agent_bin(&workspace_root);
    if foundation_web {
        if let Err(e) = validate_live_agent_bin(&live_agent_bin) {
            fail_closed(&e);
        }
        // A relative HELIX_LIVE_AGENT override must still yield an absolute
        // path in the shell-quoted WebUI --exec command.
        live_agent_bin = std::fs::canonicalize(&live_agent_bin)
            .unwrap_or_else(|e| fail_closed(&format!("live_agent_unreadable: {}: {e}", live_agent_bin.display())));
    }
    let tentacle_bin = std::env::var("HELIX_TENTACLE")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("helix-tentacle/target/debug/tentacle"));
    let fixtures_dir = std::env::var("HELIX_FIXTURES_DIR")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("helix-tentacle/fixtures"));
    let mind_bin = std::env::var("HELIX_MIND_BIN")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("Helix-Mind/target/debug/helix-mind-cli"));
    let anaphase_bin = cwd.join("target/debug/anaphase");
    let cellrix_cli = std::env::var("HELIX_CELLRIX_CLI")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("Cellrix/target/debug/cellrix-cli"));
    let mock_agent = workspace_root.join("Cellrix/target/debug/mock-agent");
    let tuck_bin = std::env::var("HELIX_TUCK")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("Tuck/target/debug/tuck"));
    let tuck_cfg = std::env::var("HELIX_TUCK_CONFIG")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("Tuck/config.toml"));
    let flowmodus_spec = flowmodus_spec(&cwd, &workspace_root);

    // 3. Derive Tentacle gRPC port: from the configured endpoint URL, else
    //    the documented protocol default. Endpoint is the source of truth
    //    once configured (DNA principle 11: config > derivation > default).
    let grpc_port = anaphase_cfg
        .tentacle_endpoint
        .as_deref()
        .filter(|e| !e.is_empty())
        .and_then(|e| e.rsplit(':').next())
        .and_then(|p| p.trim_end_matches('/').parse::<u16>().ok())
        .or_else(|| std::env::var("HELIX_TENTACLE_PORT").ok().and_then(|v| v.parse().ok()))
        .unwrap_or(TENTACLE_GRPC_DEFAULT_PORT);
    let snapshot_port = anaphase_cfg.cap_http_port;
    let tuck_ep = anaphase_cfg.tuck_endpoint.as_deref().filter(|e| !e.trim().is_empty());
    let tuck_port = tuck_ep.and_then(|e| e.rsplit(':').next()).and_then(|p| p.trim_end_matches('/').parse::<u16>().ok()).unwrap_or(60052);

    // 3b. Derive Mind config + port. A configured Helix-Mind/config.toml
    //      wins; otherwise `up` writes a minimal default once into
    //      .helix/mind/ (persistent memory location, gene_lock from the
    //      repo example — never invented content). Port parsed from the
    //      config, or the protocol default; if it collides with the
    //      Tentacle gRPC port, shift by one (config-derived, documented).
    let mind_cfg_dir = workspace_root.join(".helix/mind");
    let mind_cfg = std::env::var("HELIX_MIND_CONFIG")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let repo_cfg = workspace_root.join("Helix-Mind/config.toml");
            if repo_cfg.exists() {
                Some(repo_cfg)
            } else {
                None
            }
        })
        .unwrap_or_else(|| mind_cfg_dir.join("config.toml"));
    let mut mind_port = parse_listen_port(&mind_cfg).unwrap_or(MIND_GRPC_DEFAULT_PORT);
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
        if fatal {
            blocked = true;
        }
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
    let probe_rt =
        tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("up_probe_runtime_failed: {e}"))?;
    let mut flowmodus: Option<Child> = None;

    // 4a. Deployment binding preflight (ADR-0062): same `route_binding` helper
    //     as Anaphase startup, before any child process or credential/state
    //     write. Local binding/Tuck checks run first; only a valid tuck binding
    //     whose FlowModus contract endpoint is merely not yet started may spawn
    //     the read-only FlowModus surface to finish contract reconciliation.
    if foundation_web {
        let mut preflight_cfg = anaphase_cfg.clone();
        if let Some(spec) = &flowmodus_spec {
            preflight_cfg.flowmodus_contract_endpoint = Some(spec.base.clone());
        }
        if std::env::var("ANAPHASE_TUCK_CONFIG").map_or(true, |v| v.trim().is_empty())
            && tuck_ep.is_some()
            && tuck_cfg.exists()
        {
            let abs = std::fs::canonicalize(&tuck_cfg).unwrap_or_else(|_| tuck_cfg.clone());
            preflight_cfg.tuck_config_path = Some(abs.to_string_lossy().to_string());
        }
        let decision = anaphase::route_binding::local_preflight(&preflight_cfg)
            .unwrap_or_else(|e| fail_closed(&e));
        match decision {
            anaphase::route_binding::LocalBindingDecision::DirectCompat => {
                eprintln!(
                    "[warn] reasoning_route_binding=direct is for development/compatibility only; production requires explicit reasoning_route_binding = \"tuck\" (ADR-0062)"
                );
            }
            anaphase::route_binding::LocalBindingDecision::Tuck(_) => {
                let mut attempt = probe_rt
                    .block_on(anaphase::route_binding::preflight_tuck_binding(&preflight_cfg));
                if attempt
                    .as_ref()
                    .err()
                    .is_some_and(|e| e.contains("flowmodus_unreachable"))
                {
                    if let Some(spec) = &flowmodus_spec {
                        match start_flowmodus_for_preflight(spec) {
                            Ok(started) => {
                                flowmodus = started;
                                attempt = probe_rt.block_on(
                                    anaphase::route_binding::preflight_tuck_binding(&preflight_cfg),
                                );
                            }
                            Err(start_err) => {
                                let first = attempt.err().unwrap_or_default();
                                fail_closed(&format!("{first}; {start_err}"));
                            }
                        }
                    }
                }
                if let Err(e) = attempt {
                    kill_child(&mut flowmodus);
                    fail_closed(&e);
                }
                println!("  [ok] Foundation 部署 preflight 通过（tuck 绑定）");
            }
        }
    }

    if anaphase_cfg.reasoning_endpoint.as_deref().map_or(true, |s| s.is_empty()) {
        println!("  [i] reasoning 未配置 → Anaphase 运行在 Noop 模式（无 LLM 认知，ledger 为空）");
        println!("      菜单 [3] 配置说明 可查看如何开启");
    }
    if foundation_web {
        println!(
            "  [i] WebUI 传输（默认 Foundation）: live-agent {} → Anaphase HTTP :{snapshot_port}",
            live_agent_bin.display()
        );
    } else {
        eprintln!(
            "[deprecated] ANAPHASE_RUNTIME=legacy selects the legacy WebUI transport (Anaphase stdio); Foundation is the default and legacy is planned for archive in R4-B"
        );
        println!("  [i] WebUI 传输: 显式 legacy（已弃用；Anaphase stdio）");
    }
    println!(
        "  [warn] CAP HTTP 绑定: http://{}（loopback 本地未鉴权开发模式，仅本机开发；非安全配对，不代表已绑定或已受 Tuck 治理）",
        cap_http_local_dev.bind
    );

    // 4b. Caller credential: validate an operator source (or generate a
    // per-run key); write only SHA-256 to the server table plus a 0600
    // credential file read by the Anaphase-only launcher; remove caller-key
    // env from `up` itself before any child starts.
    println!("\n[凭据]");
    let state_dir = resolve_up_state_dir().unwrap_or_else(|e| {
        kill_child(&mut flowmodus);
        fail_closed(&e)
    });
    let caller = provision_tentacle_caller_auth(&state_dir).unwrap_or_else(|e| {
        kill_child(&mut flowmodus);
        fail_closed(&e)
    });
    let (security_state_dir, operator_cmd) = prepare_tentacle_security_state_dir(&state_dir, &tentacle_bin).unwrap_or_else(|e| {
        kill_child(&mut flowmodus);
        fail_closed(&e)
    });
    let critical_policy = critical_policy_from_env();
    println!("  [i] Tentacle caller key 来源: {}", caller.origin.label());
    println!("  [i] 服务端密钥表（仅哈希）: {}", caller.table_path.display());
    println!("  [i] Critical 安全状态目录（0700，持久）: {}", security_state_dir.display());
    println!("  [i] Critical 审批终端（本机 TTY）: {operator_cmd}");
    if let Some(policy) = critical_policy.as_deref() {
        println!("  [i] Critical 策略文件（操作者提供，原样透传）: {}", policy.display());
    }
    // Anaphase displays this command in /v1/chat pending payloads; descendants
    // (cockpit/stdin agent) inherit the same hint through the process env.
    std::env::set_var(SECURITY_STATE_DIR_ENV, &security_state_dir);
    std::env::set_var(OPERATOR_COMMAND_ENV, &operator_cmd);
    let endpoint = format!("http://127.0.0.1:{grpc_port}");

    // 5. Start Tentacle with the server-side hash table, then prove the real
    // caller credential authenticates and ListManifests returns a real catalog.
    println!("\n[启动]");
    if !tentacle_bin.exists() {
        kill_child(&mut flowmodus);
        fail_closed(&format!("Tentacle 未找到（{}）→ 无法建立真实工具目录；请先 cd helix-tentacle && cargo build", tentacle_bin.display()));
    }
    let mut tentacle_cmd = Command::new(&tentacle_bin);
    tentacle_cmd
        .args(["--transport", "grpc", "--grpc-port", &grpc_port.to_string(), "--plugins-dir"])
        .arg(&fixtures_dir)
        .arg("--caller-keys")
        .arg(&caller.table_path)
        .arg("--security-state-dir")
        .arg(&security_state_dir);
    append_critical_policy_arg(&mut tentacle_cmd, critical_policy.as_deref());
    tentacle_cmd.stdout(Stdio::null()).stderr(Stdio::null());
    without_caller_key_env(&mut tentacle_cmd);
    let mut tentacle: Option<Child> = Some(tentacle_cmd.spawn().unwrap_or_else(|e| {
        kill_child(&mut flowmodus);
        fail_closed(&format!("tentacle_spawn_failed: {e}"))
    }));
    if let Err(e) = wait_for_port(grpc_port, "tentacle grpc") {
        kill_child(&mut tentacle);
        kill_child(&mut flowmodus);
        fail_closed(&format!("tentacle_unavailable: {e}（工具链未就绪）"));
    }
    let tool_names = match probe_tool_catalog(&probe_rt, &endpoint, &caller.raw) {
        Ok(names) if !names.is_empty() => names,
        Ok(_) => {
            kill_child(&mut tentacle);
            kill_child(&mut flowmodus);
            fail_closed("tool_catalog_empty: 真实 ListManifests 返回 0 个工具（工具链未就绪）");
        }
        Err(e) => {
            kill_child(&mut tentacle);
            kill_child(&mut flowmodus);
            fail_closed(&format!("{e}（工具链未就绪）"));
        }
    };
    let tool_count = tool_names.len();
    println!("  [ok] Tentacle 就绪且调用方鉴权通过: gRPC :{grpc_port}（真实工具目录 {tool_count} 个: {}）", tool_names.join(", "));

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
                kill_child(&mut flowmodus);
                fail_closed(&format!("tuck_spawn_failed: {e}（工具链未就绪）"))
            });
            tuck = Some(child);
            if let Err(e) = wait_for_port(tuck_port, "tuck gate") {
                kill_child(&mut tuck);
                kill_child(&mut tentacle);
                kill_child(&mut flowmodus);
                fail_closed(&format!("tuck_gate_unavailable: {e}（工具链未就绪）"));
            }
        } else {
            kill_child(&mut tentacle);
            kill_child(&mut flowmodus);
            fail_closed(&format!(
                "tuck_gate_unavailable: 配置了 tuck_endpoint :{tuck_port}，但 Tuck 不可用（{}）或配置缺失（{}）；构建 Tuck，或从 config 删除 tuck_endpoint（= 明确 ungoverned）后再运行",
                tuck_bin.display(), tuck_cfg.display()
            ));
        }
        match probe_tuck_gate(&probe_rt, ep) {
            Ok(detail) => {
                println!("  [ok] Tuck gate 就绪且认证通过: :{tuck_port}（预检判定: {detail}）")
            }
            Err(e) => {
                kill_child(&mut tuck);
                kill_child(&mut tentacle);
                kill_child(&mut flowmodus);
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
            kill_child(&mut flowmodus);
            fail_closed(&e);
        }
    };

    // 5b. Start Mind (fail-open: missing binary/config -> no subconscious,
    //      warn — Anaphase still runs; Mind is an enhancement, never a
    //      dependency for the conscious loop).
    // Option<Child> keeps the handle alive until up exits (process-group
    // cleanup on Ctrl+C); liveness is probed, the handle itself is not read.
    let mut mind: Option<Child> = if mind_bin.exists() {
        if !mind_cfg.exists() {
            if let Err(e) = std::fs::create_dir_all(&mind_cfg_dir) {
                kill_child(&mut tuck);
                kill_child(&mut tentacle);
                kill_child(&mut flowmodus);
                fail_closed(&format!("mind_config_dir_failed: {e}"));
            }
            if let Err(e) = write_minimal_mind_config(&mind_cfg, &mind_cfg_dir, mind_port, &workspace_root) {
                kill_child(&mut tuck);
                kill_child(&mut tentacle);
                kill_child(&mut flowmodus);
                fail_closed(&format!("mind_config_write_failed: {e}"));
            }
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
        let child = mind_cmd.spawn().unwrap_or_else(|e| {
            kill_child(&mut tuck);
            kill_child(&mut tentacle);
            kill_child(&mut flowmodus);
            fail_closed(&format!("mind_spawn_failed: {e}"))
        });
        if let Err(e) = wait_for_port(mind_port, "mind grpc") {
            let mut child = Some(child);
            kill_child(&mut child);
            kill_child(&mut tuck);
            kill_child(&mut tentacle);
            kill_child(&mut flowmodus);
            fail_closed(&format!("mind_unavailable: {e}"));
        }
        let child = child;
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
    //     A preflight-started read surface is already in `flowmodus`; keep it.
    if let Some(spec) = &flowmodus_spec {
        if http_probe_ok(spec.port, &spec.health_path) {
            println!("  [ok] FlowModus 读面已在运行: {}", spec.base);
        } else if spec.bin.exists() && spec.dir.exists() {
            let mut fm_cmd = Command::new(&spec.bin);
            fm_cmd.args(["serve", "--port", &spec.port.to_string()]).current_dir(&spec.dir).stdout(Stdio::null()).stderr(Stdio::null());
            without_caller_key_env(&mut fm_cmd);
            match fm_cmd.spawn() {
                Ok(child) => {
                    flowmodus = Some(child);
                    match wait_for_port(spec.port, "flowmodus serve") {
                        Ok(()) => println!("  [ok] FlowModus 读面就绪: {}", spec.base),
                        Err(e) => println!("  [warn] FlowModus 读面未就绪（{e}）→ 模型窗口未知/无路由（不假装有模型窗口）"),
                    }
                }
                Err(e) => println!("  [warn] FlowModus 启动失败: {e} → 模型窗口未知/无路由（不假装有模型窗口）"),
            }
        } else {
            println!("  [warn] FlowModus 未找到（{}）→ 模型窗口未知/无路由（不假装有模型窗口）", spec.bin.display());
        }
        std::env::set_var("ANAPHASE_FLOWMODUS_CONTRACT_ENDPOINT", &spec.base);
        std::env::set_var("FLOWMODUS_CONTRACT_ENDPOINT", &spec.base);
    } else {
        println!("  [warn] ecosystem/chain.json 未声明 flowmodus-serve → 模型窗口未知/无路由");
        std::env::remove_var("ANAPHASE_FLOWMODUS_CONTRACT_ENDPOINT");
        std::env::remove_var("FLOWMODUS_CONTRACT_ENDPOINT");
    }

    // 5d. B17 single source: hand Anaphase the same non-secret Tuck config
    // path that Tuck itself was launched with (no secret, no copied default).
    if tuck_ep.is_some() && tuck_cfg.exists() && std::env::var("ANAPHASE_TUCK_CONFIG").map_or(true, |v| v.trim().is_empty()) {
        let abs = std::fs::canonicalize(&tuck_cfg).unwrap_or_else(|_| tuck_cfg.clone());
        std::env::set_var("ANAPHASE_TUCK_CONFIG", &abs);
        println!("  [ok] Anaphase governance source (Tuck config): {}", abs.display());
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
    apply_cap_http_local_dev_env(&mut anaphase_cmd, &cap_http_local_dev);
    let mut anaphase = anaphase_cmd.spawn().unwrap_or_else(|e| {
        kill_child(&mut tuck);
        kill_child(&mut tentacle);
        kill_child(&mut flowmodus);
        fail_closed(&format!("anaphase_spawn_failed: {e}"))
    });

    // 7. Probe the snapshot endpoint (physical fact: HTTP is listening).
    if let Err(e) = wait_for_port(snapshot_port, "anaphase snapshot") {
        let _ = anaphase.kill();
        let _ = anaphase.wait();
        kill_child(&mut tuck);
        kill_child(&mut tentacle);
        kill_child(&mut flowmodus);
        fail_closed(&format!("anaphase_unavailable: {e}"));
    }
    println!(
        "  [ok] Anaphase 就绪: snapshot :{snapshot_port}（模式: {}）",
        anaphase::session_events::mode_wire_opt(anaphase_cfg.run_cycle.mode).unwrap_or("undeclared")
    );
    let gate_ready = if tuck_ep.is_some() { "Tuck gate 已认证" } else { "Tuck gate 未配置（ungoverned）" };
    println!("  [ok] 启动前检查通过: Tentacle 调用方鉴权 + 真实工具目录（{tool_count} 个）；{gate_ready}");

    // 7b. WebUI = `cellrix-cli serve`（与 TUI 同一个动作桥；自己持有长连接 anaphase）。
    // 2026-12-18：旧 cellrix-web 不是这条发送链，up 以前拉错面板 ⇒ 页面拿不到可发的话。
    let web_port = std::env::var("WEB_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(WEB_PORT_DEFAULT);
    let mut web: Option<Child> = None;
    if cellrix_cli.exists() {
        let endpoint = format!("http://127.0.0.1:{snapshot_port}");
        let exec = if foundation_web {
            live_agent_exec_command(&live_agent_bin, &endpoint)
        } else {
            shell_quote_single(&anaphase_launcher.to_string_lossy())
        };
        let transport_note = if foundation_web {
            format!("默认 Foundation: live-agent → {endpoint}")
        } else {
            "显式 legacy（已弃用）: Anaphase stdio".to_string()
        };
        let mut web_cmd = Command::new(&cellrix_cli);
        web_cmd
            .args(["serve", "--mode", "stdio", "--exec"])
            .arg(&exec)
            .args(["--bind", &format!("127.0.0.1:{web_port}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        without_caller_key_env(&mut web_cmd);
        #[cfg(unix)]
        web_cmd.process_group(0);
        match web_cmd.spawn() {
            Ok(child) => {
                web = Some(child);
                match wait_for_port(web_port, "cellrix web") {
                    Ok(()) => {
                        println!("  [ok] WebUI 就绪: http://127.0.0.1:{web_port}（{transport_note}）")
                    }
                    Err(e) => println!("  [warn] WebUI 端口 :{web_port} 未就绪（{e}；栈照常运行）"),
                }
            }
            Err(e) => println!("  [warn] WebUI 启动失败: {e}（栈照常运行）"),
        }
    } else {
        println!("  [warn] cellrix-cli 未找到 → WebUI 跳过（cd Cellrix && cargo build -p cellrix-cli）");
    }

    // 8. Interactive menu (G-6) when stdin is a terminal; otherwise hold.
    // Both modes capture SIGTERM/SIGINT and share the ordered shutdown below.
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
        println!("\n== stack up — Ctrl+C/SIGTERM 退出（非交互模式）==");
        wait_for_signal();
    }

    // 9. Down: Anaphase drains first, then dependencies, then protected
    // credential/launcher are removed only after all descendants stopped.
    let signal = signal_received();
    let code = shutdown_stack(signal, &state_dir, &mut anaphase, &mut web, &mut mind, &mut flowmodus, &mut tuck, &mut tentacle);
    println!("\n== stack down ==");
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

/// Background stdin reader so the TTY menu can observe SIGTERM/SIGINT while
/// blocked waiting for a choice (read_line itself is blocking).
struct MenuInput {
    rx: std::sync::mpsc::Receiver<Option<String>>,
}

impl MenuInput {
    fn spawn() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            let mut line = String::new();
            loop {
                line.clear();
                match stdin.read_line(&mut line) {
                    Ok(0) | Err(_) => {
                        let _ = tx.send(None);
                        break;
                    }
                    Ok(_) => {
                        if tx.send(Some(line.clone())).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Self { rx }
    }

    /// `None` on signal or EOF; polls so signal capture is responsive.
    fn next_line(&self) -> Option<String> {
        loop {
            if signal_received().is_some() {
                return None;
            }
            match self.rx.recv_timeout(SHUTDOWN_POLL) {
                Ok(Some(line)) => return Some(line),
                Ok(None) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return None,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            }
        }
    }
}

/// Run the interactive cockpit child while observing `up` shutdown signals.
fn run_cockpit_interruptible(cmd: &mut Command) -> Result<Option<std::process::ExitStatus>, std::io::Error> {
    let mut child = cmd.spawn()?;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if signal_received().is_some() {
            let mut slot = Some(child);
            let _ = stop_child_gracefully(&mut slot, "cockpit", DEPENDENCY_STOP_WAIT);
            return Ok(None);
        }
        std::thread::sleep(SHUTDOWN_POLL);
    }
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
    let input = MenuInput::spawn();
    loop {
        if signal_received().is_some() {
            break;
        }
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

        let Some(line) = input.next_line() else { break };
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
                    match run_cockpit_interruptible(&mut cockpit_cmd)? {
                        Some(status) => println!("  驾驶舱已退出（{}）", status),
                        None => break,
                    }
                } else {
                    println!("  [warn] Cellrix 二进制未找到 → 跳过（构建后重试）");
                }
            }
            Some(Choice::Status) => {
                print_status(grpc_port, snapshot_port, mode);
            }
            Some(Choice::Config) => {
                println!("  配置说明（config.toml，位于 anaphase-helix 目录）:");
                println!(
                    "    [anaphase] reasoning_endpoint = \"http://...\"   # 开启 LLM 认知（当前: {}）",
                    if std::env::var("ANAPHASE_REASONING_ENDPOINT").map_or(true, |v| v.is_empty()) {
                        "未配置 → Noop"
                    } else {
                        "已配置"
                    }
                );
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
    let updates = [("reasoning_endpoint", base_url), ("reasoning_model", model), ("reasoning_api_key", key)];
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
        eprintln!(
            "  [warn] 部分字段行未找到（{}），未修改这些字段",
            updates.iter().zip(replaced.iter()).filter(|(_, r)| !**r).map(|(u, _)| u.0).collect::<Vec<_>>().join(", ")
        );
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
fn print_status(grpc_port: u16, snapshot_port: u16, mode: &str) {
    let tentacle_up = TcpStream::connect(("127.0.0.1", grpc_port)).is_ok();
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

/// Block until the signal capture thread records SIGINT or SIGTERM; the
/// caller then runs the ordered graceful shutdown (never relies on group kill).
fn wait_for_signal() {
    while signal_received().is_none() {
        std::thread::sleep(SHUTDOWN_POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn stop_cellrix_group_gracefully_signals_descendants_in_same_group() {
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new("python3");
        // Reset SIGTERM to default explicitly (the test harness may inherit
        // SIG_IGN), then spawn a child in the same group that ignores stdin EOF.
        let code = "import signal,subprocess,sys,time; signal.pthread_sigmask(signal.SIG_UNBLOCK, {signal.SIGTERM}); signal.signal(signal.SIGTERM, signal.SIG_DFL); subprocess.Popen([sys.executable, '-c', 'import signal,time; signal.signal(signal.SIGTERM, signal.SIG_DFL); time.sleep(30)']); time.sleep(30)";
        cmd.args(["-c", code]);
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        cmd.process_group(0);
        let child = cmd.spawn().unwrap();
        std::thread::sleep(Duration::from_millis(120));
        let mut slot = Some(child);
        let (clean, stopped) = stop_cellrix_group(&mut slot, Duration::from_secs(3));
        assert!(clean, "group SIGTERM must stop Cellrix descendants without SIGKILL");
        assert!(stopped, "whole process group must be confirmed gone");
    }

    #[test]
    fn shutdown_stack_returns_anaphase_nonzero_exit_code() {
        let state_dir = std::env::temp_dir().join(format!("up-test-exitcode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state_dir);
        std::fs::create_dir_all(&state_dir).unwrap();
        let mut child = Command::new("/bin/sh").args(["-c", "exit 1"]).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let mut web: Option<Child> = None;
        let mut mind: Option<Child> = None;
        let mut flowmodus: Option<Child> = None;
        let mut tuck: Option<Child> = None;
        let mut tentacle: Option<Child> = None;
        let code = shutdown_stack(Some("TEST"), &state_dir, &mut child, &mut web, &mut mind, &mut flowmodus, &mut tuck, &mut tentacle);
        assert_eq!(code, 1, "Anaphase exit code 1 must be propagated, not flattened to 0");
        let _ = std::fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn anaphase_exit_code_propagates_nonzero() {
        assert_eq!(anaphase_exit_code(true, Some(0)), 0);
        assert_eq!(anaphase_exit_code(true, Some(3)), 3);
        assert_eq!(anaphase_exit_code(true, Some(1)), 1);
        assert_eq!(anaphase_exit_code(true, Some(2)), 2);
        assert_eq!(anaphase_exit_code(true, None), 3);
        assert_eq!(anaphase_exit_code(false, Some(0)), 3);
        assert_eq!(anaphase_exit_code(false, None), 3);
    }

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
        let missing = check_prereqs(&dir.join("t"), &dir.join("m"), &dir.join("a"), &dir.join("c"), &dir.join("m"));
        assert_eq!(missing.len(), 5);
        assert!(missing.iter().all(|m| m.hint.contains("cargo build")));
    }

    #[test]
    fn cap_http_local_dev_env_only_on_main_command_and_non_loopback_refused() {
        let mut cfg = anaphase::config::AnaphaseConfig::default();
        cfg.cap_http_enabled = true;
        cfg.cap_http_port = 58123;
        let resolved = anaphase::http_auth::resolve_up_with_overrides(&cfg, None, None).unwrap();
        assert_eq!(resolved.bind.to_string(), "127.0.0.1:58123");
        let mut main_cmd = Command::new("anaphase");
        let mut other_cmd = Command::new("tentacle");
        apply_cap_http_local_dev_env(&mut main_cmd, &resolved);
        let env_of = |cmd: &Command, key: &str| {
            cmd.get_envs().find(|(k, _)| k.to_str() == Some(key)).and_then(|(_, v)| v.map(|v| v.to_os_string()))
        };
        assert_eq!(env_of(&main_cmd, anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED), Some("1".into()));
        assert_eq!(env_of(&main_cmd, anaphase::http_auth::ENV_CAP_HTTP_BIND), Some("127.0.0.1".into()));
        assert_eq!(env_of(&other_cmd, anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED), None);
        assert_eq!(env_of(&other_cmd, anaphase::http_auth::ENV_CAP_HTTP_BIND), None);
        let err = anaphase::http_auth::resolve_up_with_overrides(&cfg, Some("0.0.0.0"), None).unwrap_err();
        assert!(err.contains("up_cap_http_local_dev_requires_loopback"), "{err}");
    }
}


#[cfg(test)]
mod critical_policy_and_operator_tests {
    use super::*;

    #[test]
    fn critical_policy_env_is_passed_through_verbatim() {
        let value = critical_policy_from_value(Some(std::ffi::OsString::from("/tmp/policy with space.json")));
        let mut cmd = Command::new("tentacle");
        append_critical_policy_arg(&mut cmd, value.as_deref());
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args, vec!["--critical-policy", "/tmp/policy with space.json"]);
        assert_eq!(critical_policy_from_value(Some(std::ffi::OsString::new())), None);
        assert_eq!(critical_policy_from_value(None), None);
    }

    #[test]
    fn operator_binary_resolves_absolute_and_quotes() {
        let dir = std::env::temp_dir().join(format!("up-operator-test-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let tentacle = dir.join("tentacle");
        let operator = dir.join("tentacle-operator");
        std::fs::write(&tentacle, b"x").unwrap();
        std::fs::write(&operator, b"x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&operator, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let resolved = resolve_tentacle_operator_bin(&tentacle).unwrap();
        assert_eq!(resolved, operator);
        let cmd = operator_command(&resolved.to_string_lossy(), Some("/tmp/space dir"));
        assert!(cmd.starts_with(&format!("{} --security-state-dir", operator.display())), "{cmd}");
        assert!(cmd.ends_with("'/tmp/space dir'"), "{cmd}");
        let missing = dir.join("absent").join("tentacle");
        let err = resolve_tentacle_operator_bin(&missing).unwrap_err();
        assert!(err.contains("tentacle_operator_missing"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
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
fn write_minimal_mind_config(cfg_path: &Path, dir: &Path, port: u16, workspace_root: &Path) -> std::io::Result<()> {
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
