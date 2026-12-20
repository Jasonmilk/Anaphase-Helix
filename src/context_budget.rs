//! Context envelope read model (JW-Zen: visible, deterministic budget).
//!
//! This is an **estimate** for warning/visibility, not a provider bill. Token
//! counting reuses FlowModus's declared heuristic (`ascii/4 + non-ascii/1.5`)
//! so the cockpit and the provider share one rough unit. The actual provider
//! `prompt_tokens` remain the authoritative usage record in `assistant/usage`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextBudgetView {
    pub used_chars: usize,
    pub used_tokens_est: u64,
    pub budget_tokens: usize,
    pub remaining_tokens: i64,
    pub used_percent: u32,
    pub warning: bool,
    pub over: bool,
    pub warn_percent: u8,
}

/// FlowModus `estimate_token_count`, same coefficients. Approximate by design.
pub fn estimate_tokens(text: &str) -> u64 {
    if text.is_empty() { return 0; }
    let ascii = text.chars().filter(|c| (*c as u32) < 128).count();
    let non_ascii = text.chars().count() - ascii;
    (ascii as f64 / 4.0 + non_ascii as f64 / 1.5).max(1.0).floor() as u64
}

impl ContextBudgetView {
    pub fn evaluate(used_chars: usize, used_tokens: u64, budget_tokens: usize, warn_percent: u8) -> Self {
        let pct = if budget_tokens == 0 { 0 } else { ((used_tokens as u128 * 100) / budget_tokens as u128) as u32 };
        Self {
            used_chars,
            used_tokens_est: used_tokens,
            budget_tokens,
            remaining_tokens: budget_tokens as i64 - used_tokens as i64,
            used_percent: pct,
            warning: budget_tokens > 0 && pct >= warn_percent as u32,
            over: budget_tokens > 0 && used_tokens >= budget_tokens as u64,
            warn_percent,
        }
    }
}
