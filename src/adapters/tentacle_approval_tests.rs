use super::*;
use crate::tentacle_api::tentacle_service_server::{TentacleService, TentacleServiceServer};
use crate::tentacle_api::{
    ExecuteToolStreamResponse, GetManifestRequest, GetManifestResponse, ListManifestsRequest,
    ListManifestsResponse,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::{Code, Request, Response, Status};

#[derive(Clone, Debug)]
struct SeenCall {
    authorization: Option<String>,
    approval_handle: Option<String>,
}

#[derive(Clone)]
enum ServerMode {
    Ok,
    Status(Code, String),
}

#[derive(Clone)]
struct CapturingService {
    seen: Arc<Mutex<Vec<SeenCall>>>,
    calls: Arc<AtomicUsize>,
    mode: Arc<Mutex<ServerMode>>,
}

impl CapturingService {
    fn new() -> Self {
        Self {
            seen: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(AtomicUsize::new(0)),
            mode: Arc::new(Mutex::new(ServerMode::Ok)),
        }
    }

    fn set_status(&self, code: Code, message: impl Into<String>) {
        *self.mode.lock().unwrap() = ServerMode::Status(code, message.into());
    }
}

fn meta(request: &Request<impl Sized>, key: &str) -> Option<String> {
    request
        .metadata()
        .get(key)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

#[tonic::async_trait]
impl TentacleService for CapturingService {
    async fn execute_tool(
        &self,
        request: Request<ExecuteToolRequest>,
    ) -> Result<Response<ExecuteToolResponse>, Status> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(SeenCall {
            authorization: meta(&request, "authorization"),
            approval_handle: meta(&request, APPROVAL_HANDLE_METADATA),
        });
        match self.mode.lock().unwrap().clone() {
            ServerMode::Ok => {
                let req = request.into_inner();
                Ok(Response::new(ExecuteToolResponse {
                    ok: true,
                    data: format!("{{\"tool\":\"{}\",\"params\":{}}}", req.tool, req.params),
                    error: String::new(),
                    stop_reason: None,
                    duration_ms: 1,
                }))
            }
            ServerMode::Status(code, message) => Err(Status::new(code, message)),
        }
    }

    async fn list_manifests(
        &self,
        _request: Request<ListManifestsRequest>,
    ) -> Result<Response<ListManifestsResponse>, Status> {
        Ok(Response::new(ListManifestsResponse {
            manifests: Vec::new(),
        }))
    }

    async fn get_manifest(
        &self,
        _request: Request<GetManifestRequest>,
    ) -> Result<Response<GetManifestResponse>, Status> {
        Ok(Response::new(GetManifestResponse { manifest: None }))
    }

    type ExecuteToolStreamStream = ReceiverStream<Result<ExecuteToolStreamResponse, Status>>;

    async fn execute_tool_stream(
        &self,
        _request: Request<ExecuteToolRequest>,
    ) -> Result<Response<Self::ExecuteToolStreamStream>, Status> {
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        drop(tx);
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

async fn spawn_capture(service: CapturingService) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = tonic::transport::Server::builder()
            .add_service(TentacleServiceServer::new(service))
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await;
    });
    (format!("http://{addr}"), handle)
}

fn credential() -> TentacleCallerCredential {
    TentacleCallerCredential::from_value("test-key.synthetic-secret").unwrap()
}

fn challenge_json() -> String {
    serde_json::json!({
        "request_id": "req_alpha",
        "handle": "apv_req_alpha.secret-material",
        "expires_at_ms": 1_900_000_000_000u64,
        "action_fingerprint": "sha256:abc123",
        "tool": "approval_probe",
        "critical_reason": "manifest_critical"
    })
    .to_string()
}

#[test]
fn status_mapping_is_named_and_never_echoes_handle() {
    let pending = map_rpc_status_typed(Status::failed_precondition(format!(
        "APPROVAL_PENDING: {}",
        challenge_json()
    )));
    match pending {
        TentacleExecutionError::ApprovalPending(p) => {
            assert_eq!(p.request_id, "req_alpha");
            assert_eq!(p.tool, "approval_probe");
            assert_eq!(p.critical_reason, "manifest_critical");
            assert_eq!(p.handle.as_str(), "apv_req_alpha.secret-material");
            let debug = format!("{:?}", p);
            let display_handle = format!("{}", p.handle);
            assert!(debug.contains("<redacted>"), "{debug}");
            assert!(!debug.contains("apv_req_alpha"), "{debug}");
            assert_eq!(display_handle, "<redacted>");
            assert_eq!(format!("{:?}", p.handle), "ApprovalHandle(<redacted>)");
        }
        other => panic!("expected pending, got {other:?}"),
    }

    let denied = map_rpc_status_typed(Status::permission_denied(
        "APPROVAL_DENIED: approval_denied_by_operator apv_req_alpha.secret-material trailing",
    ));
    assert_eq!(denied.code(), "tentacle_approval_denied");
    let denied_text = denied.detail_named();
    assert!(
        denied_text.contains("approval_denied_by_operator"),
        "{denied_text}"
    );
    assert!(denied_text.contains("<redacted>"), "{denied_text}");
    assert!(!denied_text.contains("apv_req_alpha"), "{denied_text}");

    let frozen = map_rpc_status_typed(Status::permission_denied(
        "EXECUTION_FROZEN: operator froze approvals",
    ));
    assert_eq!(frozen.code(), "tentacle_execution_frozen");
    assert!(frozen.detail_named().contains("operator froze approvals"));

    let unavailable = map_rpc_status_typed(Status::unavailable(
        "APPROVAL_UNAVAILABLE: approval_unavailable[reason=state_store_not_configured]",
    ));
    assert_eq!(unavailable.code(), "tentacle_approval_unavailable");

    let state = map_rpc_status_typed(Status::unavailable(
        "SECURITY_STATE_UNAVAILABLE: security state not writable",
    ));
    assert_eq!(state.code(), "tentacle_security_state_unavailable");

    let other = map_rpc_status_typed(Status::unauthenticated(
        "INVALID_TOKEN: caller authentication failed",
    ));
    match other {
        TentacleExecutionError::Other(raw) => {
            assert!(
                raw.contains("INVALID_TOKEN: caller authentication failed"),
                "{raw}"
            );
        }
        wrong => panic!("expected Other, got {wrong:?}"),
    }
    assert_eq!(
        map_rpc_status(Status::unauthenticated(
            "INVALID_TOKEN: caller authentication failed"
        )),
        "Unauthenticated: INVALID_TOKEN: caller authentication failed"
    );
}

#[test]
fn malformed_or_hostile_challenges_fail_closed_without_echoing_material() {
    let malformed = map_rpc_status_typed(Status::failed_precondition("APPROVAL_PENDING"));
    match malformed {
        TentacleExecutionError::ApprovalProtocolError { detail } => {
            assert_eq!(detail, "approval_challenge_malformed_status");
        }
        wrong => panic!("expected protocol error, got {wrong:?}"),
    }

    let bad_json_with_handle = map_rpc_status_typed(Status::failed_precondition(
        "APPROVAL_PENDING: {\"request_id\":\"req_alpha\",\"handle\":\"apv_req_alpha.secret\"",
    ));
    match bad_json_with_handle {
        TentacleExecutionError::ApprovalProtocolError { detail } => {
            assert_eq!(detail, "approval_challenge_invalid");
            assert!(!detail.contains("apv_"), "{detail}");
        }
        wrong => panic!("expected protocol error, got {wrong:?}"),
    }

    let base: serde_json::Value = serde_json::from_str(&challenge_json()).unwrap();
    let mut missing = base.clone();
    missing.as_object_mut().unwrap().remove("handle");
    let missing = map_rpc_status_typed(Status::failed_precondition(format!(
        "APPROVAL_PENDING: {missing}"
    )));
    assert_eq!(
        missing.detail_named(),
        "tentacle_approval_protocol_error: approval_challenge_invalid"
    );

    let mut extra = base.clone();
    extra["extra"] = serde_json::json!("not-allowed");
    let extra = map_rpc_status_typed(Status::failed_precondition(format!(
        "APPROVAL_PENDING: {extra}"
    )));
    assert_eq!(
        extra.detail_named(),
        "tentacle_approval_protocol_error: approval_challenge_invalid"
    );

    let cases = [
        ("request_id", serde_json::json!("bad")),
        ("handle", serde_json::json!("apv_bad handle")),
        ("action_fingerprint", serde_json::json!("")),
        ("tool", serde_json::json!(" ")),
        ("critical_reason", serde_json::json!("")),
    ];
    for (field, value) in cases {
        let mut bad = base.clone();
        bad[field] = value;
        let err = map_rpc_status_typed(Status::failed_precondition(format!(
            "APPROVAL_PENDING: {bad}"
        )));
        match err {
            TentacleExecutionError::ApprovalProtocolError { detail } => {
                assert_eq!(detail, format!("approval_challenge_invalid_field:{field}"));
                assert!(!detail.contains("apv_"), "{detail}");
            }
            wrong => panic!("expected protocol error for {field}, got {wrong:?}"),
        }
    }
}

#[tokio::test]
async fn approval_metadata_is_sent_only_on_explicit_continuation_with_auth_always_present() {
    let service = CapturingService::new();
    let (endpoint, handle) = spawn_capture(service.clone()).await;
    let adapter = GrpcTentacleAdapter::new(&endpoint, credential())
        .await
        .unwrap();

    let first = adapter
        .execute_tool_classified(
            "approval_probe",
            "{\"note\":\"alpha\"}",
            "trace-1",
            HashMap::new(),
            String::new(),
            None,
        )
        .await
        .unwrap();
    assert!(first.ok);
    let approval = ApprovalHandle::new("apv_req_alpha.secret-material");
    let second = adapter
        .execute_tool_classified(
            "approval_probe",
            "{\"note\":\"alpha\"}",
            "trace-1",
            HashMap::new(),
            String::new(),
            Some(&approval),
        )
        .await
        .unwrap();
    assert!(second.ok);
    {
        let seen = service.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(
            seen[0].authorization.as_deref(),
            Some("Bearer test-key.synthetic-secret")
        );
        assert_eq!(seen[0].approval_handle, None);
        assert_eq!(
            seen[1].authorization.as_deref(),
            Some("Bearer test-key.synthetic-secret")
        );
        assert_eq!(
            seen[1].approval_handle.as_deref(),
            Some("apv_req_alpha.secret-material")
        );
    }
    handle.abort();
}

#[tokio::test]
async fn invalid_or_empty_handle_fails_before_any_rpc() {
    let service = CapturingService::new();
    let (endpoint, handle) = spawn_capture(service.clone()).await;
    let adapter = GrpcTentacleAdapter::new(&endpoint, credential())
        .await
        .unwrap();

    let empty = ApprovalHandle::new("");
    let err = adapter
        .execute_tool_classified(
            "approval_probe",
            "{}",
            "trace",
            HashMap::new(),
            String::new(),
            Some(&empty),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err,
        TentacleExecutionError::ApprovalProtocolError {
            detail: "approval_handle_empty".to_string()
        }
    );

    let invalid = ApprovalHandle::new("apv_bad\nmetadata");
    let err = adapter
        .execute_tool_classified(
            "approval_probe",
            "{}",
            "trace",
            HashMap::new(),
            String::new(),
            Some(&invalid),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err,
        TentacleExecutionError::ApprovalProtocolError {
            detail: "approval_handle_invalid_for_metadata".to_string()
        }
    );
    assert_eq!(service.calls.load(Ordering::SeqCst), 0);
    assert!(service.seen.lock().unwrap().is_empty());
    handle.abort();
}

#[tokio::test]
async fn adapter_maps_grpc_pending_status_into_strict_typed_error() {
    let service = CapturingService::new();
    service.set_status(
        Code::FailedPrecondition,
        format!("APPROVAL_PENDING: {}", challenge_json()),
    );
    let (endpoint, handle) = spawn_capture(service.clone()).await;
    let adapter = GrpcTentacleAdapter::new(&endpoint, credential())
        .await
        .unwrap();
    let result = adapter
        .execute_tool_classified(
            "approval_probe",
            "{}",
            "trace",
            HashMap::new(),
            String::new(),
            None,
        )
        .await;
    match result {
        Err(TentacleExecutionError::ApprovalPending(p)) => {
            assert_eq!(p.request_id, "req_alpha");
        }
        other => panic!("expected pending through adapter, got {other:?}"),
    }
    handle.abort();
}
