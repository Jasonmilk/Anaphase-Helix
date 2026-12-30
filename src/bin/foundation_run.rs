//! Real CLI entry for the kernel+runtime foundation slice. It wires the
//! existing gRPC/HTTP adapters and writes only through the kernel journal.
//! Local test doubles are supplied by the caller via endpoints; this binary
//! never claims a live service is present.

use anaphase::adapters::http_reasoning::HttpReasoningAdapter;
use anaphase::adapters::mind::GrpcMindAdapter;
use anaphase::adapters::tentacle::{GrpcTentacleAdapter, TentacleCallerCredential};
use anaphase::config::AnaphaseConfig;
use anaphase::kernel::JobStatus;
use anaphase::ledger::Clock;
use anaphase::runtime::{FoundationRuntime, TaskRequest, TentacleAction};
use anaphase::trace::Redaction;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

struct WallClock;
impl Clock for WallClock {
    fn now(&self) -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
    }
}

struct Args {
    session_events_dir: PathBuf,
    mind_endpoint: String,
    tentacle_endpoint: String,
    reasoning_endpoint: String,
    model: String,
    input: String,
    identity_json: Option<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut session_events_dir = None;
    let mut mind_endpoint = None;
    let mut tentacle_endpoint = None;
    let mut reasoning_endpoint = None;
    let mut model = "foundation".to_string();
    let mut input = None;
    let mut identity_json = None;
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut take = || args.next().ok_or_else(|| format!("missing value for {flag}"));
        match flag.as_str() {
            "--session-events-dir" => session_events_dir = Some(PathBuf::from(take()?)),
            "--mind-endpoint" => mind_endpoint = Some(take()?),
            "--tentacle-endpoint" => tentacle_endpoint = Some(take()?),
            "--reasoning-endpoint" => reasoning_endpoint = Some(take()?),
            "--model" => model = take()?,
            "--input" => input = Some(take()?),
            "--identity-json" => identity_json = Some(take()?),
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Args {
        session_events_dir: session_events_dir.ok_or("--session-events-dir is required")?,
        mind_endpoint: mind_endpoint.ok_or("--mind-endpoint is required")?,
        tentacle_endpoint: tentacle_endpoint.ok_or("--tentacle-endpoint is required")?,
        reasoning_endpoint: reasoning_endpoint.ok_or("--reasoning-endpoint is required")?,
        model,
        input: input.ok_or("--input is required")?,
        identity_json,
    })
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("foundation_run error: {e}");
        std::process::exit(2);
    }
}

async fn run() -> Result<(), String> {
    let args = parse_args()?;
    let tentacle_credential = TentacleCallerCredential::from_env()
        .map_err(|e| format!("tentacle caller key: {e}"))?;
    let labels: BTreeMap<String, String> = match &args.identity_json {
        Some(raw) => serde_json::from_str(raw).map_err(|e| format!("--identity-json: {e}"))?,
        None => BTreeMap::new(),
    };
    let mut cfg = AnaphaseConfig::default();
    cfg.reasoning_endpoint = Some(args.reasoning_endpoint.clone());
    cfg.reasoning_model = Some(args.model.clone());
    let mind = GrpcMindAdapter::new(&args.mind_endpoint, Default::default())
        .await
        .map_err(|e| format!("connect mind: {e}"))?;
    let reason = HttpReasoningAdapter::new(&cfg, None);
    let tentacle = GrpcTentacleAdapter::new(&args.tentacle_endpoint, tentacle_credential)
        .await
        .map_err(|e| format!("connect tentacle: {e}"))?;
    let runtime = FoundationRuntime::new(
        Arc::new(mind),
        Arc::new(reason),
        Arc::new(TentacleAction::new(tentacle)),
        args.session_events_dir,
        Redaction::new(vec![]),
        Arc::new(WallClock),
        labels,
    );
    let report = runtime
        .run_task(TaskRequest { input: args.input })
        .await
        .map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    println!("{json}");
    if report.status != JobStatus::Completed {
        std::process::exit(1);
    }
    Ok(())
}