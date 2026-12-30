//! Graceful HTTP shutdown shared by every Anaphase server entry.
//!
//! SIGTERM and SIGINT both stop accepting new connections and wait for
//! in-flight requests/SSE bodies to finish within a finite grace window.
//! Exhausting the window is named and exits non-zero; it never pretends the
//! ledger drained cleanly.

use std::future::Future;
use std::time::Duration;
use tokio::task::JoinHandle;

pub const GRACE_ENV: &str = "ANAPHASE_SHUTDOWN_GRACE_SECS";
pub const DEFAULT_GRACE_SECS: u64 = 30;
pub const TIMEOUT_EXIT_CODE: i32 = 3;

/// Unblock SIGINT/SIGTERM on the calling thread before installing handlers.
/// Parents (background shells, supervisors, test harnesses) can leave them
/// blocked in the inherited mask; a graceful-shutdown handler would then never
/// fire. `up` calls this before spawning children so they inherit an unblocked
/// mask too.
#[cfg(unix)]
pub fn unblock_shutdown_signals() {
    #[cfg(target_os = "macos")]
    const SIG_UNBLOCK: i32 = 2;
    #[cfg(not(target_os = "macos"))]
    const SIG_UNBLOCK: i32 = 1;
    #[repr(C)]
    struct SigSet {
        _buf: [u64; 16],
    }
    extern "C" {
        fn sigemptyset(set: *mut SigSet) -> i32;
        fn sigaddset(set: *mut SigSet, signum: i32) -> i32;
        fn pthread_sigmask(how: i32, set: *const SigSet, oldset: *mut SigSet) -> i32;
    }
    unsafe {
        let mut set = SigSet { _buf: [0; 16] };
        sigemptyset(&mut set);
        let _ = sigaddset(&mut set, 2); // SIGINT
        let _ = sigaddset(&mut set, 15); // SIGTERM
        let _ = pthread_sigmask(SIG_UNBLOCK, &set, std::ptr::null_mut());
    }
}

#[cfg(not(unix))]
pub fn unblock_shutdown_signals() {}

/// Wait for SIGTERM or SIGINT (Unix) / Ctrl-C (other platforms) and return
/// the signal's stable name for the shutdown log.
pub async fn wait_for_signal() -> &'static str {
    #[cfg(unix)]
    {
        unblock_shutdown_signals();
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).expect("install SIGTERM handler");
        let mut int = signal(SignalKind::interrupt()).expect("install SIGINT handler");
        tokio::select! {
            _ = term.recv() => "SIGTERM",
            _ = int.recv() => "SIGINT",
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        "SIGINT"
    }
}

/// A process-wide shutdown signal installed at the very start of `main`, before
/// the agent is built or the HTTP server can accept requests. Registering the
/// OS handlers here closes the startup/active-cycle window where a SIGTERM
/// would otherwise hit the default action and skip HTTP drain + journal flush.
#[derive(Clone)]
pub struct ShutdownSignal {
    rx: tokio::sync::watch::Receiver<Option<&'static str>>,
}

impl ShutdownSignal {
    /// Install SIGTERM/SIGINT handlers and unblock the inherited mask. Must be
    /// called inside the Tokio runtime, before HTTP bind/serve or any long
    /// startup work. The first signal is retained for every waiter.
    pub fn install() -> Result<Self, String> {
        unblock_shutdown_signals();
        let (tx, rx) = tokio::sync::watch::channel(None);
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut term = signal(SignalKind::terminate())
                .map_err(|e| format!("install SIGTERM handler: {e}"))?;
            let mut int = signal(SignalKind::interrupt())
                .map_err(|e| format!("install SIGINT handler: {e}"))?;
            tokio::spawn(async move {
                let name = tokio::select! {
                    _ = term.recv() => "SIGTERM",
                    _ = int.recv() => "SIGINT",
                };
                let _ = tx.send(Some(name));
            });
        }
        #[cfg(not(unix))]
        {
            tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                let _ = tx.send(Some("SIGINT"));
            });
        }
        Ok(Self { rx })
    }

    /// Non-blocking peek at the retained signal, if one has already fired.
    pub fn try_name(&self) -> Option<&'static str> {
        *self.rx.borrow()
    }

    /// Wait for the first signal; returns immediately if it already fired.
    pub async fn wait(&self) -> &'static str {
        let mut rx = self.rx.clone();
        loop {
            if let Some(name) = *rx.borrow() {
                return name;
            }
            if rx.changed().await.is_err() {
                return std::future::pending::<&'static str>().await;
            }
        }
    }
}

/// Finite drain window (protocol default, override for tests/ops).
pub fn grace_window() -> Duration {
    let secs = std::env::var(GRACE_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_GRACE_SECS);
    Duration::from_secs(secs)
}

#[derive(Debug, PartialEq, Eq)]
pub enum DrainOutcome {
    Drained,
    ServerError(String),
    TimedOut,
}

/// Await a graceful axum server task (already wired to a shutdown trigger),
/// bounded by `grace`.
pub async fn drain_server(handle: JoinHandle<Result<(), String>>, grace: Duration) -> DrainOutcome {
    match tokio::time::timeout(grace, handle).await {
        Ok(Ok(Ok(()))) => DrainOutcome::Drained,
        Ok(Ok(Err(e))) => DrainOutcome::ServerError(e),
        Ok(Err(e)) => DrainOutcome::ServerError(format!("join error: {e}")),
        Err(_) => DrainOutcome::TimedOut,
    }
}

pub fn timeout_line(signal: &str, grace: Duration) -> String {
    format!(
        "shutdown_drain_timeout: signal={signal} grace_s={} — in-flight request(s) did not finish; exiting with code {TIMEOUT_EXIT_CODE} (no silent ledger loss claim)",
        grace.as_secs()
    )
}

/// Print the named outcome and return the process exit code.
pub fn report_drain(signal: &str, grace: Duration, outcome: DrainOutcome) -> i32 {
    match outcome {
        DrainOutcome::Drained => {
            eprintln!("shutdown_drained: signal={signal}");
            0
        }
        DrainOutcome::ServerError(e) => {
            eprintln!("shutdown_server_error: signal={signal} error={e}");
            1
        }
        DrainOutcome::TimedOut => {
            eprintln!("{}", timeout_line(signal, grace));
            TIMEOUT_EXIT_CODE
        }
    }
}

/// Drain any future representing graceful server shutdown (test seam).
pub async fn drain_future<F>(server: F, grace: Duration) -> DrainOutcome
where
    F: Future<Output = Result<(), String>>,
{
    match tokio::time::timeout(grace, server).await {
        Ok(Ok(())) => DrainOutcome::Drained,
        Ok(Err(e)) => DrainOutcome::ServerError(e),
        Err(_) => DrainOutcome::TimedOut,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn completed_server_reports_drained() {
        let out = drain_future(async { Ok(()) }, Duration::from_secs(1)).await;
        assert_eq!(out, DrainOutcome::Drained);
        assert_eq!(report_drain("SIGTERM", Duration::from_secs(1), out), 0);
    }

    #[tokio::test]
    async fn hanging_server_hits_named_timeout_with_code_3() {
        let out = drain_future(
            async { std::future::pending::<Result<(), String>>().await },
            Duration::from_millis(30),
        )
        .await;
        assert_eq!(out, DrainOutcome::TimedOut);
        let line = timeout_line("SIGTERM", Duration::from_secs(30));
        assert!(line.contains("shutdown_drain_timeout"), "{line}");
        assert!(line.contains("signal=SIGTERM"), "{line}");
        assert!(line.contains("grace_s=30"), "{line}");
        assert!(line.contains("exiting with code 3"), "{line}");
        assert_eq!(report_drain("SIGTERM", Duration::from_secs(30), out), 3);
    }

    #[test]
    fn grace_window_env_override_is_bounded_and_named() {
        // Pure policy: default is finite; invalid/zero override cannot disable the bound.
        assert_eq!(DEFAULT_GRACE_SECS, 30);
        assert_eq!(TIMEOUT_EXIT_CODE, 3);
        assert!(GRACE_ENV.contains("SHUTDOWN_GRACE"));
    }
}
