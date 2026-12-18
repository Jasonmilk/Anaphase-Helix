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
    if let Ok(tail) = agent.memory.conversation_tail(&conversation_id, 50).await { agent.context.conversation = Some(tail); }
} pub(super) async fn resume_latest_conversation(agent: &mut AgentLoop) { let Some(dir) = agent.session_events_dir.clone() else { return; }; let rows = crate::session_events::list_periods(std::path::Path::new(&dir), usize::MAX).unwrap_or_default(); let Some(row) = rows.iter().find(|r| r.conversation_id.is_some()) else { return; }; let Some(cid) = row.conversation_id.as_ref() else { return; }; if let Ok(tail) = agent.memory.conversation_tail(cid, 50).await { agent.context.conversation = Some(tail); if agent.context.resume_period.is_none() { agent.context.resume_period = Some(row.period_id.clone()); } } }
// Reopen the latest conversation on a fresh stdio start: TUI/Web restart must not lose the previous thread.
