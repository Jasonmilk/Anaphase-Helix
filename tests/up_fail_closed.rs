//! Fast fail-closed checks for `up` caller-key provisioning and state-dir
//! protection. These stop before Tentacle/Tuck/Anaphase are spawned, so they
//! need no real services. Real-binary E2E lives in up_tool_catalog_e2e.rs.

#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

struct TempDir(PathBuf);

impl std::ops::Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_dir(name: &str) -> TempDir {
    let dir =
        std::env::temp_dir().join(format!("anaphase-up-fail-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    TempDir(dir)
}

fn write_min_config(dir: &Path) -> PathBuf {
    let path = dir.join("config.toml");
    let cfg = format!(
        "[anaphase]\ncap_http_enabled = true\ncap_http_port = {}\nreasoning_route_binding = \"direct\"\nsession_events_path = \"{}\"\n",
        1,
        dir.join("events").display()
    );
    std::fs::write(&path, cfg).unwrap();
    path
}

fn kill_group(pid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .status();
}

fn run_up_until_exit(
    dir: &Path,
    state_dir: &Path,
    config: &Path,
    envs: &[(&str, &str)],
    removes: &[&str],
    timeout: Duration,
) -> (Option<i32>, String) {
    // Ensure the binary `up` itself will locate exists (Cargo builds this bin
    // for integration tests because we name it here).
    let _ = env!("CARGO_BIN_EXE_anaphase");
    let out_path = dir.join("up.stdout");
    let err_path = dir.join("up.stderr");
    let out = std::fs::File::create(&out_path).unwrap();
    let err = std::fs::File::create(&err_path).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_up"));
    cmd.current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err))
        .env("ANAPHASE_CONFIG", config)
        .env("HELIX_UP_STATE_DIR", state_dir)
        .env("HELIX_MIND_BIN", "/nonexistent/helix-mind-up-test")
        .env("HELIX_CHAIN_FILE", "/nonexistent/chain.json")
        .env_remove("ANAPHASE_RUNTIME")
        .env("HELIX_LIVE_AGENT", "/bin/sh")
        .env_remove("ANAPHASE_TENTACLE_CALLER_KEY")
        .env_remove("ANAPHASE_TENTACLE_CALLER_KEY_FILE")
        .env_remove("ANAPHASE_SECURITY_GATE_TOKEN")
        .env_remove("ANAPHASE_SECURITY_GATE_URL")
        .env_remove(anaphase::http_auth::ENV_CAP_HTTP_BIND)
        .env_remove(anaphase::http_auth::ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED)
        .env_remove("HELIX_TENTACLE_OPERATOR");
    for name in removes {
        cmd.env_remove(name);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().unwrap();
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            kill_group(child.id());
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let stdout = std::fs::read_to_string(&out_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
    let logs = format!("{stdout}\n{stderr}");
    if let Some(s) = status {
        (s.code(), logs)
    } else {
        (None, format!("{logs}\n--- TIMEOUT: up did not exit ---"))
    }
}

fn assert_named_failure(
    dir: &Path,
    state_dir: &Path,
    config: &Path,
    envs: &[(&str, &str)],
    removes: &[&str],
    needles: &[&str],
) -> String {
    let (code, logs) = run_up_until_exit(
        dir,
        state_dir,
        config,
        envs,
        removes,
        Duration::from_secs(15),
    );
    assert_eq!(
        code,
        Some(2),
        "expected named fail-closed exit 2; logs:\n{logs}"
    );
    assert!(
        !logs.contains("stack up"),
        "fail-closed up must not print stack up; logs:\n{logs}"
    );
    for needle in needles {
        assert!(logs.contains(needle), "missing {needle:?} in logs:\n{logs}");
    }
    logs
}

#[test]
fn up_empty_caller_key_fails_before_any_stack_start() {
    let dir = temp_dir("empty-key");
    let state = dir.join("state");
    let cfg = write_min_config(&dir);
    let logs = assert_named_failure(
        &dir,
        &state,
        &cfg,
        &[("ANAPHASE_TENTACLE_CALLER_KEY", "")],
        &[],
        &[
            "tentacle_caller_key_fail_closed",
            "tentacle_caller_key_missing",
            "fail-closed",
        ],
    );
    assert!(!logs.contains("Bearer "));
    assert!(
        !state.exists(),
        "invalid credential must fail before writing protected state"
    );
}

#[test]
fn up_malformed_caller_key_fails_before_any_stack_start() {
    let dir = temp_dir("malformed-key");
    let state = dir.join("state");
    let cfg = write_min_config(&dir);
    assert_named_failure(
        &dir,
        &state,
        &cfg,
        &[("ANAPHASE_TENTACLE_CALLER_KEY", "not-a-key-id-secret")],
        &[],
        &[
            "tentacle_caller_key_fail_closed",
            "tentacle_caller_key_invalid",
        ],
    );
    assert!(!state.exists());
}

#[test]
fn up_ambiguous_key_sources_fail_closed() {
    let dir = temp_dir("ambiguous-key");
    let state = dir.join("state");
    let key_file = dir.join("operator.key");
    std::fs::write(&key_file, "anaphase-up.synthetic-secret\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let cfg = write_min_config(&dir);
    let file_str = key_file.display().to_string();
    let logs = assert_named_failure(
        &dir,
        &state,
        &cfg,
        &[
            (
                "ANAPHASE_TENTACLE_CALLER_KEY",
                "anaphase-up.synthetic-secret",
            ),
            ("ANAPHASE_TENTACLE_CALLER_KEY_FILE", &file_str),
        ],
        &[],
        &[
            "tentacle_caller_key_fail_closed",
            "tentacle_caller_key_ambiguous",
        ],
    );
    assert!(!logs.contains("synthetic-secret"));
    assert!(!state.exists());
}

#[test]
fn up_operator_key_file_with_loose_permissions_fails_closed() {
    let dir = temp_dir("loose-key-file");
    let state = dir.join("state");
    let key_file = dir.join("operator.key");
    std::fs::write(&key_file, "anaphase-up.synthetic-secret\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    let cfg = write_min_config(&dir);
    let file_str = key_file.display().to_string();
    let logs = assert_named_failure(
        &dir,
        &state,
        &cfg,
        &[("ANAPHASE_TENTACLE_CALLER_KEY_FILE", &file_str)],
        &[],
        &[
            "tentacle_caller_key_fail_closed",
            "tentacle_caller_key_file_insecure_permissions",
        ],
    );
    assert!(!logs.contains("synthetic-secret"));
    assert!(!state.exists());
}

#[test]
fn up_loose_state_dir_fails_closed() {
    let dir = temp_dir("loose-state-dir");
    let state = dir.join("state");
    std::fs::create_dir_all(&state).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let cfg = write_min_config(&dir);
    assert_named_failure(
        &dir,
        &state,
        &cfg,
        &[(
            "ANAPHASE_TENTACLE_CALLER_KEY",
            "anaphase-up.synthetic-secret",
        )],
        &[],
        &["up_state_dir_insecure_permissions"],
    );
    assert!(!state.join("tentacle-caller-keys.json").exists());
}


#[test]
fn up_missing_operator_binary_fails_closed_before_stack_start() {
    // Keep the socket path under macOS's 104-byte limit so this test reaches
    // operator resolution instead of failing on path length first.
    let base = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
    let dir = TempDir(base.join(format!(
        "au-op-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..10]
    )));
    std::fs::create_dir_all(&*dir).unwrap();
    let state = dir.join("state");
    let cfg = write_min_config(&dir);
    let missing = dir.join("no-such-tentacle-operator");
    let missing_str = missing.display().to_string();
    let logs = assert_named_failure(
        &dir,
        &state,
        &cfg,
        &[
            (
                "ANAPHASE_TENTACLE_CALLER_KEY",
                "anaphase-up.synthetic-secret",
            ),
            ("HELIX_TENTACLE_OPERATOR", &missing_str),
        ],
        &[],
        &[
            "tentacle_operator_missing",
            "fail-closed",
        ],
    );
    assert!(!logs.contains("stack up"), "logs:\n{logs}");
    assert!(!logs.contains("Critical 审批终端"), "logs:\n{logs}");
}


#[test]
fn up_default_missing_live_agent_fails_closed_before_stack_start() {
    let dir = temp_dir("missing-live-agent");
    let state = dir.join("state");
    let cfg = write_min_config(&dir);
    let missing = dir.join("no-such-live-agent");
    let missing_str = missing.display().to_string();
    let logs = assert_named_failure(
        &dir,
        &state,
        &cfg,
        &[("HELIX_LIVE_AGENT", &missing_str)],
        &[],
        &[
            "live_agent_missing",
            "cargo build -p live-agent",
            "fail-closed",
        ],
    );
    assert!(!logs.contains("stack up"), "logs:\n{logs}");
    assert!(!state.exists(), "missing live-agent must fail before any state writes");
}

#[test]
fn up_default_non_executable_live_agent_fails_closed_before_stack_start() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("nonexec-live-agent");
        let state = dir.join("state");
        let cfg = write_min_config(&dir);
        let bin = dir.join("live-agent");
        std::fs::write(&bin, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o644)).unwrap();
        let bin_str = bin.display().to_string();
        let logs = assert_named_failure(
            &dir,
            &state,
            &cfg,
            &[("HELIX_LIVE_AGENT", &bin_str)],
            &[],
            &["live_agent_not_executable", "cargo build -p live-agent"],
        );
        assert!(!logs.contains("stack up"), "logs:\n{logs}");
        assert!(!state.exists());
    }
}

#[test]
fn up_invalid_runtime_fails_closed_before_stack_start() {
    let dir = temp_dir("invalid-runtime");
    let state = dir.join("state");
    let cfg = write_min_config(&dir);
    let logs = assert_named_failure(
        &dir,
        &state,
        &cfg,
        &[("ANAPHASE_RUNTIME", "turbo")],
        &[],
        &["up_runtime_invalid", "fail-closed"],
    );
    assert!(!logs.contains("stack up"), "logs:\n{logs}");
    assert!(!state.exists());
}


#[test]
fn up_default_missing_binding_fails_closed_before_state_writes() {
    let dir = temp_dir("missing-binding");
    let state = dir.join("state");
    let cfg = dir.join("config.toml");
    let body = format!(
        "[anaphase]\ncap_http_enabled = true\ncap_http_port = 1\nsession_events_path = \"{}\"\n",
        dir.join("events").display()
    );
    std::fs::write(&cfg, body).unwrap();
    let logs = assert_named_failure(
        &dir,
        &state,
        &cfg,
        &[],
        &[],
        &["reasoning_route_binding_required", "fail-closed"],
    );
    assert!(!logs.contains("stack up"), "logs:\n{logs}");
    assert!(!state.exists(), "missing binding must fail before state writes; logs:\n{logs}");
}

#[test]
fn up_default_explicit_direct_warns_and_reaches_later_checks() {
    let dir = temp_dir("explicit-direct");
    let state = dir.join("state");
    let cfg = write_min_config(&dir);
    let no_tentacle = dir.join("no-such-tentacle");
    let no_tentacle_str = no_tentacle.display().to_string();
    let logs = assert_named_failure(
        &dir,
        &state,
        &cfg,
        &[
            ("ANAPHASE_TENTACLE_CALLER_KEY", "anaphase-up.synthetic-secret"),
            ("HELIX_TENTACLE", &no_tentacle_str),
            ("HELIX_TENTACLE_OPERATOR", "/bin/sh"),
        ],
        &[],
        &[
            "reasoning_route_binding=direct",
            "development/compatibility only",
            "Tentacle 未找到",
            "fail-closed",
        ],
    );
    assert!(!logs.contains("stack up"), "logs:\n{logs}");
}

#[test]
fn up_explicit_legacy_warns_and_skips_foundation_binding_preflight() {
    // Short base keeps the Tentacle socket path under macOS's 104-byte limit
    // so this test reaches credential provisioning (still before stack start).
    let dir = TempDir(
        PathBuf::from("/tmp")
            .join(format!("au-leg-{}", &uuid::Uuid::new_v4().simple().to_string()[..10])),
    );
    std::fs::create_dir_all(&*dir).unwrap();
    let state = dir.join("state");
    let cfg = dir.join("config.toml");
    // No reasoning binding: legacy must not require the Foundation binding,
    // and must warn that the runtime is deprecated.
    let body = format!(
        "[anaphase]\ncap_http_enabled = true\ncap_http_port = 1\nsession_events_path = \"{}\"\n",
        dir.join("events").display()
    );
    std::fs::write(&cfg, body).unwrap();
    let logs = assert_named_failure(
        &dir,
        &state,
        &cfg,
        &[
            ("ANAPHASE_RUNTIME", "legacy"),
            ("ANAPHASE_TENTACLE_CALLER_KEY", "anaphase-up.synthetic-secret"),
            ("HELIX_TENTACLE", "/nonexistent/tentacle-legacy-must-fail"),
            ("HELIX_TENTACLE_OPERATOR", "/bin/sh"),
            ("HELIX_LIVE_AGENT", "/nonexistent/live-agent-must-not-be-needed"),
        ],
        &[],
        &[
            "[deprecated] ANAPHASE_RUNTIME=legacy",
            "Tentacle 未找到",
            "fail-closed",
        ],
    );
    assert!(!logs.contains("reasoning_route_binding_required"), "logs:\n{logs}");
    assert!(!logs.contains("stack up"), "logs:\n{logs}");
    let _ = std::fs::remove_dir_all(&dir);
}
