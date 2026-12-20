//! The wire vocabulary and the append-only per-period sink.

use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::trace::Redaction;
use super::naming::{freeze_name, period_name, rename_period};


#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventType {
    /// A cognitive period started (run_cycle entered the state machine).
    TurnStart,
    /// The human's raw input, redacted on write.
    UserMessage,
    /// Memory/craft injection folded into the prompt (summary only).
    ContextInject,
    /// The Reasoning adapter's output (attempt), redacted on write.
    Attempt,
    /// Private reasoning (thinking) streamed by the model, redacted on
    /// write. Display-only — never participates in criteria.
    Think,
    /// A tool call assembled into the deterministic job (args summary).
    ToolCall,
    /// A tool execution result (evidence row summary, with outcome).
    ToolResult,
    /// One deterministic criteria check (judge/gate/expect/actual/reason).
    Check,
    /// The criteria verdict (MET / UNMET / blocked).
    Verdict,
    /// The assistant's final answer of the period (the deliverable that
    /// closes the ProveTrack chain: user → think → attempt → tools → verdict →
    /// reply → end). Empty reply = the honest zero-length answer, emitted
    /// anyway so the chain never silently loses the deliverable.
    AssistantReply,
    /// Token accounting of ONE upstream round trip (ADR-0038). A period has
    /// three call sites — the retry loop (streamed or buffered, N times) and
    /// the tool-evidence finalize — so this is emitted once per round trip,
    /// not once per period; the per-period total is derived on read, never
    /// accumulated on write.
    ///
    /// Display-only, exactly like `Think`: it is disclosure, never evidence
    /// for criteria. The token-budget circuit breaker (DNA principle 7) reads
    /// `EnergyContext.token_budget` — a different data path, not this event.
    Usage,
    /// Per-Turn model route audit (FlowModus decision + single-credential
    /// boundary). Never contains API keys; records success or a named error.
    ModelRoute,
    /// The period ended and returned to Perception.
    TurnEnd,
    Activity,
    /// D0 — THE TOMBSTONE (Cellrix:ADR-0048 §311): the period is deleted AS A FACT, and the readers hide it,
    /// while every byte stays on disk. Deletion is three knobs, not one button: this is the first
    /// (`D1` GC and `D2` content destruction are separate and later). A tombstone is an EVENT because
    /// the WAL is the single source of truth — a sidecar flag would be a second one.
    Tombstone,
    /// The third layer's own act (Cellrix:ADR-0048 §321): a ref was set, moved or cleared. It is written INTO THE
    /// TARGET PERIOD'S STREAM so that the grace anchor and the object it protects share ONE stream — cross-
    /// stream timestamps are not comparable, and a second book would be exactly that mistake.
    RefMove,
    /// D1 — THE PURGE FACT (Cellrix:ADR-0048 §329): a physical delete HAPPENED. Without this row a replay would
    /// revive the object (measured in the reviewer's sandbox: [4,5,6] came back), so the fact is an event in
    /// the SAME stream as the object, under the same writer lock as every other append.
    Purge, FrameworkNote,
}

impl EventType {
    pub fn as_str(&self) -> &'static str {
        match self {
            EventType::TurnStart => "turn/start", EventType::UserMessage => "user/message",
            EventType::ContextInject => "context/inject",
            EventType::Attempt => "assistant/attempt",
            EventType::Think => "assistant/think",
            EventType::ToolCall => "tool/call", EventType::ToolResult => "tool/result",
            EventType::Check => "check/status",
            EventType::Verdict => "verdict/status",
            EventType::AssistantReply => "assistant/reply",
            EventType::Usage => "assistant/usage",
            EventType::ModelRoute => "assistant/model_route",
            EventType::TurnEnd => "turn/end",
            EventType::Activity => "activity",
            EventType::Tombstone => "period/tombstone",
            EventType::RefMove => "ref/move",
            EventType::Purge => "period/purge", EventType::FrameworkNote => "framework/note",
        }
    }
}

/// One append-only stream row.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    /// This period's ALLOCATED identity (`period_id`). The row carries it so
    /// consumers never have to read identity out of a file path, and so a
    /// merged multi-period view can tell two runs of the same input apart.
    /// Empty only on rows written before this field existed (legacy files).
    #[serde(default)]
    pub period_id: String,
    /// The DERIVED replay handle (`fnv64` of the input). Same join key as the
    /// body trace and the Tuck audit chain. This is a content digest, NOT an
    /// identity: two runs of one input share it. Never use it as a parent
    /// pointer or as a lookup key that expects a single period.
    #[serde(default)]
    pub job_id: String,
    /// Row number WITHIN this period. It restarts at 0 for every period, so it
    /// is NOT comparable across periods — the unique row key is the pair
    /// `(period_id, seq)`. A reader that treats bare `seq` as global will
    /// mistake two periods' rows for duplicates of each other.
    pub seq: u64,
    /// RFC3339 timestamp from the injected clock (replayable).
    pub time: String,
    pub data: Value,
}

/// Append-only per-period event sink. Writes are non-fatal at the call
/// site: the cognitive loop must not die on a stream write, mirroring the
/// reasoning trace contract.
pub struct SessionEventStream {
    seq: u64,
    path: PathBuf,
    file: fs::File,
    redact: Redaction,
    /// The period's own identity. The stream knows where it lives and which
    /// period it is, so features that need the `.name` sidecar do not have to
    /// re-derive them from the file path.
    dir: PathBuf,
    /// Allocated identity of this period — the file's name and the `parent`
    /// target. Distinct per run, even for a repeated input.
    period_id: String,
    /// Derived replay handle of this period's input. Carried for the join with
    /// the body trace and the audit chain; never used as a lookup key.
    job_id: String,
}

impl SessionEventStream {
    /// Open (create) the stream for one period under `dir`.
    ///
    /// The file is named after `period_id`, so a repeated input lands in a NEW
    /// file rather than overwriting the earlier run. That is what removed the
    /// old `.truncate(true)`: a fresh name needs no clearing, and clearing was
    /// what discarded history a still-referenced parent depended on (K-006).
    pub fn open(
        dir: PathBuf,
        period_id: &str,
        job_id: &str,
        redact: Redaction,
    ) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{period_id}.events.jsonl"));
        /* ★ 追加而非覆盖（C-082）：同一 period 在一个周期里会被打开多次（周期入口 + Reasoning
         * 兜底），而 `write(true)` 从 offset 0 起写 ⇒ 后开的句柄**覆盖**先写下的行，文件最后只剩
         * 「最后一次 open 之后」的 3 行（turn/start… 被吃掉）。`open_append` 早就存在且文档写明
         * 了同一事故（Cellrix:ADR-0048 §319）——这里是同一事故的第二处。
         * 用 append 保留已写行；seq 仍从 0 起（同进程单句柄），不重排既有行。 */
        let file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            // Deliberately NOT truncating. Reaching an existing name here would
            // mean two periods share an identity, which is a bug to surface
            // rather than to paper over by clearing the file.
            .open(&path)?;
        Ok(SessionEventStream {
            seq: 0,
            path,
            file,
            redact,
            dir,
            period_id: period_id.to_string(),
            job_id: job_id.to_string(),
        })
    }

    /// Append-mode open for a stream that ALREADY EXISTS (Cellrix:Cellrix:ADR-0048 §319).
    ///
    /// `open` carries `seq` from 0 and writes at offset 0, so a second handle OVERWROTE a period's
    /// history (caught by the criterion "every byte stays on disk"). This opens with `append` and
    /// continues the numbering **from max+1** — never by reusing the last number: two events sharing a
    /// `seq` are indistinguishable in order (0.0000 bits), which is exactly what a deletion's grace anchor
    /// must not be.
    pub fn open_append(
        dir: PathBuf,
        period_id: &str,
        job_id: &str,
        redact: Redaction,
    ) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{period_id}.events.jsonl"));
        let last = last_seq_or_refuse(&path)?;
        /* A MISSING TRAILING NEWLINE CONCATENATES TWO ROWS (Cellrix:ADR-0048 §325, measured). Appending to a file
         * whose last row has no `\n` put the new object on the SAME line as the old one, and every reader
         * that parses JSONL line by line then crashed — three suites went red, and the cause was this
         * writer, not their invocation. The guard is here, at the only place that appends. */
        if last > 0 {
            if let Ok(existing) = fs::read(&path) {
                if existing.last().map(|b| *b != b'\n').unwrap_or(false) {
                    let mut f = fs::OpenOptions::new().append(true).open(&path)?;
                    use std::io::Write;
                    f.write_all(b"\n")?;
                }
            }
        }
        let file = fs::OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(SessionEventStream {
            seq: last + 1,
            path,
            file,
            redact,
            dir,
            period_id: period_id.to_string(),
            job_id: job_id.to_string(),
        })
    }

    /// Append one event. `time` comes from the caller (injected clock).
    /// The data payload is redacted recursively before it touches disk.
    pub fn emit(&mut self, time: &str, event_type: EventType, data: Value) -> io::Result<()> {
        let row = SessionEvent {
            event_type: event_type.as_str().to_string(),
            period_id: self.period_id.clone(),
            job_id: self.job_id.clone(),
            seq: self.seq,
            time: time.to_string(),
            data: self.redact_value(data),
        };
        self.seq += 1;
        let line = serde_json::to_string(&row)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
        writeln!(self.file, "{line}")?;
        Ok(())
    }

    /// Path the stream writes to (for status/diagnostics).
    /// This period's allocated identity. The stream is the only thing that
    /// knows it for certain (file name and `parent` target share this value),
    /// so callers that must report it read it here instead of re-deriving it.
    pub fn period_id(&self) -> &str {
        &self.period_id
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    /// Recursive string redaction: credentials never reach the stream.
    fn redact_value(&self, value: Value) -> Value {
        match value {
            Value::String(s) => Value::String(self.redact.apply(&s)),
            Value::Object(mut map) => {
                for (_, v) in map.iter_mut() {
                    *v = self.redact_value(v.take());
                }
                Value::Object(map)
            }
            Value::Array(mut arr) => {
                for v in arr.iter_mut() {
                    *v = self.redact_value(v.take());
                }
                Value::Array(arr)
            }
            other => other,
        }
    }
}

/// Convenience helpers for the common payload shapes (keeps call sites
/// terse and the vocabulary single-sourced).
impl SessionEventStream {
    /// turn/start + user/message + context/inject — the period header.
    /// `detail` (SA-Core choice: tiers distribution + top nodes, provenance
    /// only) and `resume_from` (explicit continuation of a previous
    /// experience) ride on context/inject when present.
    pub fn emit_period_start(
        &mut self,
        time: &str,
        user_input: &str,
        nodes: usize,
        inject_chars: usize,
        resume_from: Option<&str>,
        detail: Option<&Value>,
        // The FACT beside `chars` (the configured budget): what injection actually
        // contributed. `Option`, so "no measurement" stays distinct from zero.
        injected_chars: Option<usize>,
        /* THE MODE, ONLY WHEN IT WAS DECLARED (Cellrix:ADR-0048 §346/§343). `None` leaves the key **ABSENT** — not
         * null, not `Mode::default()` — because "undeclared" must travel as an absence the reader can name
         * (`event_family`/`modeFacts` return `undeclared` for exactly this), never as a value that poses as a
         * choice. The two payloads are built explicitly so the absence is visible in the code. */
        mode: Option<&str>,
        /* **fold 的过程面读数**（2026-12-15 · 补静音仪器缺口）：只增字段，不改提示内容。
         * `None` 时该键**缺席**（与 `injected_chars=None` 同规矩：不测量 ≠ 0）。 */
        fold_report: Option<&Value>,
    ) -> io::Result<()> {
        let start_payload = match mode {
            Some(m) => json!({ "mode": m }),
            None => json!({}),
        };
        self.emit(time, EventType::TurnStart, start_payload)?;
        self.emit(
            time,
            EventType::UserMessage,
            json!({ "text": user_input }),
        )?;
        // Freeze the card title at creation.
        //
        // The title must NOT drift. It used to be recomputed on every render from
        // `first_ts`, so rewriting a timestamp renamed the card — and ADR-0041
        // records that timestamps DO get rewritten when a job id is reused. The
        // `.name` sidecar already exists for human renames, so the automatic title
        // simply joins that slot and is written ONCE, here, from the first user
        // message: stable by construction, meaningful, and timezone-free (the panel
        // formats local time by design, so the backend must never bake a zone into
        // a stored string).
        //
        // An empty input writes nothing, leaving those periods to the panel's
        // time-based fallback: tolerant degradation, never an empty card title.
        //
        // The sidecar is keyed by `period_id` so the title belongs to the run
        // that froze it; two runs of one input each own their own card title.
        //
        // `rename_period` validates the id and requires the allocated form, so
        // this is a no-op for the short ids tests use. Ignoring that error is
        // deliberate: a missing title must never fail a period write.
        if period_name(&self.dir, &self.period_id).is_none() {
            if let Some(name) = freeze_name(user_input) {
                let _ = rename_period(&self.dir, &self.period_id, &name);
            }
        }
        let mut data = json!({ "nodes": nodes, "chars": inject_chars });
        if let Some(r) = resume_from {
            data["resume_from"] = json!(r);
        }
        if let Some(d) = detail {
            data["choice"] = d.clone();
        }
        if let Some(n) = injected_chars {
            data["injected_chars"] = json!(n);
        }
        if let Some(r) = fold_report { data["fold_report"] = r.clone(); }
        self.emit(time, EventType::ContextInject, data)
    }
}

/// The wall-clock instant as RFC3339. Informational: the GRACE anchor (C12) needs a MONOTONIC clock,
/// which is a different quantity and belongs to the GC's own declaration.
pub fn now_ts() -> String {
    crate::ledger::unix_secs_to_rfc3339(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    )
}

/// The last `seq` in a stream, read WITHOUT silently skipping corruption (Cellrix:ADR-0048 §320, ledger P13).
///
/// A half-written last line means the NEXT number is **unknown**: `max+1` computed from the previous line
/// would RE-USE the number the torn row already claimed, and two events sharing a `seq` are
/// indistinguishable in order. So the two honest endings are: refuse BY NAME, or truncate the torn tail
/// explicitly (`repair_torn_tail`). Skipping is not one of them — it is exactly how the duplicate appears.
fn last_seq_or_refuse(path: &std::path::Path) -> io::Result<u64> {
    let body = match fs::read_to_string(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut last = 0u64;
    for (i, line) in body.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<serde_json::Value>(line) {
            Ok(v) => {
                if let Some(n) = v.get("seq").and_then(|s| s.as_u64()) {
                    last = n;
                }
            }
            Err(e) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "torn event at line {} of {}: {e}. Refusing to append — continuing would RE-USE a seq.                          Repair the tail explicitly with `repair_torn_tail` (this is a named ending, not a skip).",
                        i + 1,
                        path.display()
                    ),
                ))
            }
        }
    }
    Ok(last)
}

/// Drop a torn tail **explicitly**, returning how many BYTES were removed (0 = nothing to repair).
/// The caller decides; the reader never silently skips (Cellrix:ADR-0048 §320).
pub fn repair_torn_tail(path: &std::path::Path) -> io::Result<usize> {
    let body = match fs::read_to_string(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut good = String::new();
    for line in body.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if serde_json::from_str::<serde_json::Value>(line).is_err() {
            break; /* stop at the FIRST torn line: history after corruption is not trustworthy */
        }
        good.push_str(line);
        good.push('\n');
    }
    let dropped = body.len().saturating_sub(good.len());
    if dropped > 0 {
        fs::write(path, good)?;
    }
    Ok(dropped)
}

/// THE OPTIONAL MODE, AND IT DOES NOT FALL BACK (Cellrix:ADR-0048 §345). This lives beside the WRITER of the event
/// payload, not with the config struct: the config field is what a run is configured with, while this is what
/// the payload may carry — and `None` must stay `None`, because substituting `Mode::default()` here is exactly
/// the defect the reviewer named (a default that then claims to be declared). The panel's `undeclared` state
/// exists for this value. (It is also the reason it is not in `config.rs`: the governance scan there reads any
/// `Option<…>` in that file as a config field, and a function parameter is not a field.)
pub fn mode_wire_opt(mode: Option<crate::config::Mode>) -> Option<&'static str> {
    mode.map(crate::config::mode_wire)
}
