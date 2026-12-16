//! Reading periods back: one period's rows, its summary, and the ordered list.
//!
//! `read_summary` and `read_period` resolve their key the same way: a
//! `period_id` is unique by construction, while a `job_id` matching several
//! periods is an ERROR carrying the candidates — picking one would answer with
//! confidence about the wrong run.

use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::identity::{is_period_id, resolve_one};
use super::naming::period_name;
use super::types_and_stream::{EventType, SessionEvent};


/// One period's conversation summary for explicit continuation (resume):
/// the human's message plus the assistant's attempt, bounded and flattened
/// into "true history" prose. None when the period has neither, or the
/// stream is missing — resuming a vanished episode is a no-op, never an
/// error.
///
/// Resolves the key the same way `read_period` does. An AMBIGUOUS key also
/// yields None here: a resume cannot continue two periods at once, and
/// inventing a summary from an arbitrary one would write a false parent into
/// the stream (the K-004 fault, in a new place). The caller sees the absence
/// and can re-issue with an explicit `period_id`.

/// 逐行解析，**并数出被跳过的坏行**。
///
/// 为什么需要 `skipped`：坏行跳过本身是对的（半写中的文件不该让整个列表失败），
/// 但"跳过"如果不计数，读到的 5 条与"7 条里坏了 2 条"**长得一模一样**（灰态同族）。
/// 这是宽松解析的**唯一实现**：调用方只拿结果，不再各自 `continue`。
fn parse_lines(body: &str) -> (Vec<SessionEvent>, u64) {
    let mut rows = Vec::new();
    let mut skipped = 0u64;
    for line in body.lines() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<SessionEvent>(line) {
            Ok(r) => rows.push(r),
            Err(_) => skipped += 1,
        }
    }
    (rows, skipped)
}

pub fn read_summary(dir: &PathBuf, key: &str, max_chars: usize) -> Option<String> {
    let id = resolve_one(dir, key).ok()?;
    let path = dir.join(format!("{id}.events.jsonl"));
    let Ok(content) = fs::read_to_string(&path) else {
        return None;
    };
    let mut user: Option<String> = None;
    let mut attempt: Option<String> = None;
    let (rows, _skipped) = parse_lines(&content);
    for ev in rows {
        match ev.event_type.as_str() {
            "user/message" => {
                user = ev.data.get("text").and_then(|v| v.as_str()).map(|s| s.to_string())
            }
            "assistant/attempt" => {
                attempt = ev
                    .data
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            }
            _ => {}
        }
    }
    let user = user?;
    let mut out = format!("human said: {}", user.chars().take(max_chars).collect::<String>());
    if let Some(a) = attempt {
        let cut: String = a.chars().take(max_chars).collect();
        if !cut.is_empty() {
            out.push_str("\nhelix answered: ");
            out.push_str(&cut);
        }
    }
    Some(out)
}

/// Read one period's full event stream (on-demand query).
///
/// `key` may be an allocated `period_id` (unique by construction) or a derived
/// `job_id`. A `job_id` that matches several periods is an ERROR carrying the
/// candidates: picking one would answer with confidence about the wrong run.
pub fn read_period(dir: &std::path::Path, key: &str) -> io::Result<Vec<SessionEvent>> {
    let id = resolve_one(dir, key)?;
    let path = dir.join(format!("{id}.events.jsonl"));
    let body = fs::read_to_string(&path)?;
    let mut events = Vec::new();
    for line in body.lines() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<SessionEvent>(line) {
            Ok(e) => events.push(e),
            Err(e) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("bad event row: {e}"),
                ))
            }
        }
    }
    Ok(events)
}

/// (The period-id shape check now lives at the top of this module, alongside
/// the identity-vs-replay-handle rationale. The doc comment above records why
/// the reader refuses non-ids: `resume_from` is MACHINE-READABLE lineage, and
/// the writer once put the human-readable continuation summary in that slot,
/// orphaning 12 of 139 periods on the live stream. History is append-only, so
/// the reader must refuse rather than trust the field.)
/// }

/// One period's list summary (session-management sidebar, ProveTrack v2).
/// Reads only each file's first row (user/message preview + start time)
/// and last row (end time) — on-demand, never a hot index.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PeriodSummary {
    /// This period's ALLOCATED identity. Clients key on this: it is what
    /// `parent` points at, and what distinguishes two runs of one input.
    pub period_id: String,
    /// The DERIVED replay handle of this period's input (join key for the body
    /// trace and the audit chain). Kept because callers still hold it; it may
    /// repeat across rows, so it is NOT usable as a list key.
    pub job_id: String,
    pub first_ts: String,
    pub last_ts: String,
    pub count: u64,
    /// 该 period 文件里**解析失败被跳过**的行数（半写/损坏）。
    /// 0 表示"看到的条数就是文件里的条数"；>0 表示"还有内容没读出来"——
    /// 不给这个数，`count=5` 与"7 行里坏 2 行"无法区分（灰态同族）。
    #[serde(default)]
    pub skipped: u64,
    /// Bounded first-human-prompt preview (protocol default 120 chars).
    pub preview: String,
    /// Bounded assistant reply preview (protocol default 200 chars) — the
    /// deliverable of the period, so a session list is never blind.
    pub reply: String,
    /// Continuation parent (`context/inject.resume_from`): this period is a
    /// direct continuation of that one. Null = a fresh conversation root.
    pub parent: Option<String>,
    /// THE CONVERSATION THIS PERIOD BELONGS TO (Cellrix:ADR-0048 §297): the ROOT of its `parent` chain.
    /// `Some(id)` — the root's own id (a root names itself, a continuation inherits it).
    /// `None` — the chain is TRUNCATED by the requested window: the root is not in it, so the answer
    /// would depend on the window rather than on the data. Absence is NAMED, never guessed.
    /// `job_id` is a content digest and may repeat across rows, so it can never serve as this key.
    pub conversation_id: Option<String>,
    /// Physical model that served the period (ADR-0036): from the upstream
    /// response, not the config declaration. Null = adapter saw no model.
    pub model: Option<String>,
    /// Human-chosen experience name (`{job_id}.name` sidecar), if any.
    pub name: Option<String>,
    /* ── ADR-0049 的**只读投影**（人类 2026-10-09：面板要让 Helix 第一次看见自己）──
     * 三个字段都只**读**侧车，不生产、不写盘；它们挂在**既有** `/v1/sessions` 面上，
     * 因此面板不需要新的「面」。 */
    /// 显式状态（`.state`）。`None` = 没被显式设过（面板据龄期显示 draft/converged）。
    pub status: Option<String>,
    /// 沉底轮次的原位摘要（`.gist`）。
    pub gist: Option<String>,
    /// 驳回的**整本流水账**（`.rejection.log` 的全部行，含撤销）。
    /// **不是当前状态** —— 当前状态是最后一行；面板必须显示整本，否则
    /// 「反悔不是擦除」这条纪律会在展示层被丢掉。`rejected` 是它的派生。
    pub rejection_log: Vec<String>,
    /// 当前是否处于驳回态（= 日志最后一行是 `reject`）。派生自 `rejection_log`。
    pub rejected: bool,
}

/// How many periods are TOMBSTONED (D0) in this store. A named count, because "the list is shorter"
/// and "the list is hiding something" must not be the same reading (Cellrix:ADR-0048 §311).
pub fn count_tombstoned(dir: &std::path::Path) -> io::Result<usize> {
    let mut n = 0usize;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.ends_with(".events.jsonl") {
            continue;
        }
        if let Ok(body) = fs::read_to_string(entry.path()) {
            if body.lines().any(|l| {
                serde_json::from_str::<SessionEvent>(l)
                    .map(|r| r.event_type == EventType::Tombstone.as_str())
                    .unwrap_or(false)
            }) {
                n += 1;
            }
        }
    }
    Ok(n)
}

/// D0's WRITE side is NOT landed yet, and the reason is a criterion, not an opinion (Cellrix:ADR-0048 §311):
/// writing a tombstone through a SECOND `SessionEventStream::open` handle starts at offset 0 (the stream
/// carries its own `seq` and does not append), so the first attempt OVERWROTE the period's history —
/// caught by the test "every byte stays on disk". The fix is an append mode that recovers the last `seq`;
/// until it exists, nothing in this crate writes a tombstone, and the read side below stays inert.
///

/// D0 — WRITE A TOMBSTONE, SAFELY (Cellrix:ADR-0048 §326). The first version used `open`, which carries `seq` from 0
/// and writes at offset 0: it OVERWROTE the period's history (the criterion "every byte stays on disk"
/// caught it, and the writer was withdrawn). Four guards now make it safe, all of them already criteria:
/// `open_append` continues from max+1 · a missing trailing newline is repaired before appending · a torn
/// tail is REFUSED by name (never skipped) · the writer lock names a second writer.
pub fn tombstone_period(dir: &std::path::Path, key: &str, reason: &str) -> io::Result<String> {
    let _writer = super::refs::WriterLock::acquire(dir)?;
    let id = super::identity::resolve_one(dir, key)?;
    if count_tombstoned_of(dir, &id)? {
        return Ok(id); /* idempotent: a fact repeated is not a new fact */
    }
    let mut stream = super::types_and_stream::SessionEventStream::open_append(
        dir.to_path_buf(),
        &id,
        &id,
        crate::trace::Redaction::default(),
    )?;
    stream.emit(
        &super::types_and_stream::now_ts(),
        EventType::Tombstone,
        serde_json::json!({ "reason": reason }),
    )?;
    Ok(id)
}

/// Is THIS period tombstoned? (the per-period half of `count_tombstoned`).
pub fn count_tombstoned_of(dir: &std::path::Path, period_id: &str) -> io::Result<bool> {
    let path = dir.join(format!("{period_id}.events.jsonl"));
    let body = match fs::read_to_string(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    Ok(body.lines().any(|l| {
        serde_json::from_str::<SessionEvent>(l)
            .map(|r| r.event_type == EventType::Tombstone.as_str())
            .unwrap_or(false)
    }))
}

/// List periods from the event directory, newest first. `limit` bounds the
/// returned window (protocol default lives at the caller, not here).
pub fn list_periods(dir: &std::path::Path, limit: usize) -> io::Result<Vec<PeriodSummary>> {
    list_periods_with_total(dir, limit).map(|(periods, _)| periods)
}

/// Same list, with the total before the window truncates. The window is a
/// bounded view, not the population: callers can say `has_more` instead of
/// letting a short list pose as the whole set (K14).
pub fn list_periods_with_total(
    dir: &std::path::Path,
    limit: usize,
) -> io::Result<(Vec<PeriodSummary>, usize)> {
    let mut out = Vec::new();
    /* C7 — A TOMBSTONED PERIOD STILL *EXISTS* (Cellrix:ADR-0048 §311): hiding it from the listing must not
     * null its children's `parent`, or deletion would break the chain it never touched. */
    let mut existing_ids: Vec<String> = Vec::new();
    let entries = fs::read_dir(dir)?;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        // The NAME is only a filter: whether this is a period stream. Identity
        // is read from the rows below, never from the path.
        let Some(file_stem) = name.strip_suffix(".events.jsonl") else {
            continue;
        };
        let body = match fs::read_to_string(entry.path()) {
            Ok(b) => b,
            Err(_) => continue, // torn file mid-write: skip, never fail the list
        };
        let mut first_ts = String::new();
        let mut last_ts = String::new();
        let mut preview = String::new();
        let mut reply = String::new();
        let mut parent = None;
        let mut model = None;
        let mut count: u64 = 0;
        let mut skipped: u64 = 0;
        let mut tombstone_seen = false;
        // Identity from the data. Legacy rows carry no `period_id`, so the file
        // stem stands in for them — the one place a name is allowed to speak,
        // and only because those rows predate the field.
        let mut period_id = String::new();
        let mut job_id = file_stem.to_string();
        for line in body.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let row: SessionEvent = match serde_json::from_str(line) {
                Ok(r) => r,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            count += 1;
            if count == 1 {
                first_ts = row.time.clone();
                if !row.period_id.is_empty() {
                    period_id = row.period_id.clone();
                }
                if !row.job_id.is_empty() {
                    job_id = row.job_id.clone();
                }
            }
            // Preview = the FIRST human message of the period, wherever it
            // sits in the stream (turn/start leads the file, so a first-row
            // check alone would always miss it — that was the "无用户输入"
            // bug). Bounded by construction (protocol default 120 chars).
            if preview.is_empty() && row.event_type == EventType::UserMessage.as_str() {
                if let Some(t) = row.data.get("text").and_then(|v| v.as_str()) {
                    preview = t.chars().take(120).collect();
                }
            }
            // Reply preview = the first assistant/reply deliverable. Bounded
            // (protocol default 200 chars) — the list answers "what did it
            // say?", not a full transcript.
            if reply.is_empty() && row.event_type == EventType::AssistantReply.as_str() {
                if let Some(t) = row.data.get("text").and_then(|v| v.as_str()) {
                    reply = t.chars().take(200).collect();
                }
                if model.is_none() {
                    model = row
                        .data
                        .get("model")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                }
            }
            // Continuation parent: context/inject carries resume_from when
            // this period was resumed from a previous one (session thread).
            if parent.is_none() && row.event_type == EventType::ContextInject.as_str() {
                if let Some(r) = row.data.get("resume_from").and_then(|v| v.as_str()) {
                    // Only a real period id is a parent. See `is_period_id`: the
                    // writer used to put the human-readable summary here, and
                    // history is append-only, so the reader must refuse prose
                    // rather than inherit the confusion.
                    if is_period_id(r) {
                        parent = Some(r.to_string());
                    }
                }
            }
            if row.event_type == EventType::Tombstone.as_str() {
                tombstone_seen = true;
            }
            last_ts = row.time;
        }
        if count == 0 {
            continue;
        }
        /* D0 — A TOMBSTONE HIDES THE PERIOD FROM READERS, NOT FROM DISK (Cellrix:ADR-0048 §311). The bytes stay:
         * `D1` (GC) and `D2` (content destruction) are separate knobs with their own preconditions, and a
         * tombstoned period that something still points at is a GHOST — counted, never collected here. */
        if tombstone_seen {
            existing_ids.push(period_id.clone());
            continue;
        }
        let cdir = dir;
        let period_key = if period_id.is_empty() { job_id.clone() } else { period_id.clone() };
        out.push(PeriodSummary {
            conversation_id: None,   /* filled after the window is known — see below */
            // Identity first, replay handle second: a client keys on
            // `period_id`, and `job_id` is kept because callers still hold it.
            period_id: if period_id.is_empty() {
                job_id.clone()
            } else {
                period_id
            },
            name: period_name(dir, &job_id),
            job_id,
            first_ts,
            last_ts,
            count,
            skipped,
            preview,
            reply,
            parent,
            model,
            status: crate::session_events::convergence::read_state(cdir, &period_key)
                .map(|st| st.as_str().to_string()),
            gist: crate::session_events::convergence::read_gist(cdir, &period_key),
            rejection_log: crate::session_events::convergence::read_rejection_log(cdir, &period_key),
            rejected: crate::session_events::convergence::read_rejection(cdir, &period_key).is_some(),
        });
    }
    // A parent pointer must point at a period that EXISTS. A value that does not
    // resolve is not a parent, and handing it to a consumer invites it to
    // reconstruct a thread that is not there. Two ways a dangling value arises:
    // the period file was removed, or the writer once put the human-readable
    // summary here (`is_period_id` now rejects that on the way in).
    //
    // Normalised against the FULL set, deliberately BEFORE `truncate`: a parent
    // that merely fell outside the requested limit still exists, so nulling it
    // would be a lie about the data rather than a convenience for the caller.
    //
    // Membership is checked against PERIOD IDS, because that is what a parent
    // now points at. Checking `job_id` here would let a digest satisfy the
    // lookup and quietly accept the wrong lineage.
    let known: Vec<String> = out
        .iter()
        .map(|p| p.period_id.clone())
        .chain(existing_ids.into_iter())
        .collect();
    for p in out.iter_mut() {
        if let Some(par) = p.parent.as_ref() {
            if !known.iter().any(|k| k == par) {
                p.parent = None;
            }
        }
    }

    // Newest first by first event timestamp; tie-break by PERIOD ID for
    // determinism (same data, same order). The tie-break must not be `job_id`:
    // two runs of one input share it, so the order would depend on scan order
    // and the same data could render differently between calls.
    out.sort_by(|a, b| {
        b.first_ts
            .cmp(&a.first_ts)
            .then_with(|| a.period_id.cmp(&b.period_id))
    });
    let total = out.len();
    out.truncate(limit);
    /* THE CONVERSATION IS THE LINEAGE ROOT, DECLARED BY THE READER (Cellrix:ADR-0048 §297).
     * `job_id` is a content digest that legitimately repeats across conversations, so it can never name
     * one. The root is derived from the IMMUTABLE `parent` links: a root names itself, a continuation
     * inherits its root's id. TWO ENDINGS ARE NAMED rather than guessed:
     *   · the walk leaves the returned window ⇒ `None` (a window-dependent root would be a "fact" that
     *     changes with `limit` — the drift this cell keeps meeting);
     *   · the walk revisits a node ⇒ `None` (a cycle is not a conversation). */
    {
        use std::collections::{HashMap, HashSet};
        let parent_of: HashMap<String, Option<String>> = out
            .iter()
            .map(|s| (s.period_id.clone(), s.parent.clone()))
            .collect();
        let mut roots: HashMap<String, Option<String>> = HashMap::new();
        for s in &out {
            let mut cur = s.period_id.clone();
            let mut seen: HashSet<String> = HashSet::new();
            let root = loop {
                if !seen.insert(cur.clone()) {
                    break None; /* cycle */
                }
                match parent_of.get(&cur) {
                    Some(Some(p)) => {
                        cur = p.clone();
                    }
                    Some(None) => break Some(cur.clone()), /* a true root: it names itself */
                    None => break None,                    /* left the window: truncated */
                }
            };
            roots.insert(s.period_id.clone(), root);
        }
        for s in out.iter_mut() {
            s.conversation_id = roots.get(&s.period_id).cloned().flatten();
        }
    }
    Ok((out, total))
}

/// ★ K15 A 路线（`ADR-0053` 附件一，2026-10-10）：**一个会话 = 一组 period**。
///
/// **为什么它住在查询层（而不是 UI）**：分组是**读取语义**，不是展示选择。
/// 若把它放进 Cellrix 侧栏 ⇒ **K15 会从"挡 DSH"反转成"被 DSH 挡"**（地基被放进了 UI 里）。
/// ⇒ 故此处是**纯函数**：**输入 = `list_periods()` 的行，输出 = 分组**，**不碰 UI、不碰网络、可单测**。
///
/// **语义（三条，全部取自既有字段，不新增概念）**：
/// 1. `conversation_id = Some(root)` ⇒ 该 period 属于 root 这一组（**根命名自己，续接继承根** —— 既有判据）。
/// 2. `conversation_id = None` ⇒ **被请求窗口截断**（根不在窗口内）⇒ 它**自成一组**，
///    且该组标 `window_truncated = true` ⇒ **缺席被具名，绝不被猜**（与字段注释同一纪律）。
/// 3. **排序**：组按**最新一条**的 `last_ts` **降序**（新会话在前）；组内按 `first_ts` **升序**（按时间）。
///    ⇒ 排序是**确定的**（相同的输入 ⇒ 相同的输出），否则 UI 每次刷新都会跳。
#[derive(Debug, Clone, PartialEq)]
pub struct Conversation {
    /// 本会话的根。`None` = 被窗口截断（见上）。
    pub root: Option<String>,
    /// 组内 period，**按 `first_ts` 升序**。
    pub periods: Vec<PeriodSummary>,
}

impl Conversation {
    /// 本组是否因**窗口**而看不到根（不是数据的性质，是我们看得多远的性质）。
    pub fn window_truncated(&self) -> bool {
        self.root.is_none()
    }
}

/// 把 `list_periods()` 的行**按会话分组**（纯函数 —— 见 `Conversation` 的文档注释）。
pub fn group_into_conversations(rows: Vec<PeriodSummary>) -> Vec<Conversation> {
    let mut groups: std::collections::BTreeMap<Option<String>, Vec<PeriodSummary>> =
        std::collections::BTreeMap::new();
    for r in rows {
        groups.entry(r.conversation_id.clone()).or_default().push(r);
    }
    let mut out: Vec<Conversation> = groups
        .into_iter()
        .map(|(root, mut periods)| {
            periods.sort_by(|a, b| a.first_ts.cmp(&b.first_ts));
            Conversation { root, periods }
        })
        .collect();
    // 组间：最新一条 last_ts 降序（max 而非首条 —— 组内已按 first_ts 排）
    out.sort_by(|a, b| {
        let ka = a.periods.iter().map(|p| p.last_ts.clone()).max().unwrap_or_default();
        let kb = b.periods.iter().map(|p| p.last_ts.clone()).max().unwrap_or_default();
        kb.cmp(&ka)
    });
    out
}
