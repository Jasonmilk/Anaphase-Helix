//! The MemoryRetrieval state arm (ADR-0042 pure move).
//!
//! **What this owns**: querying memory for this turn, folding the retrieved nodes into
//! the prompt under the injection budget, and recording which nodes were used so the
//! episode can name its parents.
//!
//! **What this does NOT own**: the transition table, the loop, and where to go next.
//!
//! **Changing X? Look here** if X is which memories are retrieved, how they are folded
//! into the prompt, or the injection budget. Look in `mod.rs` if X is which state
//! follows.
//!
//! This header is what makes the split reduce anything: a reader who cannot tell which
//! file to open reads all of them, and then the reduction is zero. Comments are free —
//! they do not count toward NCLOC.

use super::AgentLoop; use super::TransitionCondition;
use tracing::{debug, info, trace, warn};

impl AgentLoop {
    /// One entry in the state machine: MemoryRetrieval.
    pub(super) async fn arm_memory_retrieval(&mut self) -> Result<TransitionCondition, String> {
            info!("[MemoryRetrieval] Querying memory: {}", self.context.user_input); self.context.memory_impasse_level = 0; self.context.memory_provenance = None; self.context.memory_edges = None; self.context.memory_trace_id = None; self.context.memory_latency_ms = None; self.context.memory_is_partial = None; self.context.memory_exhaustion_reason = None; self.context.memory_keywords = None; self.context.auto_cards = None; self.context.l2_claims.clear();
            // Rails branch (ADR-0018): external human asset, read-only,
            // deterministic. When the query lands on a rail, verbatim
            // nodes are injected and the citation contract (rail_mode)
            // is set — Helix may only cite, never synthesize. Runs
            // before the mind memory query; the two knowledge lines are
            // disjoint (human asset vs Helix experience).
            if let Some(index) = self.rails.as_ref() {
                let nav = crate::rails::navigate(
                    index,
                    &self.context.user_input,
                    self.rails_config.max_hits,
                );
                if !nav.hits.is_empty() {
                    let mut nodes: Vec<crate::rails::Node> = Vec::new();
                    let mut bytes = 0usize;
                    for id in &nav.hits {
                        if let Some(node) = index.nodes.get(id) {
                            if bytes + node.content.len() > self.rails_config.max_inject_bytes {
                                break;
                            }
                            bytes += node.content.len();
                            nodes.push(node.clone());
                        }
                    }
                    if !nodes.is_empty() {
                        self.context.rail_nodes = nodes;
                        self.context.rail_mode = true;
                        info!(
                            "[MemoryRetrieval] rails hit ({} nodes, {} bytes)",
                            self.context.rail_nodes.len(),
                            bytes
                        );
                    }
                }
            }
            match self.memory.l2_claims(&self.context.user_input).await {
                Ok(claims) => { self.context.l2_claims = claims; if !self.context.l2_claims.is_empty() { info!("[MemoryRetrieval] L2 citable claims: {}", self.context.l2_claims.len()); } }
                Err(_) => {}
            }
            match self.memory.query(&self.context.user_input, false).await {
                Ok(result) => {
                    self.context.memory_impasse_level = result.impasse_level; self.context.memory_provenance = result.provenance.clone(); self.context.memory_nodes = result.nodes; self.context.memory_edges = result.edges; self.context.memory_trace_id = result.trace_id; self.context.memory_latency_ms = result.latency_ms; self.context.memory_is_partial = result.is_partial; self.context.memory_exhaustion_reason = result.exhaustion_reason; self.context.memory_keywords = result.retrieval_keywords; /* nodes */                    let cid = self.session_events_dir.as_ref().and_then(|d| { let leaf = self.context.resume_period.as_deref()?; crate::session_events::list_periods(std::path::Path::new(d), usize::MAX).ok()?.into_iter().find(|r| r.period_id == leaf).and_then(|r| r.conversation_id) }); let card = match cid { Some(cid) => self.memory.conversation_card(&cid).await.ok().flatten(), None => None }; let (job, coord) = (self.context.period_id.clone().unwrap_or_default(), self.context.resume_period.clone().unwrap_or_default()); self.context.assembled = self.memory.assemble_context(&self.context.user_input, &job, 0, "", &coord, card.as_deref()).await.ok(); /* G3-2 */
                    self.context.suggested_actions = result.suggested_actions;
                    if self.context.memory_configured { let recall = self.memory.lodestone(&serde_json::json!({"op": "recall", "query": self.context.user_input, "limit": 3, "max_chars": 400})).await; let hits: Vec<serde_json::Value> = recall.as_ref().ok().and_then(|v| v.get("hits")).and_then(|v| v.as_array()).cloned().unwrap_or_default(); if hits.is_empty() { let cats: Vec<String> = self.memory.lodestone(&serde_json::json!({"op": "list"})).await.ok().and_then(|v| v.get("cards").and_then(|c| c.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())).unwrap_or_default(); if !cats.is_empty() { self.context.auto_cards = Some(format!("[theme-card catalog — no recall hit for this wording; cards available: {}. If answering needs them, call memory_search with short topical queries and scope=\"cards\"; an empty automatic recall is not proof of no memory.]", cats.join(", "))); } } else { let lines: Vec<String> = hits.iter().map(|h| format!("- {} › {} [{}] {} {}", h.get("card").and_then(|v|v.as_str()).unwrap_or(""), h.get("title").and_then(|v|v.as_str()).unwrap_or(""), h.get("status").and_then(|v|v.as_str()).unwrap_or(""), h.get("handle").and_then(|v|v.as_str()).unwrap_or(""), h.get("snippet").and_then(|v|v.as_str()).unwrap_or(""))).collect(); self.context.auto_cards = Some(format!("[theme-card recall — separate source lane, snippets only; use memory_search(scope:\"cards\") or read for more]\n{}", lines.join("\n"))); } }
                    // P10a (helix-mind:ADR-0031): on-demand cognitive craft —
                    // deterministic zero-token orchestration BEFORE the
                    // LLM reasoning step. Triggered by physical ability
                    // (GrpcMindAdapter implements craft; Noop returns
                    // Err and the loop skips — enhancement, never a
                    // dependency). Structured commands (!) skip thinking:
                    // the plan already exists. Degradation is silent:
                    // craft failure leaves craft_note = None.
                    let preview: Vec<String> = self
                        .context
                        .memory_nodes
                        .iter()
                        .take(2)
                        .map(|n| {
                            let cut: String = n.content.chars().take(100).collect();
                            cut
                        })
                        .collect();
                    info!(
                        "[MemoryRetrieval] {}",
                        if self.context.memory_configured { memory_status_line_with_time(&self.context.memory_nodes, None) } else { memory_status_line(false, 0, None) }
                    );
                    if !preview.is_empty() {
                        info!("[MemoryRetrieval] preview: {:?}", preview);
                    }
                    if !self.context.structured {
                        let job_id = crate::contract::derive_job_id(&self.context.user_input);
                        match self.memory.craft(&self.context.user_input, &job_id).await {
                            Ok(note) => {
                                let synth: String = note.synthesis.chars().take(120).collect();
                                info!("[MemoryRetrieval] craft note (0 tokens): {}", synth);
                                self.context.craft_note = Some(note);
                            }
                            Err(e) => {
                                self.context.craft_note = None;
                                trace!("[MemoryRetrieval] craft skipped: {}", e);
                            }
                        }
                    }
                    if result.impasse_level > 2 {
                        Ok(TransitionCondition::Failure)
                    } else {
                        Ok(TransitionCondition::Success)
                    }
                }
                Err(e) => {
                    warn!(
                        "[MemoryRetrieval] {}",
                        memory_status_line(self.context.memory_configured, 0, Some(&e.to_string()))
                    );
                    Ok(TransitionCondition::Success)
                }
            }
    }
}

/// 记忆检索的**状态行**：只有两种形态，**"没配"不许装成"查到 0 条"**。
///
/// `unreachable(...)` 与 `reachable(nodes=0)` 是两件不同的事：
/// 前者说"没有记忆源"，后者说"有源、但它这次没给东西"。混成一个 `0` 是伪证。
pub fn memory_status_line(configured: bool, nodes: usize, error: Option<&str>) -> String {
    match (configured, error) {
        (false, _) => "unreachable(not-configured)".to_string(),
        (true, Some(e)) => format!("unreachable(error={e})"),
        (true, None) => format!("reachable(nodes={nodes})"),
    }
}

/// 带"最近一条"的时刻：检索**一次**带回全部时间戳（wire 上已有）⇒ 取最新，不逐条往返。
/// 时间只**显示**在这里，**不进 prompt**（`VISION-DETAILS §4.2 ③` 硬禁止）。
pub fn memory_status_line_with_time(n: &[crate::adapters::MemoryNode], e: Option<&str>) -> String {
    match e {
        Some(e) => format!("unreachable(error={e})"),
        None => format!("reachable(nodes={}, newest={}, colloid={})", n.len(), n.iter().filter_map(|x| x.when.as_deref()).max().unwrap_or("-"), n.iter().filter(|x| x.concentration == "Colloidal").count()),
    }
}

#[cfg(test)]
mod memory_status_tests;
