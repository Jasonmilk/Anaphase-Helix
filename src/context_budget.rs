//! Context envelope read model (JW-Zen: visible, deterministic budget).
//! Estimates for warning/visibility, not a provider bill. Token counting reuses
//! FlowModus's heuristic (ascii/4 + non-ascii/1.5); actual usage stays in assistant/usage.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextBudgetView {
    pub used_chars: usize, pub used_tokens_est: u64, pub budget_tokens: usize, pub remaining_tokens: i64, pub used_percent: u32,
    pub warning: bool, pub over: bool, pub warn_percent: u8, pub model_window_tokens: Option<u32>, pub model_output_reserve_tokens: Option<u32>, pub model_remaining_tokens: Option<i64>,
}

pub fn estimate_tokens(text: &str) -> u64 { if text.is_empty() { return 0; } let ascii = text.chars().filter(|c| (*c as u32) < 128).count(); let non_ascii = text.chars().count() - ascii; (ascii as f64 / 4.0 + non_ascii as f64 / 1.5).max(1.0).floor() as u64 }

/// Read a single unambiguous model's context_window from FlowModus's read model.
/// Unreachable / missing / ambiguous / <=0 => None (unknown), never a fabricated number.
pub async fn fetch_context_window(endpoint: &str, model: &str) -> Option<u32> {
    if endpoint.trim().is_empty() || model.trim().is_empty() { return None; }
    let base = endpoint.trim_end_matches('/'); let url = if base.ends_with("/api/contract") { base.to_string() } else { format!("{base}/api/contract") };
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_millis(800)).build().ok()?;
    let value: serde_json::Value = client.get(url).send().await.ok()?.error_for_status().ok()?.json().await.ok()?;
    let hits: Vec<&serde_json::Value> = value.get("models")?.as_array()?.iter().filter(|m| m.get("model_id").and_then(|v| v.as_str()) == Some(model)).collect();
    if hits.len() != 1 { return None; }
    let w = hits[0].get("capabilities")?.get("context_window")?.as_u64()?;
    if w == 0 { return None; }
    Some(w.min(u32::MAX as u64) as u32)
}

impl ContextBudgetView {
    pub fn evaluate(used_chars: usize, used_tokens: u64, budget_tokens: usize, warn_percent: u8, model_window_tokens: Option<u32>) -> Self {
        Self::evaluate_with_output_reserve(used_chars, used_tokens, budget_tokens, warn_percent, model_window_tokens, None)
    }

    pub fn evaluate_with_output_reserve(used_chars: usize, used_tokens: u64, budget_tokens: usize, warn_percent: u8, model_window_tokens: Option<u32>, model_output_reserve_tokens: Option<u32>) -> Self {
        let pct = if budget_tokens == 0 { 0 } else { ((used_tokens as u128 * 100) / budget_tokens as u128) as u32 };
        Self { used_chars, used_tokens_est: used_tokens, budget_tokens, remaining_tokens: budget_tokens as i64 - used_tokens as i64, used_percent: pct, warning: budget_tokens > 0 && pct >= warn_percent as u32, over: budget_tokens > 0 && used_tokens >= budget_tokens as u64, warn_percent, model_window_tokens, model_output_reserve_tokens, model_remaining_tokens: model_window_tokens.map(|w| w as i64 - used_tokens as i64 - model_output_reserve_tokens.unwrap_or(0) as i64) }
    }
}
