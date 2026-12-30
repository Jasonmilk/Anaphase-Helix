//! Caller-key credential parsing and all-RPC authentication tests.
//! Synthetic values are generated at runtime and never committed.

mod common;

use anaphase::adapters::tentacle::{
    GrpcTentacleAdapter, TentacleCallerCredential, CALLER_KEY_ENV, CALLER_KEY_FILE_ENV,
};
use anaphase::pipeline::{BindingState, PipelineConfig};
use anaphase::tentacle_api::tentacle_service_client::TentacleServiceClient;
use anaphase::tentacle_api::ListManifestsRequest;
use common::{spawn_mock_tentacle, MockTentacle};
use std::sync::Mutex;
use tonic::Code;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn clear_key_env() {
    std::env::remove_var(CALLER_KEY_ENV);
    std::env::remove_var(CALLER_KEY_FILE_ENV);
}

fn unique_secret(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}.synthetic-{}-{nanos}", std::process::id())
}

fn unique_temp_file(tag: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "anaphase-caller-key-{tag}-{}-{nanos}.txt",
        std::process::id()
    ))
}

#[test]
fn debug_is_redacted_and_never_exposes_secret_or_header() {
    let raw = unique_secret("debug-key");
    let cred = TentacleCallerCredential::from_value(&raw).unwrap();
    let printed = format!("{cred:?}");
    assert_eq!(printed, "TentacleCallerCredential(<redacted>)");
    let secret = raw.split_once('.').unwrap().1;
    assert!(!printed.contains(secret));
    assert!(!printed.contains("Bearer"));
}

#[test]
fn invalid_formats_fail_closed_without_echoing_input() {
    let s = unique_secret("bad").split_once('.').unwrap().1.to_string();
    let invalid = [
        format!("no-dot-{s}"),
        format!(".{s}"),
        format!("key-{s}."),
        format!("key.{s}.{s}"),
        format!("bad key.{s}"),
        format!("key.中文{s}"),
        format!("key.{}", "x".repeat(600)),
    ];
    for raw in invalid {
        let err = TentacleCallerCredential::from_value(&raw).unwrap_err();
        assert!(err.contains("tentacle_caller_key_invalid"), "{err}");
        assert!(!err.contains(&s), "error echoed credential: {err}");
    }
    let err = TentacleCallerCredential::from_value("").unwrap_err();
    assert!(err.contains("tentacle_caller_key_missing"), "{err}");
    let short = format!("k.{s}");
    assert!(TentacleCallerCredential::from_value(&short).is_ok());
}

#[test]
fn env_missing_and_empty_fail_closed() {
    let _guard = ENV_LOCK.lock().unwrap();
    clear_key_env();
    let missing = TentacleCallerCredential::from_env().unwrap_err();
    assert!(missing.contains("tentacle_caller_key_missing"), "{missing}");
    std::env::set_var(CALLER_KEY_ENV, "");
    let empty = TentacleCallerCredential::from_env().unwrap_err();
    assert!(empty.contains("tentacle_caller_key_missing"), "{empty}");
    clear_key_env();
}

#[test]
fn env_ambiguous_and_protected_file_sources() {
    let _guard = ENV_LOCK.lock().unwrap();
    clear_key_env();
    let raw = unique_secret("file-key");
    let path = unique_temp_file("protected");
    std::fs::write(&path, format!("{raw}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    std::env::set_var(CALLER_KEY_ENV, &raw);
    std::env::set_var(CALLER_KEY_FILE_ENV, &path);
    let ambiguous = TentacleCallerCredential::from_env().unwrap_err();
    assert!(
        ambiguous.contains("tentacle_caller_key_ambiguous"),
        "{ambiguous}"
    );
    assert!(!ambiguous.contains(raw.split_once('.').unwrap().1));

    clear_key_env();
    std::env::set_var(CALLER_KEY_FILE_ENV, &path);
    let cred = TentacleCallerCredential::from_env().expect("0600 file accepted");
    assert_eq!(format!("{cred:?}"), "TentacleCallerCredential(<redacted>)");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let insecure = TentacleCallerCredential::from_env().unwrap_err();
        assert!(insecure.contains("insecure_permissions"), "{insecure}");
    }
    clear_key_env();
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn mock_rejects_anonymous_rpc_and_adapter_rpc_carries_credential() {
    let mock = MockTentacle::new().with_tool("numbers", r#"{"series":[1]}"#);
    let probe = mock.clone_for_capture();
    let (endpoint, _captured, _tx, _handle) = spawn_mock_tentacle(mock).await;

    let channel = tonic::transport::Channel::from_shared(endpoint.clone())
        .unwrap()
        .connect()
        .await
        .unwrap();
    let mut anonymous = TentacleServiceClient::new(channel);
    let err = anonymous
        .list_manifests(ListManifestsRequest {})
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::Unauthenticated);
    assert!(err.message().contains("INVALID_TOKEN"), "{}", err.message());
    assert_eq!(
        probe.manifest_calls(),
        0,
        "anonymous RPC must have no side effect"
    );

    let mut adapter = GrpcTentacleAdapter::new(&endpoint, common::tentacle_credential())
        .await
        .unwrap();
    let tools = adapter.list_tools().await.unwrap();
    assert_eq!(tools.len(), 0);
    assert_eq!(probe.manifest_calls(), 1);
    let resp = adapter
        .execute_tool("numbers", "{}", "trace-auth")
        .await
        .unwrap();
    assert!(resp.ok);
}

#[tokio::test]
async fn production_resolve_binding_reads_env_and_fails_closed_without_key() {
    let _guard = ENV_LOCK.lock().unwrap();
    clear_key_env();
    let config = PipelineConfig::from_codex("knowledge_base/fixture-codex.json").unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let missing =
        anaphase::pipeline::resolve_binding(Some(format!("http://{addr}")), config.clone()).await;
    assert_eq!(missing.state(), "unreachable");
    assert!(matches!(
        missing.state_of(),
        BindingState::Unreachable { ref reason, .. } if reason.contains("tentacle_caller_key_missing")
    ));
    let accepted =
        tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept()).await;
    assert!(accepted.is_err(), "missing env key must not connect");

    let mock = MockTentacle::new().with_tool("numbers", "{}");
    let (endpoint, _captured, _tx, _handle) = spawn_mock_tentacle(mock).await;
    std::env::set_var(CALLER_KEY_ENV, common::tentacle_caller_key_value());
    let bound = anaphase::pipeline::resolve_binding(Some(endpoint), config).await;
    clear_key_env();
    assert_eq!(bound.state(), "bound");
}
