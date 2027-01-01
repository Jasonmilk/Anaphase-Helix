//! Turn-level model-route preparation (one decision per cognitive period).
//!
//! Called at the entry of the LLM Reasoning path, before prompt assembly. The
//! decision is pinned in the shared `RouteSlot` read by `HttpReasoningAdapter`,
//! so every Step in this Turn (tool follow-up, finalize, retries) uses the same
//! endpoint/model. A preference change written mid-Turn is only read on the
//! next Turn; a routing failure becomes a named reply and never falls back.

use super::AgentLoop;
use crate::model_routing::{RouteAudit, TurnRouteOutcome};
use crate::session_events::types_and_stream::EventType;

fn emit_audit(agent: &mut AgentLoop, audit: &RouteAudit) {
    let Some(ev) = agent.session_events.as_mut() else { return };
    let ts = crate::ledger::unix_secs_to_rfc3339(agent.clock.now());
    let payload = serde_json::to_value(audit).unwrap_or_else(|_| {
        serde_json::json!({
            "ok": audit.ok,
            "error": audit.error,
            "mode": audit.mode,
            "policy": audit.policy,
        })
    });
    let _ = ev.emit(&ts, EventType::ModelRoute, payload);
}

fn block(agent: &mut AgentLoop, audit: RouteAudit, error: String) -> bool {
    emit_audit(agent, &audit);
    if let Some(slot) = &agent.route_slot {
        *slot.write().unwrap() = None;
    }
    agent.context.active_model = None;
    agent.context.model_window_tokens = None;
    agent.context.model_output_reserve_tokens = None; agent.context.context_budget = None;
    agent.context.calls.clear();
    agent.context.reasoning_output = format!("✗ 模型路由失败：{error}");
    agent.context.turn_route_resolved = true;
    false
}

/// Ensure this Turn has a pinned model decision. Returns `false` when routing
/// failed and the caller must short-circuit to Reflection (no upstream call).
pub(super) async fn ensure_turn_route(agent: &mut AgentLoop) -> bool {
    if agent.context.turn_route_resolved {
        return true;
    }
    agent.reason.begin_turn();
    let Some(cfg) = agent.route_config.clone() else {
        // Routing not wired (unit/read-only builds): existing fixed-model behavior.
        agent.context.turn_route_resolved = true;
        return true;
    };

    let loaded = match &agent.session_events_dir {
        Some(dir) => crate::model_preference::load(
            std::path::Path::new(dir),
            agent.context.conversation_root.as_deref(),
        ),
        None => Ok(agent.context.model_preference.clone()),
    };
    let pref = match loaded {
        Ok(rec) => {
            agent.context.model_preference = rec.clone();
            rec
        }
        Err(e) => {
            let error = format!("model_preference_invalid: {e}");
            let audit = RouteAudit {
                mode: "unknown".into(),
                group_id: None,
                target_supplier_id: None,
                target_model_id: None,
                policy: "none".into(),
                contract_digest: None,
                supplier_id: None,
                model_id: None,
                allowed_supplier_ids: Vec::new(),
                endpoint_url: None,
                preference_updated_at: None,
                upstream_endpoint_url: None,
                route_binding: None,
                allowlist_version: None,
                route_call: false,
                ok: false,
                error: Some(error.clone()),
                reason: None,
            };
            return block(agent, audit, error);
        }
    };

    let outcome: TurnRouteOutcome = crate::model_routing::resolve_turn_route(
        &cfg,
        pref.as_ref(),
        &agent.context.user_input,
    )
    .await;

    match outcome.decision {
        Ok(route) => {
            emit_audit(agent, &route.audit);
            if let Some(slot) = &agent.route_slot {
                *slot.write().unwrap() = Some(route.active.clone());
            }
            agent.context.active_model = Some(route.active);
            agent.context.model_window_tokens = route.model_window_tokens;
            agent.context.model_output_reserve_tokens = route.model_output_reserve_tokens;
            agent.context.turn_route_resolved = true;
            true
        }
        Err(err) => {
            let audit = outcome.audit;
            block(agent, audit, err)
        }
    }
}