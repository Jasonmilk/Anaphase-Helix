//! `/v1/health` probe cache contract: short TTL, single-flight concurrency,
//! re-probe after expiry, fail-closed on gate failure, and uncached `gate_ok`.
//! Uses a local Tuck-shaped stub that counts gate GET/POST probes and writes
//! one audit row per accepted authenticated-capability probe.

use anaphase::config::AnaphaseConfig;
use anaphase::health::{gate_ok, HealthCache};
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

struct TuckStub {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    fail: Arc<AtomicBool>,
    delay_ms: Arc<AtomicU64>,
    gets: Arc<AtomicUsize>,
    posts: Arc<AtomicUsize>,
    audit: PathBuf,
    handle: Option<thread::JoinHandle<()>>,
}

impl TuckStub {
    fn start(audit: PathBuf) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let fail = Arc::new(AtomicBool::new(false));
        let delay_ms = Arc::new(AtomicU64::new(0));
        let gets = Arc::new(AtomicUsize::new(0));
        let posts = Arc::new(AtomicUsize::new(0));
        let stop_t = stop.clone();
        let fail_t = fail.clone();
        let delay_t = delay_ms.clone();
        let gets_t = gets.clone();
        let posts_t = posts.clone();
        let audit_t = audit.clone();
        let handle = thread::spawn(move || {
            while !stop_t.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        handle_conn(stream, &fail_t, &delay_t, &gets_t, &posts_t, &audit_t);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            addr,
            stop,
            fail,
            delay_ms,
            gets,
            posts,
            audit,
            handle: Some(handle),
        }
    }

    fn endpoint(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn get_count(&self) -> usize {
        self.gets.load(Ordering::SeqCst)
    }

    fn post_count(&self) -> usize {
        self.posts.load(Ordering::SeqCst)
    }

    fn audit_lines(&self) -> usize {
        std::fs::read_to_string(&self.audit)
            .unwrap_or_default()
            .lines()
            .count()
    }

    fn set_fail(&self, fail: bool) {
        self.fail.store(fail, Ordering::SeqCst);
    }

    fn set_delay_ms(&self, ms: u64) {
        self.delay_ms.store(ms, Ordering::SeqCst);
    }
}

impl Drop for TuckStub {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_conn(
    mut stream: TcpStream,
    fail: &Arc<AtomicBool>,
    delay_ms: &Arc<AtomicU64>,
    gets: &Arc<AtomicUsize>,
    posts: &Arc<AtomicUsize>,
    audit: &Path,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                    let cl = head
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                        .and_then(|l| l.split_once(':'))
                        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if buf.len() >= pos + 4 + cl {
                        break;
                    }
                }
            }
            Err(_) => break,
        }
        if buf.len() > 1_000_000 {
            break;
        }
    }
    let req = String::from_utf8_lossy(&buf).to_string();
    let first = req.lines().next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    let is_gate = path == "/v1/security/gate";
    if method == "GET" && is_gate {
        gets.fetch_add(1, Ordering::SeqCst);
    }
    let (status, extra, body) = if method == "GET" {
        if is_gate {
            (405, "Allow: POST\r\n", String::new())
        } else {
            (404, "", r#"{"error":"not found"}"#.to_string())
        }
    } else if method == "POST" && is_gate {
        posts.fetch_add(1, Ordering::SeqCst);
        let delay = delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            thread::sleep(Duration::from_millis(delay));
        }
        if fail.load(Ordering::SeqCst) {
            (503, "", r#"{"error":{"type":"unavailable"}}"#.to_string())
        } else {
            if let Some(parent) = audit.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(audit) {
                let _ = f.write_all(b"{\"probe\":true}\n");
            }
            (200, "", r#"{"decision":"pass","reason":"stub pass"}"#.to_string())
        }
    } else {
        (404, "", r#"{"error":"not found"}"#.to_string())
    };
    let reason = match status {
        200 => "OK",
        405 => "Method Not Allowed",
        503 => "Service Unavailable",
        _ => "Not Found",
    };
    let _ = stream.write_all(format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ).as_bytes());
}

fn fixture(tag: &str) -> (PathBuf, AnaphaseConfig, TuckStub) {
    let dir = std::env::temp_dir().join(format!(
        "anaphase-health-cache-{tag}-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let audit = dir.join("audit.chain");
    let cfg_path = dir.join("tuck.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[gateway]\nenabled = true\nupstream = \"http://127.0.0.1:9/v1\"\naudit_path = \"{}\"\n",
            audit.display()
        ),
    )
    .unwrap();
    let stub = TuckStub::start(audit);
    let cfg = AnaphaseConfig {
        tuck_endpoint: Some(stub.endpoint()),
        tuck_config_path: Some(cfg_path.to_string_lossy().to_string()),
        ..Default::default()
    };
    (dir, cfg, stub)
}

fn top_level_keys(v: &Value) -> Vec<String> {
    let mut keys: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

#[test]
fn health_cache_collapses_ttl_and_reprobes_after_expiry_and_on_failure() {
    let (dir, cfg, stub) = fixture("ttl");
    let cache = HealthCache::with_ttl(Duration::from_millis(250));

    let first = cache.checks(&cfg);
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["governance"]["state"], "governed", "{first}");
    assert_eq!(stub.post_count(), 1, "one authenticated gate probe for the first snapshot");
    assert_eq!(stub.audit_lines(), 1, "one probe audit row for the first snapshot");
    assert_eq!(stub.get_count(), 2, "check_tuck_gate + governance route probe once each");
    assert_eq!(top_level_keys(&first), vec!["checks", "governance", "ok"], "external JSON keys must stay unchanged");

    for _ in 0..4 {
        let again = cache.checks(&cfg);
        assert_eq!(again["governance"]["state"], "governed", "{again}");
    }
    assert_eq!(stub.post_count(), 1, "TTL window must reuse cached result (<=1 auth probe)");
    assert_eq!(stub.audit_lines(), 1, "TTL window must not append more audit rows");
    assert_eq!(stub.get_count(), 2, "TTL window must not probe route again");

    thread::sleep(Duration::from_millis(320));
    let refreshed = cache.checks(&cfg);
    assert_eq!(refreshed["governance"]["state"], "governed", "{refreshed}");
    assert_eq!(stub.post_count(), 2, "expired TTL must trigger a real re-probe");
    assert_eq!(stub.audit_lines(), 2, "expired TTL must append a fresh audit row");

    // A failing stub after TTL must replace (not hide behind) the old governed snapshot.
    stub.set_fail(true);
    thread::sleep(Duration::from_millis(320));
    let failed = cache.checks(&cfg);
    assert_eq!(
        failed["governance"]["state"], "ungoverned",
        "stub failure after TTL must replace the cached governed state: {failed}"
    );
    assert_eq!(top_level_keys(&failed), vec!["checks", "governance", "ok"]);
    let audits_after_failure = stub.audit_lines();
    assert_eq!(audits_after_failure, 2, "failed gate probe writes no audit row");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn concurrent_cold_requests_merge_into_one_probe() {
    let (dir, cfg, stub) = fixture("concurrent");
    stub.set_delay_ms(150);
    let cache = Arc::new(HealthCache::with_ttl(Duration::from_secs(5)));
    let workers = 8;
    let barrier = Arc::new(Barrier::new(workers + 1));
    let cfg = Arc::new(cfg);
    let mut handles = Vec::new();
    for _ in 0..workers {
        let cache = cache.clone();
        let cfg = cfg.clone();
        let barrier = barrier.clone();
        handles.push(thread::spawn(move || {
            barrier.wait();
            cache.checks(&cfg)
        }));
    }
    barrier.wait();
    for h in handles {
        let value = h.join().unwrap();
        assert_eq!(value["ok"], true, "{value}");
        assert_eq!(value["governance"]["state"], "governed", "{value}");
        assert_eq!(top_level_keys(&value), vec!["checks", "governance", "ok"]);
    }
    assert_eq!(stub.post_count(), 1, "concurrent requests must share one authenticated gate probe");
    assert_eq!(stub.audit_lines(), 1, "concurrent requests must share one audit row");
    assert_eq!(stub.get_count(), 2, "concurrent requests must share one route probe per check stage");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn gate_ok_remains_uncached_and_probes_every_call() {
    let (dir, cfg, stub) = fixture("gate-ok");
    let cache = HealthCache::with_ttl(Duration::from_secs(30));
    let health = cache.checks(&cfg);
    assert_eq!(health["governance"]["state"], "governed", "{health}");
    let before = stub.get_count();
    gate_ok(&cfg).expect("first gate_ok probe");
    gate_ok(&cfg).expect("second gate_ok probe");
    assert_eq!(stub.get_count() - before, 2, "gate_ok must probe the real route on every call, never the health cache");
    let _ = std::fs::remove_dir_all(&dir);
}
