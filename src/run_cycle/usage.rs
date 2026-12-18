//! Usage metering — the `assistant/usage` row, and nothing else.
//!
//! Its own module rather than part of a "safety" file: this is accounting, and a
//! file named for security that contains the metering code is a file whose name
//! lies. Naming was the point of splitting run_cycle at all (ADR-0042).
//!
//! It is a free function rather than an `impl AgentLoop` block because the loop's
//! fields are private to its module, and a child module cannot write an inherent
//! impl for it. Taking the loop by reference keeps the fields private and keeps
//! the move purely mechanical.

use super::AgentLoop;

pub(super) fn emit_usage(agent: &mut AgentLoop) {
    let meta = agent.reason.last_meta(); let Some(usage) = meta.usage else { return }; let Some(ev) = agent.session_events.as_mut() else { return }; let ts = crate::ledger::unix_secs_to_rfc3339(agent.clock.now());
    let _ = ev.emit(&ts, crate::session_events::EventType::Usage, serde_json::json!({"model": meta.model, "prompt_tokens": usage.prompt_tokens, "completion_tokens": usage.completion_tokens, "cached_tokens": usage.cached_tokens, "reasoning_tokens": usage.reasoning_tokens}));
}

/// Writer A (2026-12-17): record a completed interactive turn for the
/// human-facing conversation. Mind owns the record; this caches the bounded tail.
/// Best effort: a missing/old Mind leaves `conversation = None` (honest).
pub(super) fn note_lodestone_cards(agent: &AgentLoop, cards: &mut std::collections::BTreeSet<String>) { for c in &agent.context.calls { if c.tool == "lodestone" { if let Some(card) = c.args.get("card").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) { cards.insert(card.to_string()); } } } }
pub(super) async fn record_conversation_turn(agent: &mut AgentLoop, input: &str, card: Option<&str>) {
    let Some(dir) = agent.session_events_dir.clone() else { return; };
    let Some(period_id) = agent.context.period_id.clone().filter(|p| crate::session_events::is_period_id(p)) else { return; };
    let rows = crate::session_events::list_periods(std::path::Path::new(&dir), usize::MAX).unwrap_or_default();
    let conversation_id = rows.iter().find(|r| r.period_id == period_id).and_then(|r| r.conversation_id.clone()).unwrap_or_else(|| period_id.clone());
    let entries = vec![("driver".to_string(), input.to_string()), ("helix".to_string(), crate::contract::answer_text(&agent.context.reasoning_output))];
    let turn_key = agent.context.conversation_turn_key.clone().filter(|k| !k.trim().is_empty()).unwrap_or_else(|| period_id.clone());
    let mut appended = agent.memory.conversation_append(&conversation_id, &turn_key, &entries, card).await;
    if appended.is_err() && card.is_some() { appended = agent.memory.conversation_append(&conversation_id, &turn_key, &entries, None).await; }
    if appended.is_err() { return; }
    if let Ok(tail) = agent.memory.conversation_tail(&conversation_id, 50).await { agent.context.conversation = Some(tail); } } pub(super) fn experience_rows(agent: &AgentLoop) -> Vec<(String, String)> { let Some(dir) = agent.session_events_dir.clone() else { return Vec::new(); }; let rows = crate::session_events::list_periods(std::path::Path::new(&dir), usize::MAX).unwrap_or_default(); let mut out: Vec<(String, String)> = crate::session_events::group_into_conversations(rows).into_iter().filter_map(|g| { let root = g.root?; let p = g.periods.last()?; let name = p.name.clone().filter(|s| !s.trim().is_empty()); let label = name.unwrap_or_else(|| if p.preview.trim().is_empty() { "未命名经历".to_string() } else { p.preview.replace('\n', " ") }); Some((root, label.chars().take(80).collect())) }).collect(); out } pub(super) async fn select_experience(agent: &mut AgentLoop, id: &str) -> Result<(), String> { let id = id.trim().to_string(); if id.is_empty() { let c = &mut agent.context; c.conversation = None; c.conversation_turn_key = None; c.resume = None; c.resume_job = None; c.resume_period = None; c.period_id = None; c.user_input.clear(); c.reasoning_output.clear(); c.reasoning_think.clear(); c.calls.clear(); c.evidence.clear(); c.suggested_actions.clear(); c.memory_nodes.clear(); c.assembled = None; c.last_verdict = None; agent.session_events = None; return Ok(()); } let Some(dir) = agent.session_events_dir.clone() else { return Err("session events not configured".to_string()); }; let rows = crate::session_events::list_periods(std::path::Path::new(&dir), usize::MAX).unwrap_or_default(); let g = crate::session_events::group_into_conversations(rows).into_iter().find(|g| g.root.as_deref() == Some(id.as_str())).ok_or_else(|| format!("unknown experience: {id}"))?; let Some(last) = g.periods.last() else { return Err("empty experience".to_string()); }; let mut tail = agent.memory.conversation_tail(&id, 50).await.map_err(|e| e.to_string())?; if tail.get("entries").and_then(|v| v.as_array()).map(|a| a.is_empty()).unwrap_or(true) { let mut got = false; for pe in &g.periods { if let Ok(evs) = crate::session_events::read_period(std::path::Path::new(&dir), &pe.period_id) { let mut ents: Vec<(String, String)> = Vec::new(); for ev in evs { let role = match ev.event_type.as_str() { "user/message" => "driver", "assistant/reply" => "helix", _ => continue }; if let Some(t) = ev.data.get("text").and_then(|v| v.as_str()) { if !t.is_empty() { ents.push((role.to_string(), t.to_string())); } } } if !ents.is_empty() && agent.memory.conversation_append(&id, &pe.period_id, &ents, None).await.is_ok() { got = true; } } } if got { tail = agent.memory.conversation_tail(&id, 50).await.unwrap_or(tail); } } let c = &mut agent.context; c.conversation = Some(tail); c.period_id = None; c.conversation_turn_key = None; c.resume = None; c.resume_job = None; c.resume_period = Some(last.period_id.clone()); c.user_input.clear(); c.reasoning_output.clear(); c.reasoning_think.clear(); c.calls.clear(); c.evidence.clear(); c.suggested_actions.clear(); c.memory_nodes.clear(); c.assembled = None; c.last_verdict = None; agent.session_events = None; Ok(()) }
