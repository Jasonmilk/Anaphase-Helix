//! CI-144 agent-side event loop (ADR-0017 D3/D5).
//!
//! Sequence: handshake -> Manifest (first frame) -> Snapshot push loop
//! (configurable cadence) + BIND-19 heartbeat (19s) + ActionRequest handling. The clock is injected
//! (deterministic), the snapshot provider is a closure (projection only —
//! no second source of truth).

use super::{
    ActionRequest, ActionResponse, AgentEvent, CapabilityManifest, SemanticSnapshot,
    encode_frame, handshake_response,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, BufWriter}; use tokio::time::Duration;


/// Build the capability manifest for this agent (ADR-0017 D3).
/// **带状区的高度**（2026-12-10 · 禁魔法值）：默认值在此一处，可经环境覆盖。
/// 为什么收窄：过程带与输入带原来各 6 行，合计 12 行**压扁阅读区**；
/// 阅读区是主体，附属区应有上限（附录 M/N）。
fn band_rows(key: &str, default: u16) -> u16 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(default)
}

pub fn make_manifest() -> CapabilityManifest {
    use super::{Action, LayoutHints, SecurityClass};
    CapabilityManifest {
        agent_name: "anaphase-helix".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        actions: vec![
            Action { id: "status".to_string(), label: "Query current cognitive status".to_string(), security_class: SecurityClass::Normal, lease_ms: None, parameters: serde_json::json!({}) },
            Action { id: "send_message".to_string(), label: "Send a message to Helix (one cognitive period)".to_string(), security_class: SecurityClass::Normal, lease_ms: None, parameters: serde_json::json!({ "message": { "type": "string" } }) },
            Action { id: "resume_session".to_string(), label: "Open an experience (empty id = new session)".to_string(), security_class: SecurityClass::Normal, lease_ms: None, parameters: serde_json::json!({ "conversation_id": { "type": "string" }, "period_id": { "type": "string" } }) },
            Action { id: "steer_message".to_string(), label: "Steer the active Turn at the next Step".to_string(), security_class: SecurityClass::Normal, lease_ms: None, parameters: serde_json::json!({ "message": { "type": "string" } }) },
            Action { id: "set_model_preference".to_string(), label: "Set this conversation's model preference (auto/manual/group/default; effective next Turn)".to_string(), security_class: SecurityClass::Normal, lease_ms: None, parameters: serde_json::json!({ "mode": { "type": "string" }, "supplier_id": { "type": "string" }, "model_id": { "type": "string" }, "group_id": { "type": "string" }, "conversation_id": { "type": "string" } }) },
        ],
        /* **五区布局由 agent 声明**（2026-12-06）：中行横分 侧栏/主区，其下 证轨/聊天/状态。 */
        layout_hints: Some(LayoutHints {
            preferred_panels: vec!["cockpit".to_string()],
            grid: Some({
                use super::{GridDefinition, GridSlot, SlotConstraint::*}; let s = |id: &str, c: super::SlotConstraint| GridSlot { id: id.into(), constraint: c, columns: vec![] };
                GridDefinition { rows: vec![ GridSlot { id: "middle".into(), constraint: Percentage(100.0), columns: vec![s("sidebar", Percentage(25.0)), s("conversation", Percentage(75.0))] }, s("trajectory", FixedLines(band_rows("CELLRIX_PROCESS_ROWS", 4))), s("chat", FixedLines(band_rows("CELLRIX_CHAT_ROWS", 3))), ] }
            }),
        }),
    }
}

/// Run the CI-144 agent loop over arbitrary byte streams (stdio or UDS
/// halves). `snapshot` is invoked per push tick and must return the current
/// projection; `handle_action` maps an incoming ActionRequest to a response
/// (protocol layer stays business-free — extreme decoupling, ADR-0017 D5).
///
/// Returns when the peer closes the stream or a fatal protocol error occurs.
pub async fn run_loop<R, W, F, H, Fut>(
    mut reader: R,
    mut writer: W,
    snapshot: F,
    handle_action: H,
    push_interval: Duration, mut outbound: Option<tokio::sync::mpsc::UnboundedReceiver<AgentEvent>>,
) -> Result<(), String>
where
    R: AsyncReadExt + AsyncBufReadExt + Unpin,
    W: AsyncWriteExt + Unpin,
    F: Fn() -> SemanticSnapshot + Send + Sync + 'static,
    H: Fn(&ActionRequest) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ActionResponse> + Send,
{
    // 1. Handshake: read the client's CIB/1.0 header line, reply with our
    //    chosen wire format (ADR-0017 D2).
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .await
        .map_err(|e| format!("handshake read failed: {e}"))?;
    let response = handshake_response(&line)?;
    writer
        .write_all(response.as_bytes())
        .await
        .map_err(|e| format!("handshake write failed: {e}"))?;
    writer.flush().await.map_err(|e| format!("flush failed: {e}"))?;

    // 2. First frame must be the manifest.
    let manifest_frame = encode_frame(&AgentEvent::Manifest(make_manifest()))
        .map_err(|e| format!("manifest encode failed: {e}"))?;
    writer
        .write_all(&manifest_frame)
        .await
        .map_err(|e| format!("manifest write failed: {e}"))?;
    writer.flush().await.map_err(|e| format!("flush failed: {e}"))?;

    // 3+4. Single select loop: push snapshots on the tick, handle
    //    ActionRequests when a frame arrives. One task, no Send gymnastics,
    //    deterministic ordering (BIND-19 heartbeat interval constant lives
    //    at the caller; push cadence is the argument).
    let mut ticker = tokio::time::interval(push_interval); let hb_every = Duration::from_secs(super::HEARTBEAT_INTERVAL_SECS); let mut heartbeat = tokio::time::interval_at(tokio::time::Instant::now() + hb_every, hb_every);
    let mut buf: Vec<u8> = Vec::with_capacity(4096); loop {
        let mut len_buf = [0u8; 4];
        tokio::select! {
            biased;
            _ = ticker.tick() => {
                let snap = snapshot();
                let frame = match encode_frame(&AgentEvent::Snapshot(snap)) {
                    Ok(f) => f,
                    Err(e) => return Err(format!("snapshot encode failed: {e}")),
                };
                if writer.write_all(&frame).await.is_err()
                    || writer.flush().await.is_err()
                {
                    return Err("snapshot write failed".to_string());
                }
            }
            _ = heartbeat.tick() => {
                let epoch = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0); let frame = encode_frame(&AgentEvent::Heartbeat { epoch }).map_err(|e| format!("heartbeat encode failed: {e}"))?;
                if writer.write_all(&frame).await.is_err() || writer.flush().await.is_err() { return Err("heartbeat write failed".to_string()); }
            }
            ev = async { match outbound.as_mut() { Some(r) => r.recv().await, None => None } }, if outbound.is_some() => { if let Some(ev) = ev { let frame = encode_frame(&ev).map_err(|e| format!("event encode failed: {e}"))?; if writer.write_all(&frame).await.is_err() || writer.flush().await.is_err() { return Err("event write failed".to_string()); } } else { outbound = None; } }
            res = reader.read_exact(&mut len_buf) => {
                match res {
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                        return Ok(()); // peer closed cleanly
                    }
                    Err(e) => return Err(format!("frame read failed: {e}")),
                }
                let frame_len = u32::from_le_bytes(len_buf) as usize;
                buf.resize(frame_len, 0);
                reader.read_exact(&mut buf).await
                    .map_err(|e| format!("frame payload read failed: {e}"))?;
                let request: ActionRequest = match rmp_serde::from_slice(&buf) {
                    Ok(r) => r,
                    Err(e) => return Err(format!("action request decode failed: {e}")),
                };

                /* While a cognitive period is running the outer select is parked in this
                 * branch; keep the snapshot timer alive so "still working" has a wire. */
                let mut action = Box::pin(handle_action(&request));
                let response = loop {
                    tokio::select! {
                        _ = ticker.tick() => {
                            let frame = encode_frame(&AgentEvent::Snapshot(snapshot())).map_err(|e| format!("snapshot encode failed: {e}"))?;
                            writer.write_all(&frame).await.map_err(|e| format!("snapshot write failed: {e}"))?;
                            writer.flush().await.map_err(|e| format!("snapshot flush failed: {e}"))?;
                        }
                        ev = async { match outbound.as_mut() { Some(r) => r.recv().await, None => None } }, if outbound.is_some() => { if let Some(ev) = ev { let frame = encode_frame(&ev).map_err(|e| format!("event encode failed: {e}"))?; writer.write_all(&frame).await.map_err(|e| format!("event write failed: {e}"))?; writer.flush().await.map_err(|e| format!("event flush failed: {e}"))?; } else { outbound = None; } }
                        response = &mut action => break response,
                    }
                };
                if let Some(rx) = outbound.as_mut() { while let Ok(ev) = rx.try_recv() { let frame = encode_frame(&ev).map_err(|e| format!("event encode failed: {e}"))?; writer.write_all(&frame).await.map_err(|e| format!("event write failed: {e}"))?; } if writer.flush().await.is_err() { return Err("event flush failed".to_string()); } }
                let frame = match encode_frame(&response) {
                    Ok(f) => f,
                    Err(e) => return Err(format!("response encode failed: {e}")),
                };
                if writer.write_all(&frame).await.is_err()
                    || writer.flush().await.is_err()
                {
                    return Err("response write failed".to_string());
                }
            }
        }
    }
}

/// Convenience: run the loop over tokio stdin/stdout (the `--stdio` entry).
pub async fn run_stdio<F, H, Fut>(
    snapshot: F,
    handle_action: H,
    push_interval: Duration, outbound: Option<tokio::sync::mpsc::UnboundedReceiver<AgentEvent>>,
) -> Result<(), String>
where
    F: Fn() -> SemanticSnapshot + Send + Sync + 'static,
    H: Fn(&ActionRequest) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ActionResponse> + Send,
{
    let stdin = tokio::io::stdin(); let stdout = tokio::io::stdout(); let reader = BufReader::new(stdin); let writer = BufWriter::new(stdout);
    run_loop(reader, writer, snapshot, handle_action, push_interval, outbound).await
}
