//! R1: named, bounded errors on the non-streaming reasoning path.
//!
//! Every fixture binds a loopback raw HTTP responder; no external model,
//! network, credential or real user data is involved. The tests pin the
//! HTTP-status-first contract and check that raw upstream bodies, headers and
//! key-shaped strings never reach the returned error text.

use anaphase::adapters::http_reasoning::HttpReasoningAdapter;
use anaphase::adapters::ReasoningAdapter;
use anaphase::config::AnaphaseConfig;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const BODY_SENTINEL: &str = "R1_ANAPHASE_BODY_SENTINEL";
const HEADER_SENTINEL: &str = "R1_ANAPHASE_HEADER_SENTINEL";
const KEY_SENTINEL: &str = "R1_ANAPHASE_KEY_SENTINEL";

fn raw_response(
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
    declared_len: Option<usize>,
) -> Vec<u8> {
    let len = declared_len.unwrap_or(body.len());
    let mut out = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: {content_type}\r\nx-upstream-secret: {HEADER_SENTINEL}\r\ncontent-length: {len}\r\nconnection: close\r\n\r\n"
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

async fn read_request(sock: &mut TcpStream) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let read = tokio::time::timeout(Duration::from_secs(2), sock.read(&mut tmp)).await;
        let Ok(Ok(n)) = read else {
            return;
        };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..head_end]);
            let content_len = head
                .lines()
                .find_map(|line| {
                    let lower = line.to_ascii_lowercase();
                    lower
                        .strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            if buf.len() >= head_end + 4 + content_len {
                return;
            }
        }
        if buf.len() > 1_048_576 {
            return;
        }
    }
}

async fn spawn_raw(response: Vec<u8>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let response = response.clone();
            tokio::spawn(async move {
                read_request(&mut sock).await;
                let _ = sock.write_all(&response).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    addr
}

fn adapter_for(addr: SocketAddr) -> HttpReasoningAdapter {
    let mut cfg = AnaphaseConfig::default();
    cfg.reasoning_endpoint = Some(format!("http://{addr}"));
    cfg.reasoning_model = Some("fake".into());
    HttpReasoningAdapter::new(&cfg, None)
}

async fn reason_error(status: u16, reason: &str, content_type: &str, body: &str) -> String {
    let upstream = spawn_raw(raw_response(
        status,
        reason,
        content_type,
        body.as_bytes(),
        None,
    ))
    .await;
    let adapter = adapter_for(upstream);
    adapter
        .reason("hi", "fake", "r1-nonstream-error")
        .await
        .unwrap_err()
}

fn assert_bounded_and_no_leak(error: &str, expected_prefix: &str) {
    assert!(
        error.starts_with(expected_prefix),
        "error {error:?} must start with {expected_prefix:?}"
    );
    for forbidden in [
        BODY_SENTINEL,
        HEADER_SENTINEL,
        KEY_SENTINEL,
        "No content in response",
    ] {
        assert!(
            !error.contains(forbidden),
            "error leaked {forbidden:?}: {error:?}"
        );
    }
    assert!(
        error.len() <= 160,
        "error text must stay short and bounded: {error:?}"
    );
}

#[tokio::test]
async fn non_2xx_json_error_body_returns_status_and_short_reason_without_body() {
    let body =
        format!("{{\"error\":{{\"message\":\"{BODY_SENTINEL}\"}},\"api_key\":\"{KEY_SENTINEL}\"}}");
    let error = reason_error(404, "Not Found", "application/json", &body).await;
    assert_eq!(error, "upstream_http_404: Not Found");
    assert_bounded_and_no_leak(&error, "upstream_http_404:");
}

#[tokio::test]
async fn non_2xx_non_json_body_returns_status_and_short_reason_without_body() {
    let body = format!("upstream exploded: {BODY_SENTINEL} {KEY_SENTINEL}");
    let error = reason_error(429, "Too Many Requests", "text/plain", &body).await;
    assert_eq!(error, "upstream_http_429: Too Many Requests");
    assert_bounded_and_no_leak(&error, "upstream_http_429:");
}

#[tokio::test]
async fn non_2xx_status_wins_even_when_body_has_success_shaped_content() {
    let body = format!("{{\"choices\":[{{\"message\":{{\"content\":\"{BODY_SENTINEL}\"}}}}]}}");
    let error = reason_error(502, "Bad Gateway", "application/json", &body).await;
    assert_eq!(error, "upstream_http_502: Bad Gateway");
    assert_bounded_and_no_leak(&error, "upstream_http_502:");
}

#[tokio::test]
async fn non_2xx_503_with_empty_body_returns_named_status_error() {
    let error = reason_error(503, "Service Unavailable", "application/json", "").await;
    assert_eq!(error, "upstream_http_503: Service Unavailable");
    assert_bounded_and_no_leak(&error, "upstream_http_503:");
}

#[tokio::test]
async fn invalid_json_2xx_returns_named_error_without_raw_body() {
    let body = format!("not-json {BODY_SENTINEL} {KEY_SENTINEL}");
    let error = reason_error(200, "OK", "application/json", &body).await;
    assert_eq!(error, "upstream_invalid_json: invalid JSON body");
    assert_bounded_and_no_leak(&error, "upstream_invalid_json:");
}

#[tokio::test]
async fn missing_content_2xx_returns_named_error() {
    for body in ["{}", "{\"choices\":[]}", "{\"choices\":[{\"message\":{}}]}"] {
        let error = reason_error(200, "OK", "application/json", body).await;
        assert_eq!(error, "upstream_missing_content: content missing");
        assert_bounded_and_no_leak(&error, "upstream_missing_content:");
    }
}

#[tokio::test]
async fn empty_content_2xx_returns_named_error() {
    let error = reason_error(
        200,
        "OK",
        "application/json",
        "{\"choices\":[{\"message\":{\"content\":\"\"}}]}",
    )
    .await;
    assert_eq!(error, "upstream_empty_content: content empty");
    assert_bounded_and_no_leak(&error, "upstream_empty_content:");
}

#[tokio::test]
async fn non_string_content_2xx_returns_named_error() {
    let error = reason_error(
        200,
        "OK",
        "application/json",
        "{\"choices\":[{\"message\":{\"content\":null}}]}",
    )
    .await;
    assert_eq!(error, "upstream_invalid_content: content not a string");
    assert_bounded_and_no_leak(&error, "upstream_invalid_content:");
}

#[tokio::test]
async fn body_read_failure_returns_named_error() {
    let partial = format!("{{\"choices\":[{{\"message\":{{\"content\":\"{BODY_SENTINEL}\"}}}}");
    let upstream = spawn_raw(raw_response(
        200,
        "OK",
        "application/json",
        partial.as_bytes(),
        Some(512),
    ))
    .await;
    let adapter = adapter_for(upstream);
    let error = adapter
        .reason("hi", "fake", "r1-read-error")
        .await
        .unwrap_err();
    assert_eq!(error, "upstream_read_failed: body read failed");
    assert_bounded_and_no_leak(&error, "upstream_read_failed:");
}

#[tokio::test]
async fn success_path_keeps_content_and_captures_usage() {
    let body = r#"{"model":"m","choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":11,"completion_tokens":3}}"#;
    let upstream = spawn_raw(raw_response(
        200,
        "OK",
        "application/json",
        body.as_bytes(),
        None,
    ))
    .await;
    let adapter = adapter_for(upstream);
    assert_eq!(
        adapter.reason("hi", "fake", "r1-success").await.unwrap(),
        "ok"
    );
    let meta = adapter.last_meta();
    assert_eq!(meta.model.as_deref(), Some("m"));
    assert_eq!(
        meta.usage
            .expect("usage still captured on success")
            .prompt_tokens,
        11
    );
}
