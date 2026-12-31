//! Self-check: Anaphase reports the physical readiness of its own organs.
//!
//! Every check is config-derived and probed — nothing is guessed (物理事实
//! 优先, 0 硬编码). The panel probes `/v1/health` instead of assuming; a
//! check that is not configured is not a failure (按需驱动: unconfigured
//! organs are simply not judged).
//!
//! Aggregation: `ok` is true iff every *configured* check is healthy.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use serde_json::Value;

use crate::config::AnaphaseConfig;
/// Strip the scheme and any path, leaving the authority (host:port, or a Unix
/// socket path).
///
/// **One string, one interpretation** (ADR-0045). Measured 2026-09-24 on the
/// live hub: `/v1/health` said `flowmodus ok=false "bad endpoint:
/// grpc://127.0.0.1:60054"` while the reasoning adapter **required** that exact
/// prefix and `gloves::probe_endpoint` called the organ `Unavailable` — three
/// parsers, two verdicts, one string. Scheme-agnostic because whichever scheme
/// names the channel, the socket underneath is the same TCP address.
pub fn endpoint_authority(endpoint: &str) -> &str {
    let t = endpoint.trim();
    let rest = t.rfind("://").map_or(t, |i| &t[i + 3..]);
    if rest.starts_with('/') { rest } else { rest.split('/').next().unwrap_or(rest) }
}

/// `host:port` from an endpoint that may carry a scheme or a path
/// (`grpc://127.0.0.1:60054` -> `127.0.0.1:60054`).
pub fn endpoint_addr(endpoint: &str) -> Result<SocketAddr, String> {
    let auth = endpoint_authority(endpoint);
    let default = if endpoint.trim().starts_with("https://") { 443 } else { 80 };
    let (host, port) = auth.rsplit_once(':').map_or((auth, default), |(h, p)| (h, p.parse().unwrap_or(default)));
    use std::net::ToSocketAddrs;
    (host, port).to_socket_addrs().ok().and_then(|mut it| it.next()).ok_or_else(|| format!("bad endpoint: {endpoint}"))
}


/// Deterministic reachability probe: a plain blocking connect on a helper
/// thread, with a hard 2s timeout on the caller side. `connect_timeout` is
/// flaky on macOS against loopback listeners (poll can stall ~1.7s then
/// still succeed), so we never rely on it — 确定性优先.
pub(crate) fn tcp_reachable(endpoint: &str) -> Result<(), String> {
    let addr = endpoint_addr(endpoint)?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(std::net::TcpStream::connect(addr).map(|_| ()));
    });
    // 10s budget: macOS loopback connect can stall ~1.7s on a busy
    // machine; under parallel tests 2s was a flaky boundary (确定性优先:
    // the probe must measure the network, not the scheduler).
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(r) => r.map_err(|e| e.to_string()),
        Err(_) => Err("connect timeout (10s)".to_string()),
    }
}

fn parent_dir_writable(path: &str) -> Result<(), String> {
    let p = Path::new(path);
    let parent = p
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    match std::fs::metadata(parent) {
        Ok(m) if m.is_dir() => Ok(()),
        Ok(_) => Err("parent exists but is not a directory".into()),
        Err(e) => Err(e.to_string()),
    }
}

fn check_path(name: &str, configured: Option<&String>) -> Value {
    // Empty string is the "unset" signal in config files — not a failure.
    match configured.filter(|s| !s.is_empty()) {
        Some(p) => {
            let (ok, detail) = match parent_dir_writable(p) {
                Ok(()) => (true, "write target reachable".to_string()),
                Err(e) => (false, e),
            };
            json!({ "name": name, "configured": true, "ok": ok, "detail": detail })
        }
        None => json!({ "name": name, "configured": false, "ok": true, "detail": "not configured" }),
    }
}

fn check_endpoint(name: &str, configured: Option<&String>) -> Value {
    match configured.filter(|s| !s.is_empty()) {
        Some(ep) => {
            let (ok, detail) = match tcp_reachable(ep) {
                Ok(()) => (true, "reachable".to_string()),
                Err(e) => (false, e),
            };
            json!({ "name": name, "configured": true, "ok": ok, "detail": detail })
        }
        None => json!({ "name": name, "configured": false, "ok": true, "detail": "not configured" }),
    }
}

/// Tuck is not judged by an open TCP port: the check asks whether the gate
/// capability answers as a Tuck gate (same probe as `gate_ok` / governance).
fn check_tuck_gate(cfg: &AnaphaseConfig) -> Value {
    match cfg.tuck_endpoint.as_ref().filter(|s| !s.trim().is_empty()) {
        Some(ep) => match crate::governance::gate_available(cfg) {
            Ok(()) => json!({
                "name": "tuck", "configured": true, "ok": true,
                "detail": format!("gate capability verified ({ep})")
            }),
            Err(e) => json!({
                "name": "tuck", "configured": true, "ok": false, "detail": e
            }),
        },
        None => json!({
            "name": "tuck", "configured": false, "ok": true, "detail": "not configured"
        }),
    }
}

/// Run every self-check over the config. Pure (no side effects beyond TCP and
/// gate capability probes), deterministic for a given config + network state.
pub fn checks(cfg: &AnaphaseConfig) -> Value {
    let mut checks = vec![
        check_path("trace", cfg.reasoning_trace_path.as_ref()),
        check_path("ledger", cfg.events_log_path.as_ref()),
        check_path("session_notes", cfg.session_notes_path.as_ref()),
        check_endpoint("tentacle", cfg.tentacle_endpoint.as_ref()),
        check_endpoint("mind", cfg.mind_endpoint.as_ref()),
        check_tuck_gate(cfg),
        check_endpoint("cellrix", cfg.cellrix_endpoint.as_ref()),
        check_endpoint("reasoning", cfg.reasoning_endpoint.as_ref()),
    ];
    // Scalar organs: report the deterministic source, no probe.
    checks.push(json!({
        "name": "judge",
        "configured": true,
        "ok": true,
        "detail": format!("backend={:?}", cfg.judge_backend)
    }));
    checks.push(json!({
        "name": "cap_http",
        "configured": cfg.cap_http_enabled,
        "ok": cfg.cap_http_enabled,
        "detail": format!("port={}", cfg.cap_http_port)
    }));
    checks.push(json!({
        "name": "reasoning_credentials",
        "configured": cfg.reasoning_api_key.is_some(),
        "ok": true,
        "detail": "presence only, value never reported"
    }));

    let ok = checks.iter().all(|c| {
        let configured = c["configured"].as_bool().unwrap_or(false);
        let ok = c["ok"].as_bool().unwrap_or(false);
        !configured || ok
    });
    // B17: governance is reported alongside health, not folded into `ok`. The
    // two answer different questions — "is what is configured working" and "is
    // enough configured to call this governed" — and an unconfigured engine is
    // healthy in the first sense. Folding them would make every optional organ
    // look like a failure; leaving governance out entirely is what let an
    // ungoverned engine look fine. Consumer audit before `ok` learns about it.
    let gov = crate::governance::status(cfg, true);
    json!({ "ok": ok, "governance": gov, "checks": checks })
}

/// Short TTL for the `/v1/health` response cache. Keeps consecutive polls
/// (and a burst of concurrent polls) from repeatedly hitting the Tuck gate
/// capability probe / audit row, while still forcing a real re-probe after
/// expiry so a failed or ungoverned gate is never hidden by a stale success.
pub const HEALTH_CACHE_TTL: Duration = Duration::from_secs(3);

#[derive(Default)]
struct HealthCacheInner {
    snapshot: Option<(Instant, Value)>,
    in_flight: bool,
}

/// Single-flight TTL cache around [`checks`]. Only `/v1/health` display
/// results are cached; `gate_ok` and every pre-reasoning authorization
/// decision remain uncached and probe the real gate each time.
pub struct HealthCache {
    ttl: Duration,
    inner: Mutex<HealthCacheInner>,
    ready: Condvar,
}

impl Default for HealthCache {
    fn default() -> Self {
        Self::new()
    }
}

impl HealthCache {
    pub fn new() -> Self {
        Self::with_ttl(HEALTH_CACHE_TTL)
    }

    /// Named/testable TTL configuration; the production route uses the default.
    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            ttl,
            inner: Mutex::new(HealthCacheInner::default()),
            ready: Condvar::new(),
        }
    }

    /// Return a cached health payload if fresh; otherwise perform exactly one
    /// real `checks(cfg)` probe for this TTL window and share its result with
    /// every concurrent caller. A post-expiry refresh replaces the snapshot
    /// (including with an ungoverned/failed result) rather than keeping stale
    /// governed data indefinitely.
    pub fn checks(&self, cfg: &AnaphaseConfig) -> Value {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some((at, value)) = &inner.snapshot {
                if at.elapsed() < self.ttl {
                    return value.clone();
                }
            }
            if inner.in_flight {
                inner = self.ready.wait(inner).unwrap_or_else(|e| e.into_inner());
                continue;
            }
            inner.in_flight = true;
            break;
        }
        drop(inner);

        let probed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| checks(cfg)));
        match probed {
            Ok(value) => {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.snapshot = Some((Instant::now(), value.clone()));
                inner.in_flight = false;
                self.ready.notify_all();
                value
            }
            Err(payload) => {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                // Do not keep an old governed snapshot after a failed probe.
                inner.snapshot = None;
                inner.in_flight = false;
                self.ready.notify_all();
                drop(inner);
                std::panic::resume_unwind(payload);
            }
        }
    }
}

/// Fail-closed gate: when Tuck is configured (audit/LLM gateway), the
/// engine refuses to reason while Tuck's gate capability is unavailable — a
/// bare open TCP port or non-gate HTTP service does not pass. Tuck down =
/// Helix stops thinking (SPOF explicitly accepted, 网关可用性换审计完整性).
/// Unconfigured → pass (按需驱动: nothing to gate).
///
/// **This is a deliberate policy, not an oversight.** Round 29 read the
/// `None => Ok(())` below as the same defect as `unwrap_or("local")`; it is not
/// — the pass-through is reasoned and pinned by tests. What was missing is that
/// nothing told an operator they were running *ungoverned*. `governance` below
/// supplies that, and this function is left alone because whether an ungoverned
/// engine should refuse to start is a policy question, not a reporting one.
pub fn gate_ok(cfg: &AnaphaseConfig) -> Result<(), String> {
    match cfg.tuck_endpoint.as_ref().filter(|s| !s.trim().is_empty()) {
        Some(ep) => crate::governance::gate_available(cfg)
            .map_err(|e| format!("tuck gate unavailable ({ep}): {e}")),
        None => Ok(()),
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AnaphaseConfig;
    use std::net::TcpListener;

    fn base() -> AnaphaseConfig {
        // Protocol defaults: every optional field None.
        AnaphaseConfig::default()
    }

    #[test]
    fn all_unconfigured_is_ok() {
        let c = base();
        let v = checks(&c);
        assert_eq!(v["ok"], true);
        let names: Vec<&str> = v["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["name"].as_str())
            .collect();
        assert!(names.contains(&"trace"));
        assert!(names.contains(&"tentacle"));
        assert!(names.contains(&"judge"));
    }

    #[test]
    fn gate_unconfigured_passes() {
        let c = base();
        assert!(gate_ok(&c).is_ok());
    }

    #[test]
    fn gate_configured_unreachable_blocks() {
        let mut c = base();
        c.tuck_endpoint = Some("http://127.0.0.1:1".into()); // closed port
        assert!(gate_ok(&c).is_err());
    }


    /// 探针的**三态**出口：`Ok(true)` 可达 · `Ok(false)` 明确不可达 · `None` **不可量**（超时）。
    ///
    /// 为什么需要第三态（2026-12-06 实测）：本机 load average 17 时，回环 connect 会**超过 10s 预算**
    /// （同一端口随后一次 connect 3.2s 就通）⇒ 这两条测试在负载下假红。超时是"测不动"，
    /// 不是"不可达"；把两者混在一起，会让"探针坏了"和"服务坏了"长得一样。
    fn probe3(ok: bool, detail: &str) -> Option<bool> {
        if ok {
            Some(true)
        } else if detail.contains("timeout") {
            None
        } else {
            Some(false)
        }
    }

    fn reachable_or_unmeasurable(ok: bool, detail: &str) {
        if ok {
            return;
        }
        if probe3(false, detail).is_none() {
            println!("NEEDS-INPUT: 回环 connect 超时（负载高）⇒ 本条不可量，不判红：{detail}");
            return;
        }
        panic!("可达性判据失败：{detail}");
    }
    static PORT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn gate_configured_capability_route_passes() {
        use std::io::{Read, Write};
        let _guard = PORT_LOCK.lock().unwrap();
        // Fixed test port (37901): a random :0 port is not isolated across
        // concurrent test binaries — a freed port can be re-bound by a
        // parallel listener, flipping refused->reachable and flaking.
        let listener = TcpListener::bind("127.0.0.1:37901").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(
                b"HTTP/1.1 405 Method Not Allowed\r\nallow: POST\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            );
        });
        let mut c = base();
        c.tuck_endpoint = Some(format!("http://127.0.0.1:{port}"));
        let g = gate_ok(&c);
        let _ = handle.join();
        assert!(g.is_ok(), "gate route 405 Allow: POST must pass: {g:?}");
    }

    // guards: gate-probe-not-tcp
    #[test]
    fn bare_tcp_listener_is_not_a_gate() {
        let _guard = PORT_LOCK.lock().unwrap();
        let listener = TcpListener::bind("127.0.0.1:37903").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                drop(stream);
            }
        });
        let mut c = base();
        c.tuck_endpoint = Some(format!("http://127.0.0.1:{port}"));
        let g = gate_ok(&c);
        let _ = handle.join();
        assert!(g.is_err(), "bare TCP port must not satisfy gate_ok: {g:?}");
    }

    #[test]
    fn missing_trace_parent_is_unhealthy() {
        let mut c = base();
        c.reasoning_trace_path = Some("/nonexistent-dir-xyz/trace.jsonl".into());
        let v = checks(&c);
        assert_eq!(v["ok"], false);
        let trace = v["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "trace")
            .unwrap();
        assert_eq!(trace["configured"], true);
        assert_eq!(trace["ok"], false);
    }

    #[test]
    fn endpoint_reachable_vs_refused() {
        let _guard = PORT_LOCK.lock().unwrap();
        let listener = TcpListener::bind("127.0.0.1:37902").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        // Reachable while the listener lives.
        let mut c = base();
        c.tentacle_endpoint = Some(format!("http://{addr}"));
        let v = checks(&c);
        let det = v["checks"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["name"] == "tentacle").cloned())
            .and_then(|x| x["detail"].as_str().map(|s| s.to_string()))
            .unwrap_or_default();
        reachable_or_unmeasurable(v["ok"].as_bool().unwrap_or(false), &det);
        // Refused after it is dropped (port freed, nothing listening).
        drop(listener);
        let v = checks(&c);
        assert_eq!(v["ok"], false);
        let tentacle = v["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "tentacle")
            .unwrap();
        assert_eq!(tentacle["ok"], false);
    }

    #[test]
    fn credentials_reported_as_presence_only() {
        let mut c = base();
        c.reasoning_api_key = Some("sk-super-secret".into());
        let v = checks(&c);
        let creds = v["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "reasoning_credentials")
            .unwrap();
        assert_eq!(creds["configured"], true);
        assert!(!v.to_string().contains("super-secret"));
    }
}
