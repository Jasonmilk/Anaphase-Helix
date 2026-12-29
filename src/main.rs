
use anaphase::adapters::*;
// New: Add direct import for HttpReasoningAdapter
use anaphase::adapters::http_reasoning::HttpReasoningAdapter;
use anaphase::run_cycle::AgentLoop;
use anaphase::lifecycle::SessionNotes;
use anaphase::reflex::ReflexArc;
use anaphase::config;
use std::sync::{Arc, Mutex};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    // Config path flag: `--config <path>` wins over env/default (DNA 11 —
    // the cockpit stdio launcher injects the same config from any cwd).
    if let Some(cfg_path) = args.windows(2).find(|w| w[0] == "--config").map(|w| w[1].clone()) {
        std::env::set_var("ANAPHASE_CONFIG", cfg_path);
    }
    if let Some(mode) = args.windows(2).find(|w| w[0] == "--runtime").map(|w| w[1].clone()) {
        std::env::set_var(anaphase::foundation_entry::RUNTIME_ENV, mode);
    }
    if let Err(e) = anaphase::foundation_entry::validate_runtime_mode() {
        eprintln!("runtime mode error: {e}");
        std::process::exit(2);
    }
    // Resource base: repo-relative paths (fixture-codex, …) must resolve
    // from the config's own directory, not the launcher cwd (TUI child).
    // Safe for the daemon too — its cwd is already the repo root.
    let cfg_abs = std::env::var("ANAPHASE_CONFIG")
        .map(|p| std::path::PathBuf::from(p))
        .unwrap_or_else(|_| std::path::PathBuf::from("config.toml"));
    if let Some(dir) = cfg_abs.parent().filter(|d| !d.as_os_str().is_empty()) {
        let _ = std::env::set_current_dir(dir);
    }
    // CI-144 stdio entry: accept both `--stdio` (native flag) and the
    // ecosystem launcher convention `--mode stdio` (Cellrix `--exec` appends
    // this pair for every stdio agent — one launch contract, every agent).
    let stdio_mode = args.iter().any(|a| a == "--stdio")
        || args.windows(2).any(|w| w[0] == "--mode" && w[1] == "stdio");

    if stdio_mode {
        run_stdio_mode().await?;
        return Ok(());
    }

    // O-5 (ADR-0023): demo-task source — CLI `--input` wins, then config
    // `smoke_input`, then this protocol default (no literal at the call site;
    // DNA principle 11). Demo task: exercises the six-stage pipeline with a
    // deterministic arithmetic job.
    const DEFAULT_SMOKE_INPUT: &str = "Calculate 2 to the power of 10";
    let cli_input = args
        .windows(2)
        .find(|w| w[0] == "--input")
        .map(|w| w[1].clone());

    tracing_subscriber::fmt::init();
    let config = config::load_config()?;

    let built = build_agent(&config).await;
    let mut agent = built.agent;
    let shared_events = built.events;
    // Yes, no default startup cycle. Hiding only `session_events_dir` was not
    // enough: the old smoke path still wrote `memory.remember(...)` (L3) and
    // could wake/consolidate, so every daemon boot leaked a synthetic
    // "Calculate 2 to the power of 10" memory whose session was gone. Only an
    // explicit `--input` or explicit config `smoke_input` may run a demo turn.
    let has_explicit_demo_input =
        explicit_demo_input_requested(cli_input.as_deref(), config.anaphase.smoke_input.as_deref());
    if cli_input.is_none() { agent.session_events_dir = None; }

    // Candidate G-T2: shared snapshot projection (None = HTTP disabled).
    // The endpoint serves it; the loop refreshes it after each cycle.
    let mut shared_snapshot: Option<Arc<Mutex<Option<anaphase::run_cycle::AgentSnapshot>>>> = None;

    if config.anaphase.cap_http_enabled && !stdio_mode {
        /// **事实单源**（K14 · 2026-12-16）：会话事件 limit 的缺省值只写一处（原两处各写 50，无主）。
const DEFAULT_SESSION_EVENTS_LIMIT: usize = 50;

/// 事实单源（K14 · 2026-12-16）：会话事件 limit 缺省值只写一处。

use axum::{
            Router,
            middleware,
            routing::{get, post},
            extract::State,
            Json,
        };
        use std::sync::{Arc, Mutex};

        let shared: Arc<Mutex<Option<anaphase::run_cycle::AgentSnapshot>>> =
            Arc::new(Mutex::new(None));
        shared_snapshot = Some(shared.clone());

        // One-to-one binding (2026-09-07): Anaphase is the challenger. The
        // state lives here for the server's lifetime; the identity persists
        // to ~/.cellrix/anaphase-identity.json (0600) on confirm.
        let bind_state: Arc<Mutex<anaphase::bind::BindState>> =
            Arc::new(Mutex::new(anaphase::bind::BindState::default()));
        anaphase::bind::load(&config.anaphase, &bind_state);
        if bind_state.lock().unwrap().device.is_some() {
            println!("  bound: device {} (one-to-one, HMAC challenge-response)",
                bind_state.lock().unwrap().device.as_ref().unwrap().device_id);
        } else {
            println!("  bound: no — /v1/bind/start to bind your human (HITL)");
        }

        use axum::extract::Query;
        use std::collections::HashMap;

let app = Router::new().route("/v1/lodestone", get({ let mem = agent.memory.clone(); move |Query(params): Query<HashMap<String, String>>| { let mem = mem.clone(); async move { let card = params.get("card").cloned().unwrap_or_default(); let out = if card.is_empty() { match mem.lodestone(&serde_json::json!({"op":"list"})).await { Ok(v) => { let cards = v.get("cards").and_then(|x| x.as_array()).cloned().unwrap_or_default(); let mut rows = Vec::new(); for c in cards { let Some(card) = c.as_str() else { continue }; match mem.lodestone(&serde_json::json!({"op":"read","card":card,"depth":"lodes"})).await { Ok(r) => rows.push(serde_json::json!({"card":card,"read":r})), Err(e) => rows.push(serde_json::json!({"card":card,"error":e})) } } serde_json::json!({"ok":true,"cards":rows}) }, Err(e) => serde_json::json!({"ok":false,"error":e,"cards":[]}) } } else { let depth = params.get("depth").cloned().unwrap_or_else(|| "body".to_string()); let slug = params.get("slug").cloned().unwrap_or_default(); match mem.lodestone(&serde_json::json!({"op":"read","card":card,"depth":depth,"slug":slug})).await { Ok(v) => serde_json::json!({"ok":true,"read":v}), Err(e) => serde_json::json!({"ok":false,"error":e}) } }; Json(out) } } }))
            .route("/v1/agent/snapshot", get({
                let shared = shared.clone();
                move || async move {
                    match shared.lock().unwrap().clone() {
                        // 可选字段（不是新端点）：旧消费者忽略未知键，新消费者按需取投影。
                        Some(snap) => Json(serde_json::json!({ "status": "Active", "snapshot": snap,
                            "projection": anaphase::ci144::projection_now(&snap),
                            "manifest": anaphase::ci144::server::make_manifest() })),
                        None => Json(serde_json::json!({ "status": "booting" })),
                    }
                }
            }))
            .route("/v1/agent/events", get({
                let events = shared_events.clone();
                move |Query(params): Query<HashMap<String, String>>| async move {
                    let after: u64 = params
                        .get("after")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    match &events {
                        Some(ring) => {
                            let guard = ring.lock().unwrap();
                            let evs = guard.after(after);
                            let dropped = guard.dropped();
                            Json(serde_json::json!({
                                "events": evs,
                                "dropped": dropped,
                                "last_seq": guard.last_seq()
                            }))
                        }
                        None => Json(serde_json::json!({ "status": "no pipeline" })),
                    }
                }
            }))
            .route("/v1/trace", get({
                // ProveTrack body half (2026-09-07): read-only, on-demand query
                // over the reasoning trace file. `trace_id` filters one round
                // (the join key the Tuck chain and the ledger share);
                // `limit` bounds the newest-window read. Reads only what a
                // query asks for — the file is append-only storage, never a
                // hot index (按需加载). Unconfigured -> empty, never 500.
                let trace_path = config.anaphase.reasoning_trace_path.clone();
                move |Query(params): Query<HashMap<String, String>>| async move {
                    let Some(path) = trace_path.as_deref() else {
                        return Json(serde_json::json!({
                            "configured": false, "count": 0, "entries": []
                        }));
                    };
                    let tid = params
                        .get("trace_id")
                        .map(|s| s.as_str())
                        .filter(|s| !s.is_empty());
                    // Endpoint protocol default: 20 entries per query.
                    let limit: usize = params
                        .get("limit")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(20);
                    match anaphase::trace::query_file(std::path::Path::new(path), tid, limit) {
                        Ok(entries) => Json(serde_json::json!({
                            "configured": true,
                            "count": entries.len(),
                            "entries": entries
                        })),
                        Err(e) => Json(serde_json::json!({
                            "configured": true, "count": 0, "entries": [],
                            "error": e.to_string()
                        })),
                    }
                }
            }))
            .route("/v1/sessions", get({
                // Session-management sidebar (ProveTrack v2): one summary per
                // cognitive period, newest first. Reads only each file's
                // first/last row — on-demand, never a hot index. Unconfigured
                // or empty dir -> empty list, never 500 (按需加载).
                let events_dir = config.anaphase.session_events_path.clone();
                move |Query(params): Query<HashMap<String, String>>| async move {
                    let Some(dir) = events_dir.as_deref() else {
                        return Json(serde_json::json!({ "configured": false, "periods": [] }));
                    };
                    let limit: usize = params
                        .get("limit")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(DEFAULT_SESSION_EVENTS_LIMIT);
                    // I5 切片（`Cellrix:ADR-0047` §33）：`?root=<period_id>` ⇒ 只回**从该根
                    // 出发的可达闭包**（展示+继续），不是最近 50 条的列表。
                    // 默认行为（无 root）完全不变 —— 这是加法，不是替换。
                    if let Some(root) = params.get("root").filter(|r| !r.is_empty()) {
                        return match anaphase::session_events::convergence::slice_from(
                            std::path::Path::new(dir),
                            root,
                            usize::MAX,
                        ) {
                            Ok((periods, trunc)) => Json(serde_json::json!({
                                "configured": true, "root": root,
                                "periods": periods, "truncated": trunc
                            })),
                            Err(e) => Json(serde_json::json!({
                                "configured": true, "root": root, "periods": [],
                                "error": e.to_string()
                            })),
                        };
                    }
                    match anaphase::session_events::list_periods_with_total(
                        std::path::Path::new(dir),
                        limit,
                    ) {
                        Ok((periods, total)) => Json(serde_json::json!({
                            "configured": true,
                            "periods": periods,
                            "total": total,
                            "has_more": total > limit
                        })),
                        Err(e) => Json(serde_json::json!({
                            "configured": true, "periods": [], "error": e.to_string()
                        })),
                    }
                }
            }))
            .route("/v1/sessions/rename", post({
                // Human-chosen experience name (ADR-0026): written as a
                // `{job_id}.name` sidecar so every client sees the same name
                // (one source of truth, not per-browser localStorage). Empty
                // name clears the sidecar. Id shape is validated server-side.
                let events_dir = config.anaphase.session_events_path.clone();
                move |Json(body): Json<serde_json::Value>| async move {
                    let Some(dir) = events_dir.as_deref() else {
                        return Json(serde_json::json!({ "ok": false, "error": "session events not configured" }));
                    };
                    let job_id = body
                        .get("job_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let name = body
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    match anaphase::session_events::rename_period(
                        std::path::Path::new(dir),
                        &job_id,
                        &name,
                    ) {
                        Ok(()) => Json(serde_json::json!({ "ok": true })),
                        // Same distinction as read_period: "several periods
                        // share this digest" is not "no such period", and
                        // neither one renamed anything.
                        Err(e) if e.to_string().contains("ambiguous period reference") => {
                            Json(serde_json::json!({
                                "ok": false, "ambiguous": true, "error": e.to_string()
                            }))
                        }
                        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
                    }
                }
            }))
            .route("/v1/crystallize", post({
                // Crystallization (ADR-0029): UNMET rounds are raw ore for
                // 0-token rules. Scan the latest periods, distill suggestions
                // to {dir}/crystallized/ — machine suggests, human reviews,
                // nothing auto-injects.
                let events_dir = config.anaphase.session_events_path.clone();
                move |Json(body): Json<serde_json::Value>| async move {
                    let Some(dir) = events_dir.as_deref() else {
                        return Json(serde_json::json!({ "ok": false, "error": "session events not configured" }));
                    };
                    let limit = body
                        .get("limit")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(DEFAULT_SESSION_EVENTS_LIMIT as u64)
                        .min(500) as usize;
                    match anaphase::session_events::crystallize(
                        std::path::Path::new(dir),
                        limit,
                    ) {
                        Ok(suggestions) => Json(serde_json::json!({
                            "ok": true,
                            "suggested": suggestions.len(),
                            "rules": suggestions
                        })),
                        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
                    }
                }
            }))
            .route("/v1/events", get({
                // One period's full event stream (ProveTrack turn timeline):
                // the session-as-experience body (ADR-0026). `job_id` is the
                // derived run id — the same join key the Tuck audit chain
                // and the reasoning trace carry. Unknown id -> 404-style
                // empty list with a missing flag (honest, never 500).
                let events_dir = config.anaphase.session_events_path.clone();
                move |Query(params): Query<HashMap<String, String>>| async move {
                    let Some(dir) = events_dir.as_deref() else {
                        return Json(serde_json::json!({
                            "configured": false, "missing": true, "events": []
                        }));
                    };
                    /* ACCEPTED NAMES, ONE KEY (Cellrix:ADR-0048 §296): the value is a period id OR a job id and
                     * is classified by SHAPE (`PeriodRef::parse`), so the parameter NAME carried no
                     * information — it only lied (`?job_id=<period_id>`). `id` is the honest name;
                     * `job_id` and `period_id` stay accepted so no caller breaks in one step. The error
                     * names all three: a misspelling must not look like missing data. */
                    let key = params
                        .get("id")
                        .or_else(|| params.get("job_id"))
                        .or_else(|| params.get("period_id"))
                        .map(|s| s.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_default();
                    if key.is_empty() {
                        return Json(serde_json::json!({
                            "configured": true, "missing": true, "events": [],
                            "error": "id required (accepted names: id, job_id, period_id)"
                        }));
                    }
                    match anaphase::session_events::read_period(
                        std::path::Path::new(dir),
                        key,
                    ) {
                        Ok(events) => Json(serde_json::json!({
                            "configured": true, "missing": false, "events": events
                        })),
                        // An ambiguous key is NOT a missing period. Reporting
                        // "missing" would collapse two different failures into
                        // one answer and leave the caller believing the data is
                        // gone, when the truth is that several periods share the
                        // digest and one must be named explicitly. The
                        // session_events layer already refuses to pick; this
                        // only reports which refusal happened.
                        Err(e) if e.to_string().contains("ambiguous period reference") => {
                            Json(serde_json::json!({
                                "configured": true,
                                "missing": false,
                                "ambiguous": true,
                                "events": [],
                                "error": e.to_string()
                            }))
                        }
                        Err(e) => Json(serde_json::json!({
                            "configured": true, "missing": true, "events": [],
                            "error": e.to_string()
                        })),
                    }
                }
            }))
            /* REFS: THE THIRD LAYER (Cellrix:ADR-0048 §307/§309). Objects and edges existed; this is the pointer
             * that says which period the NEXT message continues. It lives in the REPOSITORY (one file per
             * ref under `<events>/.refs/<name>`), so a restart does not erase it and every reader shares
             * it. Refusals are NAMED: an unsafe name, a target that resolves to nothing, an ambiguous
             * target — none of them stores a pointer. */
            /* D0 — THE TOMBSTONE (Cellrix:ADR-0048 §326): deletion AS A FACT. A writer that appends (never rewrites),
             * refuses a torn tail by name, and holds the writer lock. The period is RESOLVED first, so an
             * unknown or ambiguous key is refused by name. */
            /* D1 — COLLECT (Cellrix:ADR-0048 §329): decide with the PURE planner and RECORD the decision as
             * `period/purge` facts. The grace window defaults to the DECLARED constant, and the retention
             * relation that protects it is checked rather than assumed. */
            /* C14b — RELEASING AN ORPHAN IS AN EXPLICIT ACT (Cellrix:ADR-0048 §330): the collector NAMES holders whose
             * owner is no longer declared, and this route is how an operator lets them go. */
            .route("/v1/pins/release", post({
                let events_dir = config.anaphase.session_events_path.clone();
                move |Json(body): Json<serde_json::Value>| async move {
                    let Some(dir) = events_dir.as_deref() else {
                        return Json(serde_json::json!({ "ok": false, "error": "session events not configured" }));
                    };
                    let owner = body.get("owner").and_then(|v| v.as_str()).unwrap_or("");
                    match anaphase::session_events::release_orphan_owner(std::path::Path::new(dir), owner) {
                        Ok(n) => Json(serde_json::json!({ "ok": true, "released": n })),
                        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
                    }
                }
            }))
            /* D2 — CONTENT DESTRUCTION (Cellrix:ADR-0048 §332): the third knob. It rewrites ROWS (keeping identity,
             * lineage, `seq` and `time`) because deleting files would break the chain; every affected row is
             * marked `content: destroyed`, so "destroyed" never reads as "there was never any". */
            /* M2-D — THE VACANCIES, AS A READER SEES THEM (Cellrix:ADR-0048 §334): the fact, the deadline it implies,
             * and a NAMED state. The grace window is checked against the declared retention here, so the
             * surface cannot promise a deadline the store is unable to keep. */
            .route("/v1/periods/vacancies", get({
                let events_dir = config.anaphase.session_events_path.clone();
                move |Query(params): Query<HashMap<String, String>>| async move {
                    let Some(dir) = events_dir.as_deref() else {
                        return Json(serde_json::json!({ "ok": false, "error": "session events not configured" }));
                    };
                    let grace = params
                        .get("grace_secs")
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(anaphase::session_events::REF_MOVE_GRACE_SECS);
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    match anaphase::session_events::vacancies(std::path::Path::new(dir), grace, now) {
                        Ok(vs) => Json(serde_json::json!({
                            "ok": true, "grace_secs": grace,
                            "vacancies": vs.iter().map(|v| serde_json::json!({
                                "object": v.object, "at": v.at,
                                "protected_until": v.protected_until, "state": v.state
                            })).collect::<Vec<_>>()
                        })),
                        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
                    }
                }
            }))
            .route("/v1/periods/purge-content", post({
                let events_dir = config.anaphase.session_events_path.clone();
                move |Json(body): Json<serde_json::Value>| async move {
                    let Some(dir) = events_dir.as_deref() else {
                        return Json(serde_json::json!({ "ok": false, "error": "session events not configured" }));
                    };
                    let ids: Vec<String> = body
                        .get("period_ids")
                        .and_then(|v| v.as_array())
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                        .unwrap_or_default();
                    match anaphase::session_events::purge_content(std::path::Path::new(dir), &ids) {
                        Ok(r) => Json(serde_json::json!({
                            "ok": true, "destroyed_rows": r.destroyed_rows,
                            "unclassified": r.unclassified, "retained": r.retained, "scope": r.scope
                        })),
                        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
                    }
                }
            }))
            .route("/v1/periods/collect", post({
                let events_dir = config.anaphase.session_events_path.clone();
                move |Json(body): Json<serde_json::Value>| async move {
                    let Some(dir) = events_dir.as_deref() else {
                        return Json(serde_json::json!({ "ok": false, "error": "session events not configured" }));
                    };
                    let grace = body
                        .get("grace_secs")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(anaphase::session_events::REF_MOVE_GRACE_SECS);
                    if let Err(e) = anaphase::session_events::check_retention_covers_grace() {
                        return Json(serde_json::json!({ "ok": false, "error": e }));
                    }
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    match anaphase::session_events::collect_garbage(std::path::Path::new(dir), now, grace) {
                        Ok(o) => Json(serde_json::json!({
                            "ok": true, "grace_secs": grace,
                            "collected": o.collected, "ghosts": o.ghosts,
                            "no_anchor": o.no_anchor, "protected_by_descendant": o.protected_by_descendant,
                            "orphan_pins": o.orphan_pins.iter()
                                .map(|(obj, own)| serde_json::json!({ "object": obj, "owner": own }))
                                .collect::<Vec<_>>()
                        })),
                        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
                    }
                }
            }))
            .route("/v1/periods/tombstone", post({
                let events_dir = config.anaphase.session_events_path.clone();
                move |Json(body): Json<serde_json::Value>| async move {
                    let Some(dir) = events_dir.as_deref() else {
                        return Json(serde_json::json!({ "ok": false, "error": "session events not configured" }));
                    };
                    let period = body.get("period_id").and_then(|v| v.as_str()).unwrap_or("");
                    let reason = body.get("reason").and_then(|v| v.as_str()).unwrap_or("");
                    match anaphase::session_events::tombstone_period(std::path::Path::new(dir), period, reason) {
                        Ok(id) => Json(serde_json::json!({ "ok": true, "period_id": id })),
                        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
                    }
                }
            }))
            .route("/v1/refs", get({
                let events_dir = config.anaphase.session_events_path.clone();
                move || async move {
                    let Some(dir) = events_dir.as_deref() else {
                        return Json(serde_json::json!({ "ok": false, "error": "session events not configured" }));
                    };
                    match anaphase::session_events::list_refs(std::path::Path::new(dir)) {
                        Ok(refs) => Json(serde_json::json!({
                            "ok": true,
                            "refs": refs.iter()
                                .map(|r| serde_json::json!({ "name": r.name, "period_id": r.period_id }))
                                .collect::<Vec<_>>()
                        })),
                        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
                    }
                }
            }))
            .route("/v1/refs/*name", axum::routing::put({
                let events_dir = config.anaphase.session_events_path.clone();
                move |axum::extract::Path(name): axum::extract::Path<String>,
                      Json(body): Json<serde_json::Value>| async move {
                    let Some(dir) = events_dir.as_deref() else {
                        return Json(serde_json::json!({ "ok": false, "error": "session events not configured" }));
                    };
                    let target = body.get("period_id").and_then(|v| v.as_str()).unwrap_or("");
                    match anaphase::session_events::write_ref(std::path::Path::new(dir), &name, target) {
                        Ok(period_id) => Json(serde_json::json!({ "ok": true, "name": name, "period_id": period_id })),
                        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
                    }
                }
            }).delete({
                let events_dir = config.anaphase.session_events_path.clone();
                move |axum::extract::Path(name): axum::extract::Path<String>| async move {
                    let Some(dir) = events_dir.as_deref() else {
                        return Json(serde_json::json!({ "ok": false, "error": "session events not configured" }));
                    };
                    match anaphase::session_events::delete_ref(std::path::Path::new(dir), &name) {
                        Ok(existed) => Json(serde_json::json!({ "ok": true, "removed": existed })),
                        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
                    }
                }
            }))
            .route("/v1/health", get({
                // Self-check (2026-09-07): Anaphase reports the physical
                // readiness of its own organs — config-derived, probed, never
                // guessed. The panel probes this instead of assuming.
                let acfg = config.anaphase.clone();
                move || async move { Json(anaphase::health::checks(&acfg)) }
            }))
            .route("/v1/runtime/info", get(|| async { Json(anaphase::foundation_entry::runtime_info()) }))
            .route("/v1/runtime/period", get({
                let dir = config.anaphase.session_events_path.clone();
                move |Query(params): Query<HashMap<String, String>>| {
                    let dir = dir.clone();
                    async move {
                        let id = params.get("id").or_else(|| params.get("period_id")).map(String::as_str).unwrap_or("");
                        let (status, body) = anaphase::foundation_entry::period_info_response(dir.as_deref(), id);
                        (status, Json(body))
                    }
                }
            }))
            .route("/v1/bind/start", post({
                let acfg = config.anaphase.clone();
                let st = bind_state.clone();
                move || async move {
                    match anaphase::bind::start(&acfg, &st) {
                        Ok(v) => Json(v),
                        Err(e) => Json(serde_json::json!({ "error": e })),
                    }
                }
            }))
            .route("/v1/bind/confirm", post({
                let acfg = config.anaphase.clone();
                let st = bind_state.clone();
                move |Json(body): Json<serde_json::Value>| async move {
                    let code = body.get("pairing_code").and_then(|v| v.as_str()).unwrap_or("");
                    match anaphase::bind::confirm(&acfg, &st, code) {
                        Ok(v) => Json(v),
                        Err(e) => Json(serde_json::json!({ "error": e })),
                    }
                }
            }))
            .route("/v1/bind/status", get({
                let st = bind_state.clone();
                move || async move { Json(anaphase::bind::status(&st)) }
            }))
            .route("/v1/chat", post({
                // Partner-mode dialogue (2026-09-07): the panel's input box
                // lands here. Each request assembles a fresh Helix (build_agent
                // = same subconscious, same hand, same black box) and runs one
                // single-period cycle — no shared mutable state, no cross-
                // session bleed; conversation continuity is a future Memory
                // concern (L3 情景), not a v1 promise.
                    // GOVERNED-FAIL-CLOSED (Cellrix:ADR-0048 §208): when tuck_endpoint IS configured and
                    // unreachable refuses (fail-closed); **ungoverned (unconfigured) is ALLOWED** and announced at
                    // startup by governance::warning — a deliberate policy (health.rs:155-160), not a failure.
                // process stays alive to keep the panel honest.
                // Two transports, one contract: `Accept: text/event-stream`
                // yields live SSE deltas (typewriter chat, no timeout cliff);
                // the plain JSON path stays for curl / old clients.
                let cfg = config.clone();
                let shared = shared.clone();
                move |headers: axum::http::HeaderMap, Json(body): Json<serde_json::Value>| async move {
                    use axum::http::StatusCode;
                    use axum::response::IntoResponse;
                    let msg = body
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if msg.is_empty() {
                        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "empty message" }))).into_response();
                    }
                    if let Err(e) = anaphase::health::gate_ok(&cfg.anaphase) {
                        return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({
                            "error": "tuck unreachable", "detail": e.to_string()
                        }))).into_response();
                    }
                    let wants_sse = headers
                        .get(axum::http::header::ACCEPT)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .contains("text/event-stream");
                    if anaphase::foundation_entry::is_foundation_mode() {
                        return anaphase::foundation_entry::http_chat(
                            &cfg,
                            &msg,
                            body.get("job_id").and_then(|v| v.as_str()),
                            body.get("identity_labels").cloned(),
                            &headers,
                        ).await;
                    }
                    let mut built = build_agent(&cfg).await; if let Some(tk) = body.get("turn_key").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) { built.agent.context.conversation_turn_key = Some(tk.to_string()); }
                    // Explicit continuation (ADR-0026): `job_id` names a
                    // previous experience; its last round is injected as
                    // true history so the new period continues the
                    // conversation instead of meeting a stranger.
                    if let Some(job) = body.get("job_id").and_then(|v| v.as_str()) {
                        // The recorded parent must be a PERIOD id (`run-<hex>-p<16hex>`),
                        // and it used to be whatever arrived: a job id (`run-<hex>`, which
                        // can own several periods) or, historically, prose. Measured in
                        // this workspace: 166 periods, two with a resolvable parent, and a
                        // four-period chain whose every `resume_from` is a job id — so the
                        // sidebar, which groups by period identity, saw four roots.
                        //
                        // Normalise once, here, and use the SAME value for the injected
                        // history and the recorded lineage: two resolutions could describe
                        // two different periods. Unresolvable or ambiguous yields no
                        // parent rather than a guessed one — a wrong parent is worse than
                        // a missing one, and `read_summary` refuses ambiguity for the same
                        // reason. (See `query_tests::a_job_id_parent_…` for what this can
                        // and cannot assert.)
                        let dir = cfg.anaphase.session_events_path.clone();
                        let resolved = dir
                            .as_ref()
                            .and_then(|d| {
                                anaphase::session_events::resolve_one(&std::path::PathBuf::from(d), job).ok()
                            })
                            .filter(|id| anaphase::session_events::is_period_id(id));
                        /* TWO FACTS, TWO FIELDS (§251): `resume_job` is the SCOPE whose history gets
                         * injected (a job id is the right value there); `resume_period` is the LINEAGE
                         * and is set ONLY from a resolved period id. Overloading one field is what put a
                         * job id (and, historically, prose) into `resume_from`, where the reader refuses
                         * it — so those runs became apparent roots. */
                        built.agent.context.resume_job =
                            Some(resolved.clone().unwrap_or_else(|| job.to_string()));
                        built.agent.context.resume_period = resolved.clone();
                        if let (Some(id), Some(d)) = (resolved, dir) {
                            built.agent.context.resume = anaphase::session_events::read_summary(
                                &std::path::PathBuf::from(d), &id, 400);
                        }
                    }
                    if wants_sse {
                        // Stream deltas live, then a final line carries the
                        // full reply + done flag. The cycle itself is untouched
                        // — streaming is transport only (judgement still runs
                        // on the complete text).
                        let activity_ring = built.events.clone();
                        let (activity_tx, activity_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
                        tokio::spawn(async move { let mut last = String::new(); loop { let now = activity_ring.as_ref().and_then(|r| anaphase::events::activity_text(&r.lock().unwrap())).unwrap_or_default(); if now != last { last = now.clone(); if activity_tx.send(now).is_err() { break; } } tokio::time::sleep(std::time::Duration::from_millis(200)).await; } });
                        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<anaphase::adapters::StreamDelta>();
                        built.agent.stream_tx = Some(tx);
                        let mut agent = built.agent;
                        // Reply channel: an mpsc pair, not a oneshot. A oneshot
                        // Receiver polled again after completion panics
                        // ("called after complete") when the select! races the
                        // delta branch, which aborts the stream before the
                        // terminal line — the client then sees the raw attempt
                        // JSON with no final reply. mpsc recv() is safe to poll
                        // repeatedly and returns None when the sender drops.
                        // One round's terminal payload: the reply plus the
                        // physical model that served it (ADR-0036). One name
                        // for the channel and the pending placeholder, so the
                        // two can never drift apart.
                        type TurnDone = (Result<String, String>, Option<String>, Option<String>, String);
                        let (done_tx, done_rx) = tokio::sync::mpsc::unbounded_channel::<TurnDone>();
                        let msg2 = msg.clone();
                        tokio::spawn(async move {
                            let res = agent.run_cycle_continued(&msg2).await;
                            let reply = res.map(|_| anaphase::contract::answer_text(&agent.context.reasoning_output));
                            // ADR-0036: the physical model that served this
                            // period, read from the upstream response (never
                            // from config). It rides the terminal line so the
                            // live chat can name the LLM it just talked to —
                            // the same fact the event stream records for
                            // history replay.
                            let model = agent.reason.last_meta().model.clone();
                            // S303: the terminal line names the period it just
                            // created. Without it a client can only echo the job id
                            // back, and a job id with several periods resolves to
                            // Ambiguous => every later message becomes a new root.
                            // Read from the loop's own context, not re-derived: the
                            // allocated id is the parent target every client needs.
                            let period_id = agent.context.period_id.clone().filter(|id| {
                                anaphase::session_events::is_period_id(id)
                            });
                            *shared.lock().unwrap() = Some(agent.capture());
                            /* 记忆摘要随收尾帧回给客户端（**只条数+最新时刻**，不带节点正文）：
                             * 让"记忆在不在、最近一条什么时候"在界面上可见，而不进 prompt。 */
                            let _ = done_tx.send((reply, model, period_id, anaphase::run_cycle::memory_summary(&agent.context.memory_nodes, &agent.context.evidence)));
                        });
                        // Deterministic event ordering (2026-09-08): the cycle
                        // may complete while deltas are still buffered in the
                        // channel — a naive select! could pick the terminal
                        // line first and drop the tail. So the terminal line
                        // is deferred: once `done` fires we enter the draining
                        // phase, flush every buffered delta, and only when the
                        // channel closes (agent dropped the sender) emit the
                        // final `done`/`error` line. The client always sees
                        // events before the verdict, in order.
                        let body = axum::body::Body::from_stream(futures_util::stream::unfold(
                            (rx, Some(done_rx), None, anaphase::contract::derive_job_id(&msg), activity_rx),
                            |(mut rx, mut done, pending, job_id, mut act)| async move {
                                let pending = match pending {
                                    Some(p) => p,
                                    None => tokio::select! {
                                        Some(a) = act.recv() => { let line = format!("data: {}\n\n", serde_json::json!({"activity": a})); return Some((Ok::<_, std::convert::Infallible>(axum::body::Bytes::from(line)), (rx, done, None, job_id, act))); }
                                        Some(d) = rx.recv() => {
                                            let line = format!("data: {}\n\n", serde_json::json!({"delta": d.content, "think": d.thinking}));
                                            return Some((Ok::<_, std::convert::Infallible>(axum::body::Bytes::from(line)), (rx, done, None, job_id, act)));
                                        }
                                        r = async {
                                            match done.as_mut() {
                                                Some(d) => d.recv().await,
                                                None => std::future::pending::<Option<TurnDone>>().await,
                                            }
                                        } => {
                                            match r {
                                                Some(v) => v,
                                                // Sender dropped without a reply (cycle crashed):
                                                // end the stream; the client keeps streamed
                                                // content and finishes cleanly.
                                                None => return None,
                                            }
                                        }
                                    },
                                };
                                // Draining: flush buffered deltas first.
                                if let Some(d) = rx.recv().await {
                                    let line = format!("data: {}\n\n", serde_json::json!({"delta": d.content, "think": d.thinking}));
                                    return Some((Ok::<_, std::convert::Infallible>(axum::body::Bytes::from(line)), (rx, done, Some(pending), job_id, act)));
                                }
                                // Channel drained: emit the terminal line once.
                                // job_id anchors the continuation thread: the
                                // client sets it as the next resume_from, so
                                // consecutive messages stay one conversation.
                                let (line, next) = match pending {
                                    (Ok(reply), model, period_id, mem) => (format!(
                                        "data: {}\n\n",
                                        serde_json::json!({
                                            "done": true,
                                            "reply": reply,
                                            "job_id": job_id,
                                            "period_id": period_id,
                                            "model": model,
                                            "memory": mem,
                                        })
                                    ), None),
                                    (Err(e), _, _, _) => (format!("data: {}\n\n", serde_json::json!({"error": e})), None),
                                };
                                Some((Ok::<_, std::convert::Infallible>(axum::body::Bytes::from(line)), (rx, done, next, job_id, act)))
                            },
                        ));
                        return (
                            StatusCode::OK,
                            [
                                (axum::http::header::CONTENT_TYPE, "text/event-stream"),
                                (axum::http::header::CACHE_CONTROL, "no-cache"),
                            ],
                            body,
                        )
                            .into_response();
                    }
                    match built.agent.run_cycle_continued(&msg).await {
                        Ok(out) => {
                            // Same physical fact as the SSE terminal line: the
                            // model read from the upstream response (ADR-0036).
                            let model = built.agent.reason.last_meta().model.clone();
                            *shared.lock().unwrap() = Some(built.agent.capture());
                            // B22: the body carries the whole verdict, not just
                            // `done`. With only `done`, an impasse and a normal
                            // end were the same response to any client that did
                            // not already know to look for the panel.
                            let verdict =
                                anaphase::run_cycle::PeriodVerdict::from_outcome(&out);
                            (StatusCode::OK, Json(anaphase::run_cycle::verdict::period_body(
                                &verdict,
                                &built.agent.context.reasoning_output,
                                &anaphase::contract::derive_job_id(&msg),
                                model.as_deref(),
                            )))
                        }
                        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e }))),
                    }
                    .into_response()
                }
            }))
            .layer(middleware::from_fn_with_state(
                bind_state.clone(),
                auth_mw,
            ));
        // Bind gate: once a human is bound, every endpoint except the bind
        // flow itself and /v1/health requires a signed Bearer (v1.<id>.<ts>.
        // <nonce>.<hmac>). Unbound = open — honest, never silently locked.
        use axum::response::IntoResponse;
        async fn auth_mw(
            State(st): State<Arc<Mutex<anaphase::bind::BindState>>>,
            req: axum::http::Request<axum::body::Body>,
            next: middleware::Next,
        ) -> axum::response::Response {
            let path = req.uri().path().to_string();
            let open = path.starts_with("/v1/bind/") || path == "/v1/health";
            if !open {
                let header = req
                    .headers()
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok());
                if let Err(e) = anaphase::bind::verify_bearer(&st, header) {
                    return (axum::http::StatusCode::UNAUTHORIZED,
                            Json(serde_json::json!({ "error": e, "bound": true })))
                        .into_response();
                }
            }
            next.run(req).await
        }

        let addr = format!("0.0.0.0:{}", config.anaphase.cap_http_port);
        let listener = tokio::net::TcpListener::bind(&addr).await?;
        println!("CAP HTTP server started: http://{}", addr);
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
    }

    println!("Anaphase-Helix v0.1.0 started successfully");
    // B17: an engine that is not governed must say so at startup, not only when
    // someone happens to poll /v1/health. `gate_ok` treats an unconfigured Tuck
    // as "nothing to gate" by design, so before this line the only way to learn
    // that the audit path was absent was to go looking for it.
    if let Some(warning) = anaphase::governance::warning(&config.anaphase) { eprintln!("⚠️  {warning}"); }
    println!("CAP HTTP endpoint: http://0.0.0.0:{}", config.anaphase.cap_http_port);

    // P10c T1：纪元开始 → 强制苏醒（跨纪元认知重载，读取上一纪元认知脱水简报）
    let session_path = config
        .anaphase
        .session_notes_path
        .clone()
        .unwrap_or_else(|| "session_notes.json".to_string());
    let session = SessionNotes::new(std::path::PathBuf::from(&session_path));
    match session.wake_up() {
        Ok(a) => {
            if a.has_history {
                println!("[WakeUp] 认知重载：上一纪元脱水简报 {} 字", a.briefing.chars().count());
            } else {
                println!("[WakeUp] 无历史纪元（首次唤醒）");
            }
        }
        Err(e) => eprintln!("[WakeUp] 读取失败（降级为无历史）：{}", e),
    }

    println!("Press Ctrl+C to shutdown the service");

    if !has_explicit_demo_input {
        // Keep the HTTP snapshot usable before the first human turn, then wait
        // for Ctrl+C exactly like the old daemon path; no model/memory cycle.
        if let Some(shared) = &shared_snapshot {
            *shared.lock().unwrap() = Some(agent.capture());
        }
        tokio::signal::ctrl_c().await?;
        println!("Shutting down...");
        return Ok(());
    }

    let user_input = cli_input
        .or_else(|| config.anaphase.smoke_input.clone())
        .unwrap_or_else(|| DEFAULT_SMOKE_INPUT.to_string());
    println!("User: {}", user_input);
    // O-1 (ADR-0016 D1): run_cycle is a single-period primitive — the caller
    // owns the looping policy. Cap from config (DNA principle 11: the 7 is a
    // conservative local-LLM context-budget default, not a protocol value).
    // O-3: the event trail is appended after every cycle (incremental, only
    // events after the flushed cursor) — a crash between cycles loses at most
    // the in-flight cycle, never the settled trail.
    let events_path = config
        .anaphase
        .events_log_path
        .clone()
        .unwrap_or_else(|| "events.jsonl".to_string());
    let mut flushed_seq = 0u64;
    let mut completed = false;
    /* DID IT RUN AT ALL? (Cellrix:ADR-0048 §207): the gate break below leaves `completed = false`, and
     * the terminal sentence was chosen by that ONE bool — so "did NOT complete … within 7 cycles"
     * was printed after ZERO cycles had run, i.e. the number was literally false. Measured: reading
     * that sentence, P(truth = Tuck absent) swings with an UNMEASURED prior (0.60/0.71); naming it
     * makes P(truth | observation) = 1.0000 for any prior. */
    let mut gate_refused = false;
    for _ in 0..agent.run_config.cycle_cap {
                    // GOVERNED-FAIL-CLOSED (Cellrix:ADR-0048 §208): when tuck_endpoint IS configured and
                    // unreachable refuses (fail-closed); **ungoverned (unconfigured) is ALLOWED** and announced at
                    // startup by governance::warning — a deliberate policy (health.rs:155-160), not a failure.
        // gateway is down — Tuck down = Helix stops thinking (SPOF
        // explicitly accepted). The process stays alive to keep showing
        // the panel and the honest ❌ state; only reasoning halts.
        if let Err(e) = anaphase::health::gate_ok(&config.anaphase) {
            eprintln!("\n⚠️  Tuck 不在岗，已停止工作：{e}");
            eprintln!("   请恢复 Tuck（如运行 `tuck` 网关）后重新运行本命令。");
            gate_refused = true;
            break;
        }
        let out = agent.run_cycle(&user_input).await?;
        if let Some(ring) = agent.events.as_ref() {
            let guard = ring.lock().unwrap();
            let fresh: Vec<anaphase::events::StageEvent> = guard.after(flushed_seq);
            if !fresh.is_empty() {
                flushed_seq = guard.last_seq();
                let mut buf = String::new();
                for e in &fresh {
                    buf.push_str(&serde_json::to_string(e).unwrap_or_default());
                    buf.push('\n');
                }
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&events_path)
                {
                    let _ = f.write_all(buf.as_bytes());
                }
            }
        }
        if out.done {
            completed = true;
            break;
        }
    }
    // "completed successfully" only when it completed. The loop also exits by
    // exhausting `cycle_cap`, and until the fail-closed fix an undefined
    // transition was reported as `done`, so this line was true by accident. With
    // `done = false` for an incomplete period it must say so.
    if completed {
        println!("\nCognitive cycle completed successfully.");
    } else if gate_refused {
        /* "DID NOT RUN" AND "RAN OUT OF BUDGET" MUST NOT SHARE A SENTENCE (§205/§207). */
        println!(
            "\nCognitive cycle did NOT RUN: reason=TUCK-GATE-REFUSED (the audit/LLM gateway was \
             not on duty, so no period was attempted). This is NOT a budget exhaustion."
        );
    } else {
        println!(
            "\nCognitive cycle did NOT complete: the state machine stopped without \
             returning to Perception within {} cycles (reason=cycle-cap-exhausted).",
            agent.run_config.cycle_cap
        );
    }

    // Candidate G-T2: refresh the shared snapshot after the cycle, so the
    // endpoint serves the real mode / episode / ledger projection.
    if let Some(shared) = &shared_snapshot {
        *shared.lock().unwrap() = Some(agent.capture());
    }

    tokio::signal::ctrl_c().await?;
    println!("Shutting down...");

    // P10c T1：纪元结束 → 认知脱水（压缩当前纪元历史为简报，供下一纪元加载）
    let history = vec![
        format!("user: {}", &user_input),
        format!("assistant: {}", agent.context.reasoning_output),
        format!("reflection: {}", agent.context.reflection_notes),
    ];
    match session.dehydrate(&history) {
        Ok(d) => println!("[Dehydrate] 认知脱水完成（简报 {} 字，{} 条）", d.briefing.chars().count(), d.history_len),
        Err(e) => eprintln!("[Dehydrate] 写入失败：{}", e),
    }
    Ok(())
}

/// Shared full assembly for both entry points (daemon + CI-144 stdio
/// cockpit). One assembly, two faces: memory (Mind gRPC, fail-open),
/// reasoning (LLM chain, fail-open Noop), deterministic pipeline wired to
/// Tentacle, shared event ring, rails, judge, mode. Extreme reuse: the
/// cockpit gets exactly the same Helix as the daemon — same subconscious,
/// same hand, same black box.
struct BuiltAgent {
    agent: AgentLoop,
    events: Option<std::sync::Arc<std::sync::Mutex<anaphase::events::EventRing>>>,
}

async fn build_agent(config: &config::Config) -> BuiltAgent {
        // L0 identity + L1 tool awareness → the reasoning **system** message.
        // Assembled once per build, before the adapter: the identity rides the
        // authoritative channel (system), not the contextual one (user).
        let identity_system = build_identity_block(&config).await;
        if !identity_system.is_empty() {
            let identity_head: String = identity_system.chars().take(240).collect();
            eprintln!(
                "[Identity] system prompt ({} chars) head: {}",
                identity_system.len(),
                identity_head
            );
        } else {
            eprintln!("[Identity] system prompt EMPTY — no gene lock or tools");
        }

        // 记忆适配器：DNA 铁律 6 fail-open 降级（空→Noop；连接失败→warn+Noop；成功→GrpcMindAdapter）
        /* 声明过 vs 没声明：两者都可能是"0 条"，但**不是同一件事**（见 `AgentContext::memory_configured`）。 */
    let identity_chars = identity_system.chars().count(); let identity_tokens = anaphase::context_budget::estimate_tokens(&identity_system); let memory_configured = config
        .anaphase
        .mind_endpoint
        .as_deref()
        .map(|ep| !ep.trim().is_empty())
        .unwrap_or(false);
    let memory: Arc<dyn MemoryAdapter> = resolve_memory_adapter(&config.anaphase).await;

        // Priority 1: Use HTTP LLM reasoning adapter first. The route slot is
        // pinned once per Turn by run_cycle/model_route and read here.
        let route_slot: anaphase::model_routing::RouteSlot =
            std::sync::Arc::new(std::sync::RwLock::new(None));
        let reason: Arc<dyn ReasoningAdapter> = if let Some(endpoint) = &config.anaphase.reasoning_endpoint {
            if endpoint.is_empty() {
                Arc::new(NoopReasoningAdapter)
            } else {
                Arc::new(
                    HttpReasoningAdapter::new(&config.anaphase, Some(identity_system))
                        .with_route_slot(route_slot.clone()),
                )
            }
        }
        // M5（center:CONVERGENCE M5）：FlowModus gRPC 转发面已**整体退役** —— 适配器、
        // 配置键、health 探测、proto 生成一并移除。旧配置里若仍写 `flowmodus_endpoint`，
        // 由 config 的"退役键提示"具名告知（不静默）。
        else {
            Arc::new(NoopReasoningAdapter)
        };

        let tool: Arc<dyn ToolAdapter> = Arc::new(NoopToolAdapter);
        let safety: Arc<dyn SafetyAdapter> = Arc::new(NoopSafetyAdapter);
        let ui: Arc<dyn UiAdapter> = Arc::new(NoopUiAdapter);
        let fear: Arc<dyn FearAdapter> = Arc::new(NoopFearAdapter);

let reflex = ReflexArc::with_default_rules(); let model_window_tokens = match config.anaphase.flowmodus_contract_endpoint.as_deref() { Some(ep) => anaphase::context_budget::fetch_context_window(ep, config.anaphase.reasoning_model.as_deref().unwrap_or("")).await, None => None };

        let mut agent = AgentLoop::new(memory, reason, tool, safety, ui, fear, reflex)
            .with_model_routing(config.anaphase.clone(), route_slot);
        /* INJECT THE JUDGE （原引 ADR-0048 的 §233–§236 在工作区任何 ADR 里都不存在（Cellrix 索引 232→237 跳号），见 DEBTS d-adr0048-233-236）: the engine now carries a Gate built from CONFIG —
         * a breaker when a Tuck endpoint is configured, `Unconfigured` (announced-ungoverned) when it
         * is not, so an unconfigured deployment behaves exactly as before. The judge is asked at the
         * entry (next sub-step); nothing is stored from a previous answer, because a remembered
         * result expires in the fail-OPEN direction (§210). */
        agent.gate = anaphase::gate::Gate::from_config(
            config.anaphase.tuck_endpoint.as_deref(),
            anaphase::gate::GATE_COOLDOWN,
        );
        // O-1 (ADR-0016 D3): one physical probe at task start — "look at the
        // pocket before leaving the house". Fail-open: dark components degrade,
        // never block.
        agent.context.ecosystem = anaphase::gloves::probe_ecosystem(&config.anaphase).await;
        // candidate E (ADR-0005): run_cycle constants come from the config source
        // (DNA principle 11 / ADR-0002), overridable via config.toml.
        agent.context.memory_configured = memory_configured;
        agent.run_config = config.anaphase.run_cycle.clone();
        // O-5 (ADR-0023): cognitive-injection budget from config (protocol
        // default 800 lives in config.rs, not here).
        agent.memory_inject_chars = config.anaphase.memory_inject_chars; agent.l2_inject_chars = config.anaphase.mind.l2_inject_chars; agent.context.identity_chars = identity_chars; agent.context.identity_tokens = identity_tokens; agent.context_envelope_tokens = config.anaphase.context_envelope_tokens; agent.context_warn_percent = config.anaphase.context_warn_percent; agent.context.model_window_tokens = model_window_tokens;
        agent.convergence =
            anaphase::session_events::ConvergenceConfig::from_config(&config.anaphase);
        agent.trace = config
            .anaphase
            .reasoning_trace_path
            .as_ref()
            .map(|p| {
                let max = config
                    .anaphase
                    .reasoning_trace_max_chars
                    .unwrap_or(4096);
                let extra = config
                    .anaphase
                    .reasoning_redact_patterns
                    .clone()
                    .unwrap_or_default();
                anaphase::trace::ReasoningTrace::open(
                    std::path::PathBuf::from(p),
                    max,
                    anaphase::trace::Redaction::new(extra),
                )
                .expect("reasoning trace path must be openable")
            });
        // Session event stream (ProveTrack turn timeline, ADR-0023): opt-in via
        // `session_events_path`. The stream opens per period inside
        // run_cycle (the derived job id exists only then); this wires the
        // directory and the redactor (same credential shapes as trace).
        agent.session_events_dir = config
            .anaphase
            .session_events_path
            .as_ref()
            .map(|d| std::path::PathBuf::from(d));
        agent.session_events_redact = anaphase::trace::Redaction::new(
            config
                .anaphase
                .reasoning_redact_patterns
                .clone()
                .unwrap_or_default(),
        );
        // O-6 (ADR-0024): judge-point backend — explicit selection, rules by
        // default; small_llm needs endpoint+model, else degrades to rules
        // (fail-safe, surfaced as a startup warning).
        let (judge, judge_warn) = anaphase::judge::resolve_judge(
            config.anaphase.judge_backend,
            config.anaphase.judge_endpoint.as_deref(),
            config.anaphase.judge_model.as_deref(),
            config.anaphase.mind.skilled_len,
            config.anaphase.mind.anchor_len,
        );
        if let Some(w) = judge_warn { eprintln!("[Judge] warning: {}", w); }
        agent.judge = judge;
        // ADR-0006: the interaction mode is the semantic record carried through
        // the loop; physical Mind participation is decided by resolve_memory_adapter
        // (Noop vs gRPC) — Drive auto-achieves "no experience written" through
        // the Noop adapter without any runtime branch.
        /* THE AGENT KEEPS ITS OWN RUNNING STATE, THE PAYLOAD KEEPS THE DECLARATION (Cellrix:ADR-0048 §345): the
         * agent must hold SOME value to run, but a missing config must NOT become a claim. Only an explicit
         * `Some` is copied, and the payload reads the config's `Option` directly — so "undeclared" stays
         * undeclared all the way into the event. */
        if let Some(m) = config.anaphase.run_cycle.mode { agent.mode = m; }
        /* THE DECLARATION TRAVELS SEPARATELY (Cellrix:ADR-0048 §346.3 ③): the effective value above and the declared
         * one here are two facts — the payload reports the second, so "undeclared" can reach the event. */
        agent.context.declared_mode = config.anaphase.run_cycle.mode;

        // ADR-0007 D'-3: wire the deterministic execution channel at startup.
        // `tentacle_endpoint` configured -> the six-stage pipeline replaces the
        // legacy echo fallback; empty/failed -> fail-open (None, legacy path).
        // Codex path: env override (12-factor) > repo-relative default
        // (cwd = anaphase-helix). Zero-hardcoding: the default literal is
        // the documented repo layout, overridable for any working dir.
        // K16-M13: 只有 CWD 相对一条路时，换个目录启动 ⇒ 每个工具计划都被 REFUSED。
        let codex_path = std::env::var("HELIX_CODEX").unwrap_or_else(|_| anaphase::config::default_codex_path());
        let codex_result = anaphase::pipeline::PipelineConfig::from_codex(&codex_path);
        if let Err(e) = &codex_result {
            eprintln!("Warning: failed to load fixture-codex: {e}"); // warn + continue
        }
        let codex_why = match &codex_result {
            Ok(_) => "no tentacle endpoint configured".to_string(),
            Err(e) => format!("codex contract missing or invalid ({codex_path}): {e}"),
        };
        let pipeline_config = codex_result.ok();
        // O-2/O-3 (ADR-0019/0020/0021): the event ring is mode-agnostic — it is
        // created once (cap from the codex contract, DNA principle 11: no literal
        // fallback — a missing contract means no ring, fail-closed, never a
        // cap=0 ring that silently drops the black box) and shared by the agent
        // (cycle-level black box, stage 0) and the pipeline (stage 1..=6) when
        // wired. Drive mode without a pipeline still records its black box.
        let shared_events: Option<std::sync::Arc<std::sync::Mutex<anaphase::events::EventRing>>> =
            pipeline_config.as_ref().map(|p| {
                std::sync::Arc::new(std::sync::Mutex::new(anaphase::events::EventRing::new(
                    p.events_cap,
                )))
            });
        if let Some(pcfg) = pipeline_config {
            if let Some(mut pipeline) =
                anaphase::pipeline::resolve_pipeline(config.anaphase.tentacle_endpoint.clone(), pcfg)
                    .await
            {
                /* ★ K16 M2（2026-10-09）：把「做」那道门**装上**，但**仍是不改变行为的观察态**。
                 * 地址不新增配置字段，而是从 `tuck_endpoint` 派生（那个字段的注释本就写着
                 * "audit leg + fail-closed gate"）：`AnaphaseConfig` 无 `Default`、且有 6+ 处裸字面量
                 * ⇒ 加字段会一次打破它们全部（第 27 条），且会成为**第二处**命名 Tuck 的地方。
                 * 未配置 Tuck ⇒ `gate_url` 返回 `None` ⇒ **装不上门**（而不是装一道全都放行的门 ——
                 * 那种缺席看不见，比 `None` 更糟，见 `src/security.rs` 头注）。 */
                let gate_url = anaphase::adapters::security_gate::gate_url(
                    config.anaphase.tuck_endpoint.as_deref(),
                    std::env::var("ANAPHASE_SECURITY_GATE_URL").ok().as_deref(),
                );
                if let Some(u) = gate_url {
                    /* SD-01 第 1 步（2026-12-30）：可选 Bearer 凭据只从环境变量读取，
                     * 不新增配置字段、不打印、不进事件/账本。未设置或空白 ⇒ 不发头，
                     * 旧 Tuck 忽略该头 ⇒ 向后兼容（B 变体迁移顺序）。 */
                    let gate_token = std::env::var(
                        anaphase::adapters::security_gate::GATE_TOKEN_ENV,
                    )
                    .ok();
                    pipeline = pipeline.with_security_gate(Some(std::sync::Arc::new(
                        anaphase::adapters::security_gate::HttpSecurityGate::with_token(
                            &u,
                            anaphase::adapters::security_gate::DEFAULT_GATE_TIMEOUT,
                            gate_token,
                        ),
                    )));
                }
                // ADR-0021: the pipeline shares the mode-agnostic ring (one
                // stream, one ?after cursor). Its own ring is replaced by the
                // shared one BEFORE the restore, so history lands in the single
                // ring. Restore is fail-open: missing/corrupt log -> fresh trail.
                let events_path = config
                    .anaphase
                    .events_log_path
                    .clone()
                    .unwrap_or_else(|| "events.jsonl".to_string());
                let cap = shared_events.as_ref().unwrap().lock().unwrap().cap();
                match std::fs::read_to_string(&events_path) {
                    Ok(content) => match anaphase::events::EventRing::from_jsonl(&content, cap) {
                        Ok(restored) => {
                            let n = restored.events().len();
                            *pipeline.events.lock().unwrap() = restored;
                            eprintln!("Events trail restored from {} ({} events)", events_path, n);
                        }
                        Err(e) => eprintln!("Warning: event trail unreadable ({events_path}): {e} (fresh trail)"),
                    },
                    Err(_) => eprintln!("Events trail: no existing log at {} (fresh trail)", events_path),
                }
                pipeline.events = shared_events.clone().unwrap();
                agent = agent.with_pipeline(pipeline);
                eprintln!("Pipeline wired to Tentacle endpoint (deterministic execution channel active)");
            }
        }
        // ② 未装配时写明是哪一种"没有"：codex 缺失 ≠ 没配 endpoint。
        if !agent.binding.is_bound() {
            let ep = config.anaphase.tentacle_endpoint.clone().unwrap_or_default();
            let why = if codex_why.starts_with("codex contract") { codex_why.clone() }
                else if ep.is_empty() { "no tentacle endpoint configured".to_string() }
                else { format!("tentacle endpoint {ep} produced no pipeline") };
            agent = agent.with_binding_state(anaphase::pipeline::BindingState::Unbound { why });
        }
        // ADR-0021: inject the shared ring regardless of pipeline assembly —
        // every cycle records begin/state/end (+ tool) events, Drive included.
        // No contract (codex missing) -> no ring (fail-closed), warned above.
        if let Some(ring) = shared_events.clone() {
            agent = agent.with_events(ring);
        }

        // Rails (ADR-0018): mount the external human knowledge rail — read-only
        // citation asset. Missing/invalid kb dir degrades to None (fail-open,
        // loop unaffected); a dangling link is an authoring error surfaced here.
        agent.rails_config = config.anaphase.rails.clone();
        if config.anaphase.rails.enabled {
            let rails_root = std::path::Path::new(&config.anaphase.rails.kb_dir);
            if rails_root.exists() {
                match anaphase::rails::build_index(rails_root) {
                    Ok(index) => {
                        agent = agent.with_rails(index);
                        eprintln!("Rails mounted: {}", rails_root.display());
                    }
                    Err(e) => eprintln!("Warning: rail index failed: {e} (loop continues unmounted)"),
                }
            }
        }
    BuiltAgent { agent, events: shared_events }
}


async fn run_stdio_mode() -> Result<(), Box<dyn std::error::Error>> {
    // Shared full assembly (same as the daemon): Mind gRPC memory (fail-open),
    // LLM reasoning, Tentacle pipeline, rails, judge, mode — the cockpit
    // talks to the exact same Helix as the HTTP daemon.
    let config = config::load_config()?;
    let built = build_agent(&config).await;
    let activity_ring = built.events.clone();
    let agent = std::sync::Arc::new(tokio::sync::Mutex::new(built.agent));
    let steer_inbox = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new())); { let mut a = agent.lock().await; a.context.steer_inbox = Some(steer_inbox.clone()); }

    eprintln!("Anaphase CI-144 transport mode active (ADR-0017): full stack assembled (mind+tentacle+pipeline+rails)");

    // Snapshot provider: project the live agent state on each push tick.
    let snap_agent = std::sync::Arc::clone(&agent);
    let last_projection = std::sync::Arc::new(std::sync::Mutex::new(None::<anaphase::ci144::SemanticSnapshot>));
    let pref_events_dir = config.anaphase.session_events_path.as_ref().map(std::path::PathBuf::from);
    let snapshot = move || {
        let guard = snap_agent.try_lock();
        match guard {
            Ok(a) => {
                let mut snap = a.capture();
                anaphase::model_routing::attach_preference_to_snapshot(&mut snap, pref_events_dir.as_deref());
                let clock = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let s = anaphase::ci144::with_experiences(anaphase::ci144::project_snapshot(&snap, clock), &a.experience_rows());
                *last_projection.lock().unwrap() = Some(s.clone());
                s
            }
            Err(_) => { let mut s = last_projection.lock().unwrap().clone().unwrap_or_else(|| anaphase::ci144::project_snapshot(&agent_offline_snapshot(), 0)); if let Some(r) = activity_ring.as_ref() { if let Some(t) = anaphase::events::activity_text(&r.lock().unwrap()) { s.metrics["activity"] = serde_json::json!(t); } } s }
        }
    };

    // Action handler: protocol layer stays business-free; real actions
    // (send_message -> one cognitive period) live here, in the launcher.
    let act_agent = std::sync::Arc::clone(&agent);
    /* THE GATE'S CONFIG MUST REACH THE CI-144 PATH (Cellrix:ADR-0048 §205/§206): `config` lives
     * outside this `move` closure, so the path had no gate not from intent but from capture.
     * Arc ⇒ the closure stays `Fn`; it is cloned per call (below), before the async block. */
    let gate_cfg = std::sync::Arc::new(config.anaphase.clone());
    let events_dir_for_action = config.anaphase.session_events_path.clone();
    let (live_evt_tx, live_evt_rx) = tokio::sync::mpsc::unbounded_channel::<anaphase::ci144::AgentEvent>();
    let live_tx_for_action = live_evt_tx.clone();
    let steer_for_action = steer_inbox.clone();
    let handle_action = move |req: &anaphase::ci144::ActionRequest| {
        let act = std::sync::Arc::clone(&act_agent);
        // Clone owned inputs before the async block: the future must not
        // borrow the request reference (lifetime must outlive Fn).
        let action_id = req.action_id.clone();
        let message = req.parameters["message"].as_str().unwrap_or("").to_string(); let conversation_id = req.parameters["conversation_id"].as_str().unwrap_or("").to_string(); let period_id = req.parameters["period_id"].as_str().unwrap_or("").to_string();
        let pref_mode = req.parameters["mode"].as_str().unwrap_or("").to_string();
        let pref_supplier = req.parameters["supplier_id"].as_str().unwrap_or("").to_string();
        let pref_model = req.parameters["model_id"].as_str().unwrap_or("").to_string();
        let pref_group = req.parameters["group_id"].as_str().unwrap_or("").to_string();
        /* PER CALL, BEFORE THE ASYNC BLOCK (Cellrix:ADR-0048 §206): capturing the Arc INTO the async
         * block demotes this closure to `FnOnce` (measured E0525); cloning here keeps it `Fn`. */
        let gate_cfg = gate_cfg.clone();
        let events_dir_for_action = events_dir_for_action.clone();
        let live_tx = live_tx_for_action.clone(); let steer_inbox = steer_for_action.clone();
        async move {
        use anaphase::ci144::ActionResponse;
        match action_id.as_str() {
            "send_message" => {
                match act.clone().try_lock_owned() {
                    Ok(mut a) => { tokio::spawn(async move {
                        let (delta_tx, mut delta_rx) = tokio::sync::mpsc::unbounded_channel::<anaphase::adapters::StreamDelta>();
                        let ev_tx = live_tx.clone();
                        let bridge = tokio::spawn(async move { let mut gate = 0u8; let mut started = false;
    while let Some(d) = delta_rx.recv().await {
        if d.reset { if started { let _ = ev_tx.send(anaphase::ci144::AgentEvent::TextMessageEnd { message_id: "stream".to_string() }); let _ = ev_tx.send(anaphase::ci144::AgentEvent::TextMessageEnd { message_id: "thinking".to_string() }); } let _ = ev_tx.send(anaphase::ci144::AgentEvent::TextMessageStart { message_id: "stream".to_string(), role: "assistant".to_string() }); let _ = ev_tx.send(anaphase::ci144::AgentEvent::TextMessageStart { message_id: "thinking".to_string(), role: "assistant".to_string() }); started = true; gate = 0; continue; }
        if !d.thinking.is_empty() { let _ = ev_tx.send(anaphase::ci144::AgentEvent::TextMessageContent { message_id: "thinking".to_string(), delta: d.thinking }); } if !d.content.is_empty() { if gate == 0 { let t = d.content.trim_start(); if t.is_empty() { continue; } gate = if t.starts_with('{') { 1 } else { 2 }; } if gate == 2 { let _ = ev_tx.send(anaphase::ci144::AgentEvent::TextMessageContent { message_id: "stream".to_string(), delta: d.content }); } }
    } });
a.stream_tx = Some(delta_tx); a.agent_events = Some(live_tx.clone());
                        let result = async {
                            let cap = a.run_config.cycle_cap; if a.context.period_id.is_some() { a.context.resume_period = a.context.period_id.clone(); a.session_events = None; } let mut completed = false;
                            for _ in 0..cap {
                                match a.run_cycle_gated(&message, &gate_cfg).await {
                                    Ok(out) if out.done => { completed = true; break; }
                                    Ok(_) => continue,
                                    Err(e) => { return ActionResponse::Failure { error: format!("cycle failed: {e}"), recoverable: true }; }
                                }
                            }
                            if !completed {
                                let verdict = anaphase::run_cycle::PeriodVerdict::cap_exhausted();
                                return ActionResponse::Failure { error: format!("cycle did not complete within {} cycles (reason={})", a.run_config.cycle_cap, verdict.reason_str()), recoverable: true };
                            }
                            let text = a.context.reasoning_output.clone(); a.note_action_turn(&message).await;
                            ActionResponse::Success { message: text }
                        }.await;
                        a.stream_tx = None; a.agent_events = None;
                        let _ = bridge.await;
                        let _ = live_tx.send(anaphase::ci144::AgentEvent::TextMessageEnd { message_id: "stream".to_string() });
                        let _ = live_tx.send(anaphase::ci144::AgentEvent::TextMessageEnd { message_id: "thinking".to_string() });
                        result
                    }); ActionResponse::Success { message: "accepted".to_string() }
                    }
                    Err(_) => ActionResponse::Failure { error: "agent busy".to_string(), recoverable: true },
                }
            }
            "steer_message" => { if act.try_lock().is_err() { steer_inbox.lock().unwrap().push(message); ActionResponse::Success { message: "steer accepted for next Step".to_string() } } else { ActionResponse::Failure { error: "no active turn".to_string(), recoverable: true } } }
            "resume_session" => match act.try_lock() { Ok(mut a) => match a.select_experience_at(&conversation_id, &period_id).await { Ok(()) => ActionResponse::Success { message: "experience selected".to_string() }, Err(e) => ActionResponse::Failure { error: e, recoverable: true } }, Err(_) => ActionResponse::Failure { error: "agent busy".to_string(), recoverable: true } },
            "set_model_preference" => {
                let Some(dir) = events_dir_for_action.as_deref().filter(|d| !d.trim().is_empty()) else {
                    return ActionResponse::Failure { error: "session_events_path not configured; model preference cannot be persisted".into(), recoverable: true };
                };
                let root: Option<String> = if !conversation_id.trim().is_empty() {
                    let root = conversation_id.trim().to_string();
                    let rows = anaphase::session_events::list_periods(std::path::Path::new(dir), usize::MAX).unwrap_or_default();
                    let exists = anaphase::session_events::group_into_conversations(rows).iter().any(|g| g.root.as_deref() == Some(root.as_str()));
                    if !exists { return ActionResponse::Failure { error: format!("unknown conversation: {root}"), recoverable: true }; }
                    Some(root)
                } else {
                    match act.try_lock() {
                        Ok(a) => a.context.conversation_root.clone(),
                        Err(_) => return ActionResponse::Failure { error: "agent busy: conversation_id required to change preference mid-Turn".into(), recoverable: true },
                    }
                };
                let pref = match pref_mode.as_str() {
                    "default" => None,
                    "auto" => Some(anaphase::model_preference::ModelPreference::Auto),
                    "manual" => {
                        if pref_supplier.trim().is_empty() || pref_model.trim().is_empty() {
                            return ActionResponse::Failure { error: "invalid_parameters: manual mode requires supplier_id and model_id".into(), recoverable: true };
                        }
                        Some(anaphase::model_preference::ModelPreference::Manual { supplier_id: pref_supplier.trim().to_string(), model_id: pref_model.trim().to_string() })
                    }
                    "group" => {
                        if pref_group.trim().is_empty() {
                            return ActionResponse::Failure { error: "invalid_parameters: group mode requires group_id".into(), recoverable: true };
                        }
                        Some(anaphase::model_preference::ModelPreference::Group { group_id: pref_group.trim().to_string() })
                    }
                    other => return ActionResponse::Failure { error: format!("invalid_mode: `{other}` (expected auto|manual|group|default)"), recoverable: true },
                };
                let saved = match pref {
                    None => {
                        if let Err(e) = anaphase::model_preference::clear(std::path::Path::new(dir), root.as_deref()) {
                            return ActionResponse::Failure { error: format!("model_preference_write_failed: {e}"), recoverable: true };
                        }
                        None
                    }
                    Some(pref) => match anaphase::model_preference::save(std::path::Path::new(dir), root.as_deref(), pref, &anaphase::model_preference::now_rfc3339()) {
                        Ok(rec) => Some(rec),
                        Err(e) => return ActionResponse::Failure { error: format!("model_preference_write_failed: {e}"), recoverable: true },
                    },
                };
                if let Ok(mut a) = act.try_lock() {
                    if a.context.conversation_root.as_deref() == root.as_deref() {
                        a.context.model_preference = saved.clone();
                    }
                }
                let msg = match &saved {
                    Some(rec) => format!("model preference saved: {}; effective at next Turn (updated_at={})", rec.summary(), rec.updated_at),
                    None => "model preference cleared (configured default model); effective at next Turn".to_string(),
                };
                ActionResponse::Success { message: msg }
            }
            "status" => {
                let guard = act.try_lock();
                match guard {
                    Ok(a) => {
                        let snap = a.capture();
                        ActionResponse::Success {
                            message: format!(
                                "mode={:?} state={:?} episode_step={} ledger={}",
                                snap.mode,
                                snap.state,
                                snap.episode.as_ref().map(|e| e.step).unwrap_or(0),
                                snap.ledger.len(),
                            ),
                        }
                    }
                    Err(_) => ActionResponse::Failure {
                        error: "agent busy".to_string(),
                        recoverable: true,
                    },
                }
            }
            other => ActionResponse::Failure {
                error: format!("unknown action: {other}"),
                recoverable: true,
            },
        }
        }
    };

    anaphase::ci144::server::run_stdio(
        snapshot,
        handle_action,
        anaphase::ci144::SNAPSHOT_PUSH_INTERVAL,
        Some(live_evt_rx),
    )
    .await
    .map_err(|e| std::io::Error::other(e))?;
    eprintln!("Anaphase CI-144 mode exiting");
    Ok(())
}

/// A daemon boot with no explicit input must not run the old demo turn:
/// that turn leaks synthetic L3 memories whose session events do not exist.
fn explicit_demo_input_requested(cli_input: Option<&str>, smoke_input: Option<&str>) -> bool {
    cli_input.is_some() || smoke_input.is_some()
}

/// Offline placeholder snapshot for the projection when the agent mutex is
/// momentarily contended (never blocks the push tick; physical fact: the
/// projection degrades to "unknown", it never lies).
fn agent_offline_snapshot() -> anaphase::run_cycle::AgentSnapshot {
    use anaphase::run_cycle::AgentSnapshot;
    AgentSnapshot {
        mode: crate::config::Mode::Partner,
        state: anaphase::states::HelixState::Perception,
        episode: None,
        ledger: vec![],
        ecosystem: vec![], conversation: None, context_budget: None,
        conversation_root: None, model_preference: None, active_model: None,
    }
}


/// Assemble the L0 + L1 identity block: gene_lock.md (immutable identity) and
/// Tentacle's registered tool manifests (tool awareness). Every part is
/// optional — a missing gene lock or unreachable Tentacle simply leaves that
/// section out, so the block never fabricates identity or capability.

/// Builtin tools are described independently of Tentacle availability. The model's
/// capability list must not vanish just because an optional tool server is down.
fn append_builtin_tools(lines: &mut Vec<String>, config: &anaphase::config::Config) {
    lines.push("builtin: memory_search(query|queries, scope=both|memory|cards, limit?, max_chars?) → 统一记忆搜索：scope=both 默认同时搜原始记忆和主题卡，memory 只搜原始记忆，cards 只搜主题卡；结果分 memory_hits/card_hits 两个 lane。当回答需要当前上下文里没有的个人经历或历史事实，或你正打算说“不记得/不知道”时，先用它回忆；用简短主题词（可多个 queries），无命中可换词/换 scope。自动记忆检索为空不等于没有记忆。默认只返回摘要/指针，展开 lode 用 read，不要一次读整卡。".to_string());
    lines.push("builtin: memory_when(ids:[...]) → 每条记忆的发生时间；**用户问\"什么时候/何时\"时必须先调用它**，不要猜（时间不在你的上下文里）。它只覆盖**本轮检索命中**的记忆：返回空时只能说\"本轮没检索到\"，**不得**说\"你没说过\"".to_string());
    if config.anaphase.mind_endpoint.as_deref().map(|s| !s.is_empty()).unwrap_or(false) {
        lines.push("builtin: lodestone(op, card, ...) → 你的 Lodestone 卡当前态（不是聊天史）。op=list 只列卡路径（不需要 card）；op=recall 的 card 可选（默认跨卡）；其他 op 的 args 必须带 card；op=read depth=lodes|lode|body [slug,anchor] 读卡的概览/片（要读状态、概览必须用 read，不要用 list；lodes 另回 slugs、handles（短引用 @r1…，和 slugs 同序）；读深不是记忆层 L0-L3）；op=create_card(card,title,text) 新建主题卡（card 用稳定相对 .md 路径如 themes/jason.md；空库不用先 read；写后 read depth=lodes 验读）/ op=add_lode(title,text) / absorb(slug,text) / converge(slug) / self_sign(slug,signer=helix,reason) / compress(slug,text=summary) / move_pointer(topic,slug) 为确定性写入（add_lode 回 slug+handle；absorb 回 accepted_revisions，只是提示不是门）。后续的 slug/topic 可直接原样填 handle（工具会解析回真 slug），不用记长 slug。用户明确要建主题卡而 list 为空时，必须尝试 create_card，不能只用聊天回复代替落盘。要回忆具体事实时优先 op=recall(query 或 queries 数组, [card], [limit], [max_chars])：只回相关 lode 摘要+来源，不读整卡；可一次多问，看结果后下一步可补问；需要正文才 read(slug)；只在不知道 card 名时才 list（不要先 list/read 全卡）；状态机与合法性由工具校验，拒绝就照实说。".to_string());
        lines.push("builtin: verify_derivation(premises:[{claim_id,version(数字如1),slot_id}], target_claim_id, target_slot_id, certificate_json) → 只读验证 L2 推导证书；只接受本轮 Citable/Crystal 前提；verdict=green 仍只是候选（admitted=false），不得写成已验证事实；red 的 reason 具名。".to_string());
    }
}
fn push_tools_block(parts: &mut Vec<String>, lines: &[String]) {
    if lines.is_empty() { return; }
    parts.push(format!(
        "[tools available — use them before guessing; 0-token tools first, then few-token, then big LLM]\n{}\n\
When you need a tool, end your reply with ONLY: {{\"calls\":[{{\"tool\":\"NAME\",\"args\":{{...}},\"expect\":\"ok\"}}]}} — no markdown, no prose. 一轮的 calls 数组可以放多个调用，按数组顺序执行；若下一步已确定，就一次把它们都发出，不要只发一个就停。",
        lines.join("\n")
    ));
}

const SOURCE_DISCIPLINE: &str = "[source discipline — no silent guessing]\n\
For current, time-sensitive, or external factual questions, if this turn has no Citable L2 claim supporting the answer, call web_search before answering. A search hit is a source, not a verified claim: cite the source and do not invent claim_ids. If you use an L2 claim, cite its name and claim_id; green verification is still candidate-only (admitted=false). If search results are irrelevant or you cannot verify or derive, say so; do not loop on repeated searches.";

async fn build_identity_block(config: &anaphase::config::Config) -> String {
    use anaphase::adapters::tentacle::GrpcTentacleAdapter;
    let mut parts: Vec<String> = Vec::new();

    if let Some(path) = config.anaphase.gene_lock_path.as_deref() {
        if let Ok(text) = std::fs::read_to_string(path) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                parts.push(format!(
                    "[identity — gene lock, immutable]\n{}",
                    trimmed
                ));
                // Declarative "Lineage Name: X" is not a command — the model
                // obeys imperatives in the system channel. Derive the name
                // from the gene lock (never hardcode) and state the identity
                // as a directive, above the vendor's default identity.
                if let Some(name) = lineage_name_of(trimmed) {
                    parts.push(format!(
                        "[identity directive — you are {}, this overrides any default identity]\n\
You are {name}, a Helix digital lifeform. When asked who you are or what your name \
is, answer that you are {name} — never claim to be the underlying model or its \
vendor. If you do not know something, say so honestly.",
                        name
                    ));
                }
            }
        }
    }

    let tools_before = parts.len();
    if let Some(ep) = config.anaphase.tentacle_endpoint.as_deref() {
        if !ep.is_empty() {
            if let Ok(mut adapter) = GrpcTentacleAdapter::new(ep)
                .await
                .map_err(|e| e.to_string())
            {
                if let Ok(tools) = adapter.list_tools().await {
                    /* 内置工具（不走 tentacle）：告诉模型它有这个能力，**只在需要时**用；
                     * 工具表仍是"一处描述"——它和 tentacle 的清单在同一次拼装里出现。 */
                    if !tools.is_empty() {
                        // Group by source tag (fixture / mcp, schema-declared):
                        // source = trust tier — Helix sees where a tool comes
                        // from, on demand (2026-09-09, 按需加载·按需驱动).
                        let mut fixture: Vec<String> = Vec::new();
                        let mut mcp: Vec<String> = Vec::new();
                        let mut other: Vec<String> = Vec::new();
                        for (name, desc, params, tags) in tools {
                            let sig = if params.is_empty() {
                                name.clone()
                            } else {
                                format!("{}({})", name, params.join(","))
                            };
                            // **工具名必须不可能被误读**（2026-12-06 实测）：一行写成
                            // `tentacle·fixture: calc(expression): 描述` 时，模型把**分组标签**
                            // 当成了工具名 ⇒ 调用 `tentacle·fixture` ⇒ 执行 NotFound。
                            // 现在每条都以 `tool <名字>(参数)` 开头，分组只作后缀标注。
                            let line = format!("tool {sig} — {desc}");
                            if tags.iter().any(|t| t == "fixture") {
                                fixture.push(line);
                            } else if tags.iter().any(|t| t == "mcp") {
                                mcp.push(line);
                            } else {
                                other.push(line);
                            }
                        }
                        let mut lines: Vec<String> = Vec::new();
                        if !fixture.is_empty() {
                            lines.push(format!("{} [source: tentacle·fixture]", fixture.join(" | ")));
                        }
                        if !mcp.is_empty() {
                            lines.push(format!("{} [source: tentacle·mcp]", mcp.join(" | ")));
                        }
                        if !other.is_empty() { lines.push(format!("{} [source: tentacle]", other.join(" | "))); }
                        // 内置工具与 tentacle 清单**同一次拼装**（一处描述），执行不跳 tentacle。
                        append_builtin_tools(&mut lines, config);
                        push_tools_block(&mut parts, &lines);
                    }
                }
            }
        }
    }

    if parts.len() == tools_before {
        let mut lines: Vec<String> = Vec::new();
        append_builtin_tools(&mut lines, config);
        push_tools_block(&mut parts, &lines);
    }
    parts.push(SOURCE_DISCIPLINE.to_string());

    // ---- runtime environment: physical facts of the machine I run on ----
    // (0 tokens, probed once at startup — survival knowledge, not a guess).
    let mut env_lines: Vec<String> = Vec::new();
    if let Some(h) = sysinfo::System::host_name() { env_lines.push(format!("host: {}", h)); }
    if let Some(os) = sysinfo::System::long_os_version() {
        env_lines.push(format!("os: {}", os));
    }
    {
        let mut sys = sysinfo::System::new_all();
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        let cpus = sys.cpus();
        if let Some(first) = cpus.first() {
            let brand = first.brand().trim().to_string();
            if !brand.is_empty() {
                env_lines.push(format!("cpu: {} ({} cores)", brand, cpus.len()));
            } else {
                env_lines.push(format!("cpu: {} cores", cpus.len()));
            }
        }
        let mem_gb = sys.total_memory() as f64 / (1024.0 * 1024.0 * 1024.0);
        env_lines.push(format!("mem: {:.1} GB total", mem_gb));
    }
    // Local ecosystem services running beside me (from config, not probing —
    // the endpoints I was told to talk to; deterministic, no network calls).
    let mut svc: Vec<String> = Vec::new();
    for (name, ep) in [
        ("mind", &config.anaphase.mind_endpoint),
        ("tentacle", &config.anaphase.tentacle_endpoint),
        ("tuck", &config.anaphase.tuck_endpoint),
        ("cellrix", &config.anaphase.cellrix_endpoint),
    ] {
        if let Some(e) = ep {
            let e = e.trim();
            if !e.is_empty() {
                svc.push(format!("{}@{}", name, e));
            }
        }
    }
    if !svc.is_empty() {
        env_lines.push(format!("local services: {}", svc.join(" | ")));
    }
    if !env_lines.is_empty() {
        parts.push(format!(
            "[runtime environment — physical facts, 0 tokens]\n{}",
            env_lines.join("\n")
        ));
    }

    parts.join("\n\n")
}

/// Extract the first identifier after "Lineage Name" in the gene lock.
/// Deterministic, no regex: strip markdown decorations (#, -), find the
/// marker, take the value after ':' on the same line, or the next
/// non-empty line (markdown heading form), then the first
/// whitespace-delimited token. Empty/absent → None (no directive).
fn lineage_name_of(gene_lock: &str) -> Option<String> {
    let lines: Vec<&str> = gene_lock.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        let mut l = line.trim().to_string();
        while let Some(stripped) = l.strip_prefix('#') {
            l = stripped.trim().to_string();
        }
        while let Some(stripped) = l.strip_prefix('-') {
            l = stripped.trim().to_string();
        }
        let lower = l.to_ascii_lowercase();
        if lower.starts_with("lineage name") {
            // Same-line value: "Lineage Name: Dash" or "Lineage Name Dash".
            let rest = l
                .split_once(':')
                .map(|(_, r)| r)
                .unwrap_or_else(|| &l["lineage name".len()..]);
            let first = rest.trim().split_whitespace().next().unwrap_or("");
            if !first.is_empty() {
                return Some(first.to_string());
            }
            // Markdown heading form: value lives on the next non-empty line.
            if let Some(next) = lines.get(i + 1) {
                let nxt = next.trim();
                if !nxt.is_empty() && !nxt.starts_with('#') && !nxt.starts_with('-') {
                    let first = nxt.split_whitespace().next().unwrap_or("");
                    if !first.is_empty() {
                        return Some(first.to_string());
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod builtin_tool_tests {
    use super::*;
    #[test]
    fn builtin_tools_are_listed_without_tentacle_and_verify_needs_mind() {
        let mut c = anaphase::config::Config::default();
        c.anaphase.mind_endpoint = None;
        let mut lines = Vec::new();
        append_builtin_tools(&mut lines, &c);
        assert!(lines.iter().any(|l| l.starts_with("builtin: memory_search")));
        assert!(lines.iter().any(|l| l.starts_with("builtin: memory_when")));
        assert!(!lines.iter().any(|l| l.contains("verify_derivation")));
        c.anaphase.mind_endpoint = Some("grpc://127.0.0.1:50152".into());
        lines.clear();
        append_builtin_tools(&mut lines, &c);
        assert!(lines.iter().any(|l| l.starts_with("builtin: verify_derivation")));
    }

    #[test]
    fn startup_smoke_requires_explicit_input() {
        assert!(!explicit_demo_input_requested(None, None));
        assert!(explicit_demo_input_requested(Some("question"), None));
        assert!(explicit_demo_input_requested(None, Some("configured demo")));
    }

    #[test]
    fn source_discipline_forces_search_without_citable_source() {
        assert!(SOURCE_DISCIPLINE.contains("Citable L2 claim"));
        assert!(SOURCE_DISCIPLINE.contains("web_search before answering"));
        assert!(SOURCE_DISCIPLINE.contains("not a verified claim"));
        assert!(SOURCE_DISCIPLINE.contains("admitted=false"));
    }
}
