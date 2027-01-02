// Shared test helpers for M1 integration tests.
// Replicates the mind_integration.rs mock-server pattern for the Tentacle v1 protocol.
// English comments only (project convention).
//
// Each integration-test target compiles this module independently, so items
// unused by one target would otherwise warn as dead_code — allow them here.
#![allow(dead_code)]

use anaphase::adapters::ReasoningAdapter;
use anaphase::adapters::tentacle::TentacleCallerCredential;
use anaphase::tentacle_api::tentacle_service_server::{TentacleService, TentacleServiceServer};
use anaphase::tentacle_api::{
    ExecuteToolRequest, ExecuteToolResponse, ExecuteToolStreamResponse, GetManifestRequest,
    GetManifestResponse, ListManifestsRequest, ListManifestsResponse, ManifestIndex,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::{Request, Response, Status};

/// Per-test-process synthetic caller credential; never a real secret and never
/// written to the repository.
pub fn tentacle_caller_key_value() -> &'static str {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    static CRED: OnceLock<String> = OnceLock::new();
    CRED.get_or_init(|| {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        format!("anaphase-test.synthetic-{}-{}-{}", std::process::id(), nanos, seq)
    })
    .as_str()
}

pub fn tentacle_credential() -> TentacleCallerCredential {
    TentacleCallerCredential::from_value(tentacle_caller_key_value()).expect("synthetic test credential")
}

fn require_caller_auth<T>(request: &Request<T>) -> Result<(), Status> {
    let expected = format!("Bearer {}", tentacle_caller_key_value());
    match request.metadata().get("authorization").and_then(|v| v.to_str().ok()) {
        Some(got) if got == expected => Ok(()),
        _ => Err(Status::unauthenticated("INVALID_TOKEN: caller authentication failed")),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Captures every ExecuteTool trace_id that reaches the mock (wire-layer assertion).
#[derive(Clone, Default)]
pub struct CapturedTraceIds(Arc<Mutex<Vec<String>>>);

impl CapturedTraceIds {
    pub fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// Captures every `seen_entropy_bloom` fingerprint that reaches the mock
/// (ADR-0007 D'-1 replay-guard wire-layer assertion).
#[derive(Clone, Default)]
pub struct CapturedBloom(Arc<Mutex<Vec<String>>>);

impl CapturedBloom {
    pub fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// Captures every identity_labels map that reaches the mock Tentacle (wire-layer assertion).
#[derive(Clone, Default)]
pub struct CapturedIdentityLabels(Arc<Mutex<Vec<HashMap<String, String>>>>);

impl CapturedIdentityLabels {
    pub fn all(&self) -> Vec<HashMap<String, String>> {
        self.0.lock().unwrap().clone()
    }
}

/// Mock Tentacle service. ExecuteTool returns a preset JSON payload keyed by tool
/// name, or an explicit failure for tools registered via `with_failing_tool`.
#[derive(Clone, Default)]
pub struct MockTentacle {
    tool_data: Arc<Mutex<HashMap<String, String>>>,
    failing_tools: Arc<Mutex<HashMap<String, String>>>,
    manifests: Arc<Mutex<Vec<ManifestIndex>>>,
    manifest_calls: Arc<Mutex<usize>>,
    pub captured_trace_ids: CapturedTraceIds,
    pub captured_bloom: CapturedBloom,
    pub captured_identity_labels: CapturedIdentityLabels,
}

impl MockTentacle {
    /// 克隆一个"仍能观察捕获"的副本，供测试在**把 mock 交给 pipeline 之后**继续读它。
    /// （CapturedTraceIds 内部是 Arc ⇒ 克隆是同一个观测点，不是副本。）
    pub fn clone_for_capture(&self) -> Self {
        Self {
            tool_data: self.tool_data.clone(),
            failing_tools: self.failing_tools.clone(),
            manifests: self.manifests.clone(),
            manifest_calls: self.manifest_calls.clone(),
            captured_trace_ids: self.captured_trace_ids.clone(),
            captured_bloom: self.captured_bloom.clone(),
            captured_identity_labels: self.captured_identity_labels.clone(),
        }
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Register a preset response payload (JSON string) for a tool name.
    pub fn with_tool(self, tool: &str, data: &str) -> Self {
        self.tool_data
            .lock()
            .unwrap()
            .insert(tool.to_string(), data.to_string());
        self
    }

    /// Declare a Tentacle manifest entry returned by ListManifests.
    pub fn with_manifest(self, name: &str, description: &str, params: &[&str], tags: &[&str]) -> Self {
        self.manifests.lock().unwrap().push(ManifestIndex {
            name: name.to_string(),
            description: description.to_string(),
            version: "test".to_string(),
            security_level: "normal".to_string(),
            parameter_names: params.iter().map(|s| s.to_string()).collect(),
            tags: tags.iter().map(|s| s.to_string()).collect(),
        });
        self
    }

    /// Number of ListManifests probes received (wire-layer zero-side-effect check).
    pub fn manifest_calls(&self) -> usize {
        *self.manifest_calls.lock().unwrap()
    }

    /// Register a tool that responds with `ok=false` and the given error message.
    pub fn with_failing_tool(self, tool: &str, error: &str) -> Self {
        self.failing_tools
            .lock()
            .unwrap()
            .insert(tool.to_string(), error.to_string());
        self
    }
}

/// Reasoning stub emitting a fixed structured output (candidate-E protocol,
/// ADR-0005). Used by run_cycle <-> pipeline integration tests and live e2e.
pub struct StructuredReasoning {
    pub output: String,
}

#[async_trait::async_trait]
impl ReasoningAdapter for StructuredReasoning {
    async fn reason(&self, _prompt: &str, _model: &str, _trace_id: &str) -> Result<String, String> {
        Ok(self.output.clone())
    }
}

#[tonic::async_trait]
impl TentacleService for MockTentacle {
    async fn execute_tool(
        &self,
        request: Request<ExecuteToolRequest>,
    ) -> Result<Response<ExecuteToolResponse>, Status> {
        require_caller_auth(&request)?;
        let req = request.into_inner();
        self.captured_trace_ids.0.lock().unwrap().push(req.trace_id.clone());
        self.captured_bloom.0.lock().unwrap().push(req.seen_entropy_bloom.clone());
        self.captured_identity_labels.0.lock().unwrap().push(req.identity_labels.clone());
        if let Some(err) = self.failing_tools.lock().unwrap().get(&req.tool).cloned() {
            return Ok(Response::new(ExecuteToolResponse {
                ok: false,
                data: String::new(),
                error: err,
                stop_reason: None,
                duration_ms: 1,
            }));
        }
        let data = self
            .tool_data
            .lock()
            .unwrap()
            .get(&req.tool)
            .cloned()
            .unwrap_or_else(|| "{}".to_string());
        Ok(Response::new(ExecuteToolResponse {
            ok: true,
            data,
            error: String::new(),
            stop_reason: None,
            duration_ms: 1,
        }))
    }

    async fn list_manifests(
        &self,
        request: Request<ListManifestsRequest>,
    ) -> Result<Response<ListManifestsResponse>, Status> {
        require_caller_auth(&request)?;
        *self.manifest_calls.lock().unwrap() += 1;
        Ok(Response::new(ListManifestsResponse {
            manifests: self.manifests.lock().unwrap().clone(),
        }))
    }

    async fn get_manifest(
        &self,
        request: Request<GetManifestRequest>,
    ) -> Result<Response<GetManifestResponse>, Status> {
        require_caller_auth(&request)?;
        Ok(Response::new(GetManifestResponse { manifest: None }))
    }

    type ExecuteToolStreamStream =
        ReceiverStream<Result<ExecuteToolStreamResponse, Status>>;

    async fn execute_tool_stream(
        &self,
        request: Request<ExecuteToolRequest>,
    ) -> Result<Response<Self::ExecuteToolStreamStream>, Status> {
        require_caller_auth(&request)?;
        // M1 does not exercise streaming; return an empty stream (never panics).
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        drop(tx);
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

/// ★ K25 根因修复（2026-10-09）：把 mock 的 shutdown 发送端**持到测试二进制结束**。
///
/// 为什么必须有它：`spawn_mock_tentacle` 返回的 sending 端一旦被 drop，oneshot 接收端就
/// **立即** resolve ⇒ `serve_with_incoming_shutdown` 收到停机信号 ⇒ 服务器**停止 accept**
/// （已建连接仍可服务、但会被 tear down）⇒ 之后唯一过网的阶段（s3 execute_calls）在传输层失败。
/// 而 `_tx` 的下划线只表示"我不打算用它"，**不阻止它在函数返回时被 drop** —— 这就是真因。
///
/// 语义选择（有意）：**"活到我用完"**，而不是 `std::mem::forget` 的"永不关"——名字即意图。
/// 判据（本轮实测）：修复前 `--test run_cycle_pipeline` 20 次约 25–28 个失败（~95% 红）；
/// 修复后并行 20/20、串行 20/20 全绿；删掉调用 ⇒ 8 次立刻回到 36 个失败。
///
/// ⚠️ **新增调用者必须持有它**（`tests/stage_events.rs` 曾漏这一处 ⇒ 同名间歇红）。
pub fn keep_mock_alive(tx: tokio::sync::oneshot::Sender<()>) {
    use std::sync::{Mutex, OnceLock};
    static LIVE: OnceLock<Mutex<Vec<tokio::sync::oneshot::Sender<()>>>> = OnceLock::new();
    LIVE.get_or_init(|| Mutex::new(Vec::new())).lock().unwrap().push(tx);
}

/// ★ K25（2026-10-09）：让测试里的日志**不再静音**。
///
/// 根因排查时我用 `grep 'Pipeline execution failed'` 得到 0 次，并把它当成"该分支未走"的证据 ——
/// **那是无效推理**：`tracing_subscriber::fmt::init()` 只出现在 `src/main.rs`，
/// **测试二进制里根本没有订阅者**，所以任何 `warn!`/`info!` 都不输出。
/// ⇒ 正确的兑现不是"记住仪器可能静音"，而是**让仪器不再静音**（幂等，可重复调用）。
pub fn init_logs() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_max_level(tracing::Level::INFO)
        .try_init();
}

/// Spawn the mock Tentacle server on an ephemeral port.
/// Returns (endpoint, captured_trace_ids, shutdown_tx, join_handle)
/// following the mind_integration pattern.
pub async fn spawn_mock_tentacle(
    mock: MockTentacle,
) -> (
    String,
    CapturedTraceIds,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = mock.captured_trace_ids.clone();
    let svc = TentacleServiceServer::new(mock);
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::spawn(async move {

        let result = tonic::transport::Server::builder()
            .add_service(svc)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await;
        // ★ K25 / H5（2026-10-09）：原本这里是 `.unwrap()`，而调用方把 JoinHandle 丢成 `_handle`
        //   ⇒ 该任务一旦 panic，**没有任何人看得见**（无声死亡），而受害者症状正是"工具调用没有执行"。
        //   ⇒ 改为具名打印：错误不再被吞，是否真发生由此可测（先出声，再判定）。
        if let Err(e) = result {
            eprintln!("[K25-H5] mock tentacle server 退出（此前会被静默吞掉）: {e}");
        }
    });
    /* ★ K25（2026-10-09）第 3 件尾巴：把"死亡无人知晓"一笔清掉。
     * 原先返回 `handle`，调用方多写成 `_handle` ⇒ 服务器任务若 panic 或异常结束，
     * **没有任何人知道**（H5 的沉默形态）。这里在**源头**加一个看守者：
     * 由它 await 真 handle 并**具名打印**异常结束——包括 panic（JoinError::is_panic）。
     * 返回给调用方的是看守者的 handle；调用方丢弃它也无妨（任务会继续跑完）。 */
    let watched = handle;
    // ★ 返回给调用方的**是看守者的** handle：调用方丢弃它也无妨（看守者会跑完），
    //   **与本 ADR 修的 `_handle` 不是同类问题** —— 那个丢的是"真任务的唯一见证人"，
    //   这个丢的是"见证人的收据"（见证人自己已经在跑了）。
    let handle = tokio::spawn(async move {
        if let Err(e) = watched.await {
            // ★ 哨兵自己不能是哑巴：用 tracing 而不是 eprintln。
            //   eprintln 在 CI 的默认输出里往往等于没有；而 `common::init_logs()` 已装好
            //   subscriber ⇒ warn! 会走同一条可被采集的通道（静音仪器不能当证据的正向兑现）。
            tracing::warn!("mock tentacle 任务异常结束: {e}（panic={}）", e.is_panic());
        }
    });
    (format!("http://{}", addr), captured, shutdown_tx, handle)
}

/// Reserve a free TCP port, then hand it to the real tentacle binary.
pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("free port")
}

/// RAII-owned temporary Tentacle caller-keys file for tests.
pub struct TestCallerKeysFile {
    path: std::path::PathBuf,
}

impl std::ops::Deref for TestCallerKeysFile {
    type Target = std::path::Path;
    fn deref(&self) -> &std::path::Path {
        &self.path
    }
}

impl AsRef<std::path::Path> for TestCallerKeysFile {
    fn as_ref(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TestCallerKeysFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Write a temporary Tentacle `--caller-keys` file matching the synthetic test
/// credential. The file contains only the SHA-256 (never the secret).
pub fn write_test_caller_keys_file() -> TestCallerKeysFile {
    let secret = tentacle_caller_key_value()
        .split_once('.')
        .expect("synthetic credential format")
        .1;
    let key_path = std::env::temp_dir().join(format!(
        "anaphase-test-tentacle-keys-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let key_body = format!(
        r#"{{"service":"tentacle","keys":[{{"key_id":"anaphase-test","principal":"anaphase-common-tests","key_sha256":"{}","allowed_scopes":["manifest:read","execute"]}}]}}"#,
        sha256_hex(secret.as_bytes())
    );
    std::fs::write(&key_path, key_body).expect("write test caller keys file");
    TestCallerKeysFile { path: key_path }
}

/// Real tentacle child plus the caller-keys file it owns; Drop kills/reaps and
/// removes the temporary key file even when a test panics.
pub struct TentacleChild {
    child: std::process::Child,
    _keys: TestCallerKeysFile,
}

impl std::ops::Deref for TentacleChild {
    type Target = std::process::Child;
    fn deref(&self) -> &std::process::Child {
        &self.child
    }
}

impl std::ops::DerefMut for TentacleChild {
    fn deref_mut(&mut self) -> &mut std::process::Child {
        &mut self.child
    }
}

impl Drop for TentacleChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Spawn the real tentacle binary as a gRPC server over the fixtures dir.
/// Override the binary path with TENTACLE_BIN if the default relative path
/// (`../helix-tentacle/target/debug/tentacle`) is not correct.
pub fn spawn_real_tentacle(port: u16) -> TentacleChild {
    let bin = std::env::var("TENTACLE_BIN").unwrap_or_else(|_| {
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../helix-tentacle/target/debug/tentacle"
        )
        .to_string()
    });
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/../helix-tentacle/fixtures");
    let key_path = write_test_caller_keys_file();
    let child = std::process::Command::new(&bin)
        .args([
            "--transport",
            "grpc",
            "--plugins-dir",
            fixtures,
            "--grpc-port",
            &port.to_string(),
            "--caller-keys",
            key_path.to_str().expect("key path UTF-8"),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap_or_else(|e| {
            panic!(
                "spawn real tentacle failed ({e}) — build it first with \
                 `cargo build -p tentacle` in ../helix-tentacle, or set TENTACLE_BIN"
            )
        });
    TentacleChild {
        child,
        _keys: key_path,
    }
}

/// Poll until the gRPC endpoint accepts a client, then return the adapter.
pub async fn connect_tentacle(
    endpoint: &str,
) -> anaphase::adapters::tentacle::GrpcTentacleAdapter {
    for _ in 0..60 {
        if let Ok(a) = anaphase::adapters::tentacle::GrpcTentacleAdapter::new(
            endpoint,
            tentacle_credential(),
        )
        .await
        {
            return a;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("tentacle gRPC server not ready at {endpoint}");
}

/// ADR-0048 D1 + ADR-0041 §7.5: the cross-source join key is a PER-RUN identity
/// (`run-<digest>-p<16hex>`), so a byte-level replay comparison must compare the BODY and
/// normalise the identity out. Normalising alone would be decoration — every caller ALSO
/// asserts the two identities differ, which is the property B18 exists to create; with the
/// old digest key those two assertions could not both hold, so this pair is the contract.
pub fn normalise_period_ids(s: &str) -> String {
    fn flush(out: &mut String, tok: &mut String) {
        if anaphase::session_events::is_period_id(tok) {
            out.push_str("<PERIOD>");
        } else {
            out.push_str(tok);
        }
        tok.clear();
    }
    let mut out = String::with_capacity(s.len());
    let mut tok = String::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            tok.push(ch);
        } else {
            flush(&mut out, &mut tok);
            out.push(ch);
        }
    }
    flush(&mut out, &mut tok);
    out
}
