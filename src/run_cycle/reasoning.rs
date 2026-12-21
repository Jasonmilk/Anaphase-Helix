//! The Reasoning state arm (ADR-0042 pure move).
//!
//! **What this owns**: turning assembled context into a `ReasoningSignal` — either a
//! structured call plan, or a plain answer, or an impasse — including the bounded
//! direct-answer retry when thinking ate the token budget (ADR-0034) and the usage
//! metering for each round trip (ADR-0038).
//!
//! **What this does NOT own**: the transition table, the loop, and the decision of
//! where to go next. It returns a `TransitionCondition`; `mod.rs` decides.
//!
//! **Changing X? Look here** if X is the reasoning prompt, the retry policy, the
//! structured-plan assembly, or `p_last`/usage reporting. Look in `mod.rs` if X is
//! which state follows.
//!
//! That paragraph is the point of the split, not decoration: an 85% reduction in what
//! a change must read only materialises if a reader can tell which file to open. Nine
//! unnamed files are read in full, and then the reduction is zero. Comments do not
//! count toward NCLOC, so this costs nothing in the budget.

use super::{fold_memory_nodes_with_report, usage, AgentLoop, TransitionCondition};
use crate::contract::parse_reasoning_output;
use crate::ledger::unix_secs_to_rfc3339; use crate::pipeline::Pipeline;
use tracing::{debug, info, trace, warn};

impl AgentLoop {
    /// One entry in the state machine: Reasoning.
    pub(super) async fn arm_reasoning(&mut self) -> Result<TransitionCondition, String> {
            let job_id = crate::contract::derive_job_id(&self.context.user_input);
            /* THE JOIN KEY (ADR-0048 D1) is THIS period's allocated identity, set at the cycle
             * entry (`run_cycle`) so even the PRE-Reasoning cycle events carry it — measured: with
             * the allocation here, the first four black-box events read `trace_id:""`. It replaced
             * the input digest: measured (M0.5, 2026-10-09), 462 periods came from 56 digests and
             * ONE digest covered 219 runs, so the Tuck chain, the ledger and this body trace merged
             * those runs into one line. On allocation failure the key is EMPTY, never the digest —
             * a fallback would make "missing" indistinguishable from a real value. `job_id` keeps
             * its own job: readable base name + deterministic replay handle (ADR-0041 §7.2). */
            let trace_id = self.context.period_id.clone().unwrap_or_default();
            // 幂等：周期入口已开过就不重开（C-080：流原本在 Reasoning 才开 ⇒ 前半段落盘不到）。
            if self.session_events.is_none() {
            self.session_events = self.context.period_id.as_ref().and_then(|period_id| {
                self.session_events_dir.as_ref().and_then(|dir| {
                    crate::session_events::SessionEventStream::open(
                        dir.clone(),
                        period_id,
                        &job_id,
                        self.session_events_redact.clone(),
                    )
                    .ok()
                })
            });
            }
            // O-1 (ADR-0016 D1): structured commands never reach the LLM —
            // the plan already exists, assemble the job and go.
            if self.context.structured {
                /* ADR-0049 D4: READING INSTRUCTIONS ARE NOT TOOL CALLS (lodestone-spec:ADR-0002
                 * D6: `lodes` / `lode <slug>` / `body <slug>` / `sediment`). They are answered
                 * HERE, from the append-only store, at 0 tokens and with no egress — handing them
                 * to the pipeline would turn "read my own history" into a remote call. Checked
                 * against the live fixture manifests (`calc`/`numbers`/`rate`/`weather`/
                 * `web_search`): the four command words collide with no tool name. */
                if let Some(answer) = self.answer_read_instruction() {
                    self.context.reasoning_output = answer;
                    self.context.calls.clear();
                    return Ok(TransitionCondition::NoToolNeeded);
                }
                if let Some(p) = self.pipeline.as_ref() {
                    let job_id = trace_id.clone();
                    // stage events (ADR-0019): stage1 = call parsing
                    // (structured triage happened in Perception — 0 tokens),
                    // stage2 = tt_job assembly (Reasoning tail).
                    p.emit_event(&job_id, 1, "begin", "structured");
                    p.emit_event(&job_id, 1, "end", &format!("calls={}", self.context.calls.len()));
                    let created_at = unix_secs_to_rfc3339(p.ledger.clock_now());
                    p.emit_event(&job_id, 2, "begin", "assemble");
                    self.context.job = Some(Pipeline::assemble_tt_job(
                        &job_id,
                        &created_at,
                        self.context.calls.clone(),
                    ));
                    p.emit_event(&job_id, 2, "end", "job=assembled");
                }
                return Ok(TransitionCondition::NeedsTool);
            }
            // O-1 (ADR-0016 D3): upgrade-to-LLM sensing point — look at the
            // pocket once before spending tokens (physical facts only).
            info!(
                "[Reasoning] ecosystem: {:?}",
                self.context.ecosystem.list()
            );
            // Rails citation contract (ADR-0018): when the query landed on
            // a rail, the answer is assembled verbatim from the injected
            // nodes — 0 tokens, no LLM, no synthesis possible by
            // construction. Helix selects an existing rail edge (a node);
            // it never generates one. The verifier (verify_reference) is
            // trivially satisfied because the answer IS the rail text.
            if self.context.rail_mode && !self.context.rail_nodes.is_empty() {
                let answer = crate::rails::assemble_rail_answer(
                    &self.context.rail_nodes,
                    &self.rails_config.kb_dir,
                );
                self.context.reasoning_output = answer;
                self.context.calls.clear();
                info!("[Reasoning] rail citation answer (0 tokens, LLM bypassed)");
                /* B1（2026-11-19）：这条早退**跳过了下面的 `emit_period_start`**（只有走到
                 * 左脑推理才会写 `turn/start` + `user/message`），于是 rail 轮的 tape 只有 3 行、
                 * 首条是 `assistant/reply` ⇒ D1 判「首条不是 RUN_STARTED」红（实测 rc=1）。
                 * 生命周期行是「这一轮发生过」的证据，不因**谁**回答而缺席 ⇒ 早退前补写同一行。
                 * `injected_chars` 传 `None`：本路径尚未组装 prompt，**不测量 ≠ 0**。 */
                let ts = crate::ledger::unix_secs_to_rfc3339(self.clock.now());
                let first = !std::mem::replace(&mut self.context.turn_started, true); let detail = self.memory_choice_detail();
                if let Some(ev) = self.session_events.as_mut().filter(|_| first) {
                    let _ = ev.emit_period_start(
                        &ts,
                        &self.context.user_input,
                        self.context.memory_nodes.len(),
                        self.memory_inject_chars,
                        self.context.resume_period.as_deref(),
                        detail.as_ref(),
                        None,
                        crate::session_events::mode_wire_opt(self.context.declared_mode),
                        None,
                    );
                }
                return Ok(TransitionCondition::NoToolNeeded);
            }
            info!("[Reasoning] Left-brain reasoning...");
            // Resolve + pin the Turn's model route before prompt/context budget.
            // A failed decision stops before any upstream call (named reply).
            if !super::model_route::ensure_turn_route(self).await {
                return Ok(TransitionCondition::NoToolNeeded);
            }
            info!(
                "[Reasoning] inject_chars={} memory_nodes={}",
                self.memory_inject_chars,
                self.context.memory_nodes.len()
            );
            // Time anchor (2026-09-09, 0 tokens): the message-arrival
            // instant and the current period instant, rendered in the
            // host's local time with a numeric offset — the human's
            // physical clock is the anchor (UTC would misorder days for
            // an Asia/Shanghai user). Helix answers with a temporal
            // anchor ("when did they say it", "when am I answering"),
            // so memories stay ordered by physical time.
            let anchor = format!(
                "\n[time anchor — physical clock, 0 tokens]\nuser message at {}\nnow: {}",
                crate::ledger::unix_secs_to_human_local(self.context.input_at),
                crate::ledger::unix_secs_to_human_local(self.clock.now()),
            );
            // Identity (L0 gene lock + L1 tools) rides the reasoning
            // **system** channel — assembled once at build time, sent by
            // the adapter as the system message (authoritative identity).
            // The user channel carries only this round's cognition:
            // time anchor + memory + resume + craft + the input itself.
            let prompt = format!("{}

{}", anchor, self.context.user_input);
            // O-5 (ADR-0023): on-demand injection — the request carries
            // only what this round needs. Memory nodes (retrieved in
            // MemoryRetrieval, previously never consumed by the LLM) are
            // folded into the prompt up to the budget; 0 = stateless.
            // The fact beside the budget: `nodes` varied 0/6/12/20 while `chars`
            // stayed 800, so the budget was the only number the stream carried.
            /* G3-2 最后一跳：注入 = Mind 的 assembled（stable_prefix+volatile_tail）；账 = Mind budget_report；None ⇒ 不注入 */
            let mut injected_chars = 0usize;
            let mut fold_report_json: Option<serde_json::Value> = None;
            let dr = super::degrade_reason(self.memory_inject_chars != 0, self.context.assembled.is_some(), self.context.assembled.as_ref().map(|a| a.volatile_tail.is_empty()).unwrap_or(false));
            let prompt = match (dr, self.context.assembled.clone()) {
                (Some(r), _) => { fold_report_json = Some(serde_json::json!({"source": "anaphase_degrade", "reason": r, "injected_chars": 0})); prompt }
                (None, None) => prompt,
                (None, Some(a)) => {
                    injected_chars = a.volatile_tail.chars().count();
                    fold_report_json = Some(serde_json::json!({"source": "mind_budget_report", "tail_stripped_nodes": a.stripped_ids.len(), "tail_stripped_lines": a.stripped_tail_lines, "tail_stripped_ids": a.stripped_ids, "budget_full": a.budget_full, "total_chars": a.nodes_total, "injected_chars": a.used_chars, "budget_chars": a.budget_chars, "rule_id": a.rule_id, "mind_llm_calls": a.mind_llm_calls}));
                    format!("{}\n{}\n{}", prompt, a.stable_prefix, a.volatile_tail)
                }
            };
            let prompt = match self.context.auto_cards.as_deref() { Some(c) if !c.is_empty() => { injected_chars += c.chars().count(); format!("{}\n{}", prompt, c) }, _ => prompt };
            let prompt = {
                let l2 = super::fold_l2_claims(&self.context.l2_claims, self.memory_inject_chars);
                if l2.is_empty() { prompt } else { injected_chars += l2.chars().count(); format!("{}\n{}", prompt, l2) }
            };
            /* ADR-0049 D3 (lodestone-spec:ADR-0002 D6 L0): the continuation carries the CHAIN'S
             * SKELETON — one bounded line per round — not a truncated copy of the last round.
             * Measured before this (experiment A, 21 rounds): the prompt was still 288 chars and
             * carried round 20 only, so anything said in round 1 was gone AND unreachable. The
             * elision is NAMED and `!body <id>` is the way back. */
            let skel = self.session_events_dir.as_ref().and_then(|d| {
                let leaf = self.context.resume_period.as_deref()?;
                crate::session_events::convergence::skeleton_for_prompt(
                    d, leaf, &self.convergence, self.clock.now())
            });
            let prompt = match (skel, self.context.resume.as_ref()) {
                (Some(sk), _) => format!(
                    "{}\n[conversation so far — one line per round, oldest first; `!body <id>` retrieves any round in full]\n{}",
                    prompt, sk
                ),
                (None, Some(r)) => format!(
                    "{}\n[previous episode — true history of this conversation's last round]\n{}",
                    prompt, r
                ),
                (None, None) => prompt,
            };
            // P10a (helix-mind:ADR-0031): fold the cognitive craft note (zero-token
            // deterministic orchestration from Mind) into the prompt —
            // think first, then spend tokens. None = no note (degraded or
            // unavailable); the note is bounded by construction (synthesis
            // is fixed-shape), so no extra budget knob is needed.
            let prompt = match self.context.craft_note.as_ref() {
                Some(note) => format!("{}
\n[think-first (deterministic, 0 tokens)]\n{}", prompt, note.synthesis),
                None => prompt,
            };
            let prompt = if self.context.turn_tool_history.is_empty() { prompt } else { let results=self.context.turn_tool_history.chars().take(12000).collect::<String>(); format!("{}\n[tool results so far in this Turn — already executed; decide the next tool call or answer]\n{}", prompt, results) }; let prompt = if self.context.steer_messages.is_empty() { prompt } else { format!("{}\n[user messages sent while this Turn was running — answer them now as part of this Step]\n{}", prompt, self.context.steer_messages.join("\n")) };  let mut cb = crate::context_budget::ContextBudgetView::evaluate_with_output_reserve(prompt.chars().count() + self.context.identity_chars, crate::context_budget::estimate_tokens(&prompt) + self.context.identity_tokens, self.context_envelope_tokens, self.context_warn_percent, self.context.model_window_tokens, self.context.model_output_reserve_tokens); let prompt = if cb.warning { format!("{}\n[context warning — 本轮输入估算已用 {}%：约 {}/{} tokens，余 {}。优先收束本轮；避免整卡展开、整段复制与重复检索。{}]", prompt, cb.used_percent, cb.used_tokens_est, cb.budget_tokens, cb.remaining_tokens, if cb.over { " 已超预算。" } else { "" }) } else if cb.budget_tokens > 0 { format!("{}\n[context envelope: ≈{}/{} tokens ({}%), remaining ≈{}.]", prompt, cb.used_tokens_est, cb.budget_tokens, cb.used_percent, cb.remaining_tokens) } else { prompt }; cb = crate::context_budget::ContextBudgetView::evaluate_with_output_reserve(prompt.chars().count() + self.context.identity_chars, crate::context_budget::estimate_tokens(&prompt) + self.context.identity_tokens, self.context_envelope_tokens, self.context_warn_percent, self.context.model_window_tokens, self.context.model_output_reserve_tokens); self.context.context_budget = Some(cb);
            let first = !std::mem::replace(&mut self.context.turn_started, true); let detail = self.memory_choice_detail();
            if let Some(ev) = self.session_events.as_mut().filter(|_| first) {
                let ts = crate::ledger::unix_secs_to_rfc3339(self.clock.now());
                // resume_from = machine-readable parent job id when this
                // period continues a previous one (ProveTrack threading).
                //
                // It previously fell back to `context.resume` — the
                // HUMAN-READABLE continuation summary — for callers that sent
                // no job id. That wrote a paragraph into a parent-pointer slot:
                // measured on the live stream, 12 of 139 periods carried prose
                // (or an arbitrary caller-supplied string) as their `parent`,
                // which orphaned their threads (83 apparent roots) and made list
                // grouping look like a wrong MODEL when the INPUT was corrupt.
                //
                // The summary has its own carrier (`resume`, injected into the
                // prompt) and does not belong in lineage. Absent job id =>
                // absent parent; the reader enforces this too, because history
                // is append-only and the old rows stay as they were written.
                /* LINEAGE COMES FROM THE LINEAGE FIELD (§251): `resume_period` is `Some` only for a
                 * resolved PERIOD id. Reading `resume_job` here is what wrote job ids (and prose) into
                 * a parent slot; the reader refuses those, so the thread collapsed into roots. */
                let resume_from = self.context.resume_period.as_deref();
                let _ = ev.emit_period_start(
                    &ts,
                    &self.context.user_input,
                    self.context.memory_nodes.len(),
                    self.memory_inject_chars,
                    resume_from,
                    detail.as_ref(),
                    Some(injected_chars),
                    /* THE DECLARATION, NOT THE EFFECTIVE VALUE (Cellrix:ADR-0048 §346.3 ③): when the config declared
                     * a mode it is written; when it declared nothing, the payload carries an ABSENCE. */
                    crate::session_events::mode_wire_opt(self.context.declared_mode),
                    fold_report_json.as_ref(),
                );
            }
            // Streaming when a delta sink is attached (SSE chat); the
            // buffered path otherwise — one contract, two transports.
            // ADR-0034: thinking shares the output token budget with the
            // answer; a reasoning model may spend the whole budget on
            // hidden reasoning and return empty content (DeepSeek-family
            // known behaviour — the mature-client answer is a large
            // budget plus a bounded direct-answer retry). Retry budget
            // comes from RunCycleConfig (0 = never retry).
            let retries = self.run_config.empty_reply_retries;
            let mut send_failures: u32 = 0;
            let output: String;
            let mut attempt = 0u32;
            let mut effective_prompt = prompt;
            let thinking_sink = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
            loop {
                let streamed = match &self.stream_tx {
                    Some(tx) => {
                        let _ = tx.send(crate::adapters::StreamDelta { reset: true, ..Default::default() });
                        self.reason
                            .reason_stream(
                                &effective_prompt,
                                &self.run_config.reasoning_mode,
                                &trace_id,
                                tx.clone(),
                                thinking_sink.as_ref(),
                            )
                            .await
                    }
                    None => {
                        self.reason
                            .reason(&effective_prompt, &self.run_config.reasoning_mode, &trace_id)
                            .await
                    }
                };
                match streamed {
                    Ok(o) => {
                        let empty = o.trim().is_empty();
                        // ADR-0038: meter this round trip BEFORE deciding
                        // whether to retry. A retried call was billed too,
                        // and the think/attempt rows further down sit
                        // outside this loop, so they only ever describe
                        // the surviving attempt.
                        usage::emit_usage(self);
                        if !empty || attempt >= retries {
                            output = o;
                            break;
                        }
                        // Budget starvation: the retry drops the reasoning
                        // demand so the answer gets the freed budget.
                        attempt += 1;
                        info!(
                            "[Reasoning] empty reply (thinking ate budget) — retry {}/{} with direct-answer directive",
                            attempt, retries
                        );
                        thinking_sink.lock().unwrap().clear();
                        effective_prompt = format!(
                            "{}\n\n[direct answer required — output your final answer directly, no reasoning]",
                            effective_prompt
                        );
                    }
                    Err(e) => {
                        /* **发送失败可重试**（2026-12-11）：与"空回复"是两种原因，
                         * 用各自的预算（`send_error_retries`）。代理下 TLS 握手偶发失败，
                         * 重试一次通常就好；仍失败才把具名原因交给发布点。 */
                        if send_failures < self.run_config.send_error_retries {
                            send_failures += 1;
                            warn!(
                                "[Reasoning] send failed ({}/{}), retrying: {}",
                                send_failures, self.run_config.send_error_retries, e
                            );
                            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                            continue;
                        }
                        warn!("Reasoning failed: {}", e);
                        /* A FAILURE IS A NAMED ROW, NOT JUST A LOG LINE (Cellrix:ADR-0048 §259). Measured on the
                         * live chain: flowmodus names every failure it can produce ("路由失败: …",
                         * "供应商 X 未配置 API key", the `call_chat` error), and this branch threw all of
                         * that away — it cleared the output and returned `Impass`, so the 证轨 showed
                         * `impasse` with `model: null` and no cause. "No model available", "upstream 403"
                         * and "upstream answered nothing" were therefore THE SAME reading. The reason is
                         * now an event row, which is what a proof-track is for. */
                        if let Some(ev) = self.session_events.as_mut() {
                            let ts = crate::ledger::unix_secs_to_rfc3339(self.clock.now());
                            let _ = ev.emit(
                                &ts,
                                crate::session_events::EventType::Attempt,
                                serde_json::json!({
                                    "text": format!("reasoning failed: {e}"),
                                    "error": e,
                                    "stage": "reasoning",
                                }),
                            );
                        }
                        /* **失败要给用户一个原因**（2026-12-11 实测）：上游 `chat/completions`
                         * 发送失败（网络/端点）时，`reasoning_output` 被清空 ⇒ 发布点兜底说
                         * "模型可能把预算花在推理上" —— **那是错因**，会误导人去调预算。
                         * 这里写入**具名原因**，兜底就不会再覆盖它。 */
                        self.context.reasoning_output =
                            format!("✗ 调用模型失败：{e}（端点/网络问题，不是输出预算）");
                        self.context.calls.clear();
                        return Ok(TransitionCondition::Impass);
                    }
                }
            }
            // Private reasoning (ADR-0029): keep it on the context
            // and persist an `assistant/think` event (redacted on
            // write, display-only — criteria never sees it).
            self.context.reasoning_think =
                thinking_sink.lock().unwrap().clone();
                    if let Some(ev) = self.session_events.as_mut() {
                        let ts = crate::ledger::unix_secs_to_rfc3339(self.clock.now());
                        let _ = ev.emit(
                            &ts,
                            crate::session_events::EventType::Think,
                            serde_json::json!({ "text": self.context.reasoning_think }),
                        );
                    }
                    // Body trace (ProveTrack join): record the round trip
                    // post-redaction/post-truncation. The trace id is the
                    // derived job id, which the pipeline events also carry.
                    // The Tuck audit chain is NOT a join source here: its
                    // gateway forwards `x-tuck-trace`, but AuditEntry has no
                    // trace_id/period_id field (UNMEASURABLE until ruled on).
                    // Timestamp from the injected clock (deterministic replay).
                    // Record failure is non-fatal: the cognitive loop must not
                    // die on a trace write.
                    if let Some(trace) = self.trace.as_ref() {
                        let ts = crate::ledger::unix_secs_to_rfc3339(self.clock.now());
                        // ADR-0036: the physical model is a separate fact and
                        // lives in the adapter. When the upstream reported no
                        // model, no row is written (an absent fact stays
                        // absent instead of becoming a placeholder).
                        if let Some(model) = self.reason.last_model() {
                            let _ = trace.record(&ts, &trace_id, &model, &effective_prompt, &output);
                        }
                    }
                    // Session event: the Reasoning attempt (redacted on
                    // write). The full prompt/response body stays in the
                    // reasoning trace; the event carries the output so a
                    // client can render the turn without opening trace.
                    //
                    // The ATTEMPT reports what was ATTEMPTED, which is not the
                    // answer. It used to carry the raw output — the reply again,
                    // word for word — so one chain showed the same text twice and
                    // a reader could reasonably think two things had happened.
                    // The plan is parsed here, not 30 lines down, so the row
                    // describes THIS round: `self.context.calls` is only assigned
                    // by the parse below, so reading it describes the LAST one.
                    /* FEED THE BREAKER WITH WHAT ACTUALLY CAME BACK, not with "it did not error"
                     * （原引 ADR-0048 的 §233–§236 在工作区任何 ADR 里都不存在（Cellrix 索引 232→237 跳号），见 DEBTS d-adr0048-233-236）: a placeholder or an empty answer is a FAILURE. */
                    self.gate.note_output(&output);
                    let plan = parse_reasoning_output(&output).or_else(|e| super::plan_extract::plan_substring(&output).map_or_else(|| Err(e), |sub| parse_reasoning_output(sub)));
                    let planned = match &plan {
                        Ok(sig) => sig.calls.iter().map(|c| c.tool.as_str()).collect::<Vec<_>>().join(", "),
                        Err(_) => String::new(),
                    }; let said = match &plan { Ok(sig) if !sig.calls.is_empty() => { let (t, _) = super::plan_extract::strip_plan(&output); t.trim().to_string() }, _ => String::new() };
                    if let Some(ev) = self.session_events.as_mut() {
                        let ts = crate::ledger::unix_secs_to_rfc3339(self.clock.now());
                        // 诊断（仅日志，不进事件契约）：解析出 0 个调用时，把 output 的头露出来 ——
                        // 否则"模型给了计划但没被解析"和"模型根本没给计划"在读数上不可分。
                        if planned.is_empty() {
                            let head: String = output.chars().take(160).collect();
                            eprintln!("🔎 reasoning output head (planned empty): {:?}", head);
                        }
                        let attempted = if planned.is_empty() {
                            "no calls planned — answered directly".to_string()
                        } else {
                            format!("planned calls: {}", planned)
                        };
                        let _ = ev.emit(
                            &ts,
                            crate::session_events::EventType::Attempt,
                            serde_json::json!({
                                "text": attempted,
                                // ADR-0034: honest terminal — after the
                                // bounded retry the reply may still be
                                // empty (model refused/starved); the
                                // client renders a clear hint instead of
                                // pretending a blank line is an answer.
                                "empty": output.trim().is_empty(), "say": said.clone(),
                            }),
                        );
                    }
                    // candidate E (ADR-0005): structured output protocol
                    // replaces the legacy contains("tool_call") matching.
                    // parse_reasoning_output yields the calls plan + an
                    // explicit impasse flag (see docs/contracts/).
                    match plan {
                        Ok(sig) => {
                            self.context.reasoning_output = output;
                            self.context.calls = sig.calls.clone();
                            if !sig.calls.is_empty() { if !said.is_empty() { self.context.turn_tool_history.push_str(&format!("[assistant visible text before tool call]\n{}\n", said)); }
                                // stage 2 (Reasoning tail): assemble the
                                // deterministic tt_job envelope when a
                                // pipeline is wired (job_id derived from
                                // input, created_at from the injected clock).
                                if let Some(p) = self.pipeline.as_ref() {
                                    let job_id = trace_id.clone();
                                    // stage events (ADR-0019): stage1 =
                                    // parse_llm_calls completed, stage2 =
                                    // tt_job assembly (Reasoning tail).
                                    p.emit_event(&job_id, 1, "begin", "llm");
                                    p.emit_event(&job_id, 1, "end", &format!("calls={}", sig.calls.len()));
                                    let created_at = unix_secs_to_rfc3339(p.ledger.clock_now());
                                    p.emit_event(&job_id, 2, "begin", "assemble");
                                    self.context.job = Some(Pipeline::assemble_tt_job(
                                        &job_id,
                                        &created_at,
                                        sig.calls.clone(),
                                    ));
                                    p.emit_event(&job_id, 2, "end", "job=assembled");
                                } else {
                                    // ★ 静默丢弃的洞（2026-11-16 实测）：模型给了 tool_calls，
                                    // 但 pipeline 未接线（缺 tentacle_endpoint ⇒ Unbound）时，
                                    // 这段原来**一个字都不说** ⇒ job 不组装 ⇒ 执行点收不到 ⇒
                                    // tool/call 恒 0，而日志里既没有 refusal 也没有警告。
                                    // 与 C-053「读到空=伪证」同族：不是判据错，是对象没了没人出声。
                                    let why = self.binding.refusal()
                                        .unwrap_or_else(|| "execution pipeline unbound".to_string());
                                    warn!(
                                        "[Reasoning] {} tool call(s) parsed but {} ⇒ job NOT assembled; \
                                         they will not run (fail-closed, but named)",
                                        sig.calls.len(), why
                                    );
                                    eprintln!(
                                        "⛔ tool calls parsed (n={}) but {} ⇒ not executed, no tool/call event",
                                        sig.calls.len(),
                                        why
                                    );
                                }
                                Ok(TransitionCondition::NeedsTool)
                            } else if sig.impasse {
                                Ok(TransitionCondition::Impass)
                            } else {
                                Ok(TransitionCondition::NoToolNeeded)
                            }
                        }
                        Err(e) => {
                            // P0-D-1 (2026-09-16): fail closed on contract
                            // violations. A plan-shaped reply that the
                            // schema rejects (e.g. malformed calls) must
                            // surface as an explicit failure — never leak
                            // the raw JSON as a reply. Free-form prose
                            // (invalid JSON) stays the legitimate
                            // no-plan path.
                            if e.starts_with("calls schema mismatch") {
                                warn!("[Reasoning] Tool plan rejected (fail-closed, P0-D-1): {}", e);
                                self.context.reasoning_output = output;
                                return Ok(TransitionCondition::Failure);
                            }
                            // Unstructured conversational output: no plan.
                            warn!("[Reasoning] Unstructured output (no calls plan): {}", e);
                            self.context.reasoning_output = output;
                            Ok(TransitionCondition::NoToolNeeded)
                        }
                    }
    }
}
