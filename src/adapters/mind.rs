//! GrpcMindAdapter — Helix-Mind gRPC 记忆契约客户端（P10a 契约对齐，ADR-0001）。
//!
//! T2 补全（2026-08-28，含系统探针裁决）：
//! - `EnergyContext` 完整构造（含 `budget_tier`，由确定性推导 + **真实系统负载**产生）
//! - 系统探针（sysinfo）：`system_load` 从真实 CPU/内存负载归一化，激活 Mind 紧急
//!   通路（retrieval `system_load > 0.9` 紧急模式），身体生命体征 → Mind 决策
//! - W3C 根 `traceparent` 生成（`00-{32hex}-{16hex}-01`，uuid）
//! - 去硬编码：`suggested_mode`/`allow_imagination`/`autonomy_level` 由推导函数产生
//! - 降级钩子：gRPC 失败时记录降级事件（含 traceparent，可观测），fail-open 由上层接管
//!
//! 生态手套感知（MCP/宇树/Unity/鸿蒙可用性）为 P10b 渐进扩展，P10a 仅预留（见下方注记）。
//! 推导说明：当前为确定性启发式 + 系统探针（P10a 最小正确）；P10b 接入状态机（states.rs）
//! 与生态手套感知后扩展。

use async_trait::async_trait;
use std::sync::atomic::{AtomicU8, Ordering};
use sysinfo::System;
use tonic::transport::Channel;
use tracing::warn;
use uuid::Uuid;

use crate::config::MindConfig;
use crate::helix_mind_api::helix_mind_client::HelixMindClient;
use crate::helix_mind_api::{
    AnaWakeupAckRequest, AnaWakeupRequest, AutonomyLevel, BudgetTier, CognitiveMode, EnergyContext,
    HelixConsolidateRequest, HelixCraftRequest, HelixQueryRequest, RememberRequest,
    L2ClaimListRequest, L2DerivationPremise, L2VerifyDerivationRequest,
};
use super::{MemoryAdapter, MemoryNode, MindProvenance, QueryResult};

pub struct GrpcMindAdapter {
    client: HelixMindClient<Channel>,
    /// Amygdala PreAssessment 输出复杂度（1=简单/2=中等/3=复杂；0=未知，走兜底）
    complexity: AtomicU8,
    /// Mind-craft parameters (ADR-0022 O-4): single source for every adapter
    /// literal (DNA principle 11). Default = protocol defaults.
    config: MindConfig,
}

impl GrpcMindAdapter {
    pub async fn new(
        endpoint: &str,
        config: MindConfig,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let channel = Channel::from_shared(endpoint.to_string())?
            .connect()
            .await?;
        let client = HelixMindClient::new(channel);
        Ok(Self {
            client,
            complexity: AtomicU8::new(0),
            config,
        })
    }
}

#[async_trait]
impl MemoryAdapter for GrpcMindAdapter {
    async fn assemble_context(&self, query: &str, job_id: &str, budget_tier: i32, stable_head: &str, snapshot_coord: &str, card: Option<&str>) -> Result<crate::adapters::AssembledContext, String> {
        let req = crate::helix_mind_api::AssembleContextRequest {
            query: query.to_string(), job_id: job_id.to_string(), budget_tier,
            budget_chars: 0, stable_head: stable_head.to_string(), snapshot_coord: snapshot_coord.to_string(),
            traceparent: generate_traceparent(), card: card.unwrap_or("").to_string(),
        };
        match self.client.clone().assemble_context(req).await {
            Ok(r) => { let a = r.into_inner(); let b = a.budget_report.unwrap_or_default();
                Ok(crate::adapters::AssembledContext { stable_prefix: a.stable_prefix, volatile_tail: a.volatile_tail,
                    budget_chars: b.budget_chars, used_chars: b.used_chars, nodes_total: b.nodes_total, nodes_kept: b.nodes_kept,
                    nodes_dropped: b.nodes_dropped, budget_full: b.budget_full, stripped_tail_lines: b.stripped_tail_lines,
                    stripped_ids: b.stripped_ids, dropped_ids: a.dropped.iter().map(|d| d.id.clone()).collect(), snapshot_coord: a.snapshot_coord, rule_id: a.rule_id, mind_llm_calls: a.mind_llm_calls }) }
            Err(e) => Err(e.to_string()),
        }
    }
    async fn query(&self, query: &str, include_recessive: bool) -> Result<QueryResult, String> {
        // W3C 根 traceparent（DNA 原则 9：Anaphase 生成根，Mind 只透传）。
        let traceparent = generate_traceparent();
        // 身体生命体征：真实系统负载 → EnergyContext.system_load（激活 Mind 紧急通路）。
        let system_load = probe_system_load(self.config.probe_fallback);
        let suggested_mode = derive_suggested_mode(
            query,
            self.complexity.load(Ordering::Relaxed),
            &self.config,
        );
        let request = tonic::Request::new(build_query_request(
            query,
            include_recessive,
            suggested_mode,
            system_load,
            traceparent.clone(),
            &self.config,
        ));
        match self.client.clone().helix_query(request).await {
            Ok(response) => {
                let inner = response.into_inner(); let keywords = self.client.clone().query_keywords(tonic::Request::new(crate::helix_mind_api::QueryKeywordsRequest { query: query.to_string() })).await.ok().map(|r| r.into_inner().keywords);
                // ADR-0042 T6: the white-box must report what SA-Core actually
                // computed this cycle (`activation_vector`, proto field 13). The
                // vector was reserved and wired end-to-end in ADR-0042, but nothing
                // on this side ever read it — so the panel displayed the persisted
                // `heat` column, which no code writes.
                //
                // Fallback: a node the diffusion never energised keeps its persisted
                // heat. Reporting 0.0 would claim "SA-Core chose nothing here" when
                // the truth is "SA-Core did not consider it" — a different fact.
                let activations: std::collections::HashMap<String, f64> = inner
                    .activation_vector
                    .iter()
                    .map(|a| (a.node_id.clone(), a.activation))
                    .collect();
                Ok(QueryResult { edges: Some(inner.edges.iter().map(|e| crate::adapters::MemoryEdge { source_id: e.source_id.clone(), target_id: e.target_id.clone(), weight: e.weight, relation_type: e.relation_type.clone(), is_soft: e.is_soft }).collect()), trace_id: (!inner.trace_id.is_empty()).then(|| inner.trace_id.clone()), latency_ms: Some(inner.latency_ms), is_partial: Some(inner.is_partial), exhaustion_reason: (!inner.exhaustion_reason.is_empty()).then(|| inner.exhaustion_reason.clone()),
                    nodes: inner
                        .nodes
                        .into_iter()
                        .map(|n| {
                            // ADR-0042 T6: report what SA-Core computed THIS cycle,
                            // not the persisted `heat` column. Resolved before the
                            // struct literal because the literal moves `n.id`.
                            let activation =
                                activations.get(n.id.as_str()).copied().unwrap_or(n.heat);
                            MemoryNode {
                                concentration: n.concentration.clone(),
                                when: n.created_at.map(|t| {
                                    chrono::DateTime::<chrono::Utc>::from_timestamp(t.seconds, t.nanos as u32)
                                        .map(|d| d.to_rfc3339())
                                        .unwrap_or_default()
                                }),
                                content: n.content_json,
                                id: n.id,
                                tier: n.node_type,
                                activation,
                                phase: n.phase_state,
                                recessive: n.is_recessive, abstract_provenance: n.abstract_provenance,
                            }
                        })
                        .collect(),
                    impasse_level: inner.impasse_level as u8,
                    suggested_actions: inner
                        .suggested_actions
                        .into_iter()
                        .map(|a| a.action_type)
                        .collect(),
                    // These two rode the wire all along (HelixQueryResult fields 1-2) and
                    // were simply not copied out. Keeping `suggested_mode` beside the
                    // effective one is the point: the interesting fact is the DIFFERENCE.
                    provenance: Some(MindProvenance {
                        suggested_mode: suggested_mode.as_str_name().to_string(),
                        effective_mode: mode_name(inner.effective_mode),
                        negotiation: inner.mode_negotiation,
                    }), retrieval_keywords: keywords,
                })
            }
            Err(e) => {
                // 降级钩子：记录降级事件（含 traceparent，可观测），fail-open 由上层接管。
                warn!("mind degraded: traceparent={} err={}", traceparent, e);
                Err(e.to_string())
            }
        }
    }

    async fn remember(&self, content: &str, parent_ids: &[String]) -> Result<String, String> {
        self.remember_node(content, -1, parent_ids).await
    }

    /// Write a memory node at an explicit layer (L0-L3; -1 = protocol default
    /// L3). One adapter method, any layer: the orchestrator names the layer,
    /// Mind enforces the meaning (helix-mind:ADR-0033 layer semantics).
    async fn remember_node(&self, content: &str, node_type: i32, parent_ids: &[String]) -> Result<String, String> {
        let request = tonic::Request::new(RememberRequest {
            content: content.to_string(),
            node_type,
            // ADR-0043 T5b: Mind turns these into `derived_from` + one edge each.
            parent_ids: parent_ids.to_vec(),
        });
        let response = self.client
            .clone()
            .remember(request)
            .await
            .map_err(|e| e.to_string())?;
        // ADR-0043 D3: surface the id instead of discarding it.
        Ok(response.into_inner().node_id)
    }

    /// P10a (helix-mind:ADR-0031): cognitive craft trigger. Deterministic orchestration
    /// on the Mind side (helix_craft). Process+mode pairs and constraints
    /// come from MindConfig (protocol defaults, DNA principle 11) — the
    /// loop only asks "should I think", this adapter decides "how to think"
    /// (按需驱动). Zero tokens (DeterministicAdapter default on Mind).
    /// Degradation: any failure surfaces as Err, the caller skips craft
    /// injection (enhancement, not a dependency).
    async fn craft(&self, query: &str, job_id: &str) -> Result<super::CraftNote, String> {
        let steps: Vec<crate::helix_mind_api::ProcessStep> = self
            .config
            .craft_steps
            .iter()
            .map(|(process, mode)| crate::helix_mind_api::ProcessStep {
                process: process.clone(),
                mode: mode.clone(),
            })
            .collect();
        let request = tonic::Request::new(HelixCraftRequest {
            query: query.to_string(),
            steps,
            global_constraints: self.config.craft_constraints.clone(),
            job_id: job_id.to_string(),
            energy_context: None,
            autonomy_level: 0, // Agent
            traceparent: String::new(),
        });
        let inner = self
            .client
            .clone()
            .helix_craft(request)
            .await
            .map_err(|e| e.to_string())?
            .into_inner();
        Ok(super::CraftNote {
            trace_id: inner.trace_id,
            synthesis: inner.synthesis,
            value_grade: inner.value_grade,
        })
    }

    /// P10d (helix-mind:ADR-0032): wake-up check — ask Mind's agenda for due alarms
    /// (ana_wakeup). The jitter window (peak-congestion guard) comes from
    /// MindConfig (human config default 60, 0 = off). Degradation: Err
    /// surfaces to the caller, which skips the check silently.
    async fn wakeup(&self, jitter_minutes: u32) -> Result<Vec<super::WakeupAlarm>, String> {
        let request = tonic::Request::new(AnaWakeupRequest { jitter_minutes });
        let inner = self
            .client
            .clone()
            .ana_wakeup(request)
            .await
            .map_err(|e| e.to_string())?
            .into_inner();
        Ok(inner
            .alarms
            .into_iter()
            .map(|a| super::WakeupAlarm {
                job_id: a.job_id,
                action: a.action,
                due_at: a.due_at,
                mode: a.mode,
                claim_id: a.claim_id,
            })
            .collect())
    }

    /// P10d (helix-mind:ADR-0032): acknowledge a claimed alarm (done / renewed).
    async fn wakeup_ack(&self, claim_id: &str, status: &str) -> Result<(), String> {
        let request = tonic::Request::new(AnaWakeupAckRequest {
            claim_id: claim_id.to_string(),
            status: status.to_string(),
        });
        let inner = self
            .client
            .clone()
            .ana_wakeup_ack(request)
            .await
            .map_err(|e| e.to_string())?
            .into_inner();
        if inner.success {
            Ok(())
        } else {
            Err(inner.message)
        }
    }

    /// P10d (helix-mind:ADR-0032): run a Mind metabolism action (helix_consolidate).
    /// The action value from an alarm maps directly to the consolidate kind
    /// ("hibernate" → sleep review chain, P10c).
    async fn consolidate(&self, kind: &str) -> Result<(), String> {
        let request = tonic::Request::new(HelixConsolidateRequest {
            r#type: kind.to_string(),
        });
        let inner = self
            .client
            .clone()
            .helix_consolidate(request)
            .await
            .map_err(|e| e.to_string())?
            .into_inner();
        if inner.success {
            Ok(())
        } else {
            Err(inner.message)
        }
    }

    async fn lodestone(&self, args: &serde_json::Value) -> Result<serde_json::Value, String> {
        use crate::helix_mind_api::*;
        let s = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let mut c = self.client.clone();
        let op = args.get("op").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
        match op.as_str() {
            "list" => { let cards = c.lodestone_list(tonic::Request::new(LodestoneListRequest {})).await.map_err(|e| e.to_string())?.into_inner().cards; let hint = if cards.is_empty() { "空库：要建主题卡请用 op=create_card，card=themes/<slug>.md，title,text；不用先 read。写后 read depth=lodes 验读。" } else { "" }; Ok(serde_json::json!({ "ok": true, "cards": cards, "hint": hint })) },
            "recall" => { let mut qs: Vec<String> = args.get("queries").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default(); if qs.is_empty() { let q=s("query"); if !q.trim().is_empty() { qs.push(q.trim().to_string()); } } if qs.is_empty() { return Err("lodestone recall: need query or queries".to_string()); } let limit=args.get("limit").and_then(|v| v.as_u64()).unwrap_or(5).clamp(1,20) as usize; let max_chars=args.get("max_chars").and_then(|v| v.as_u64()).unwrap_or(1200).clamp(80,12000) as usize; let only_card=s("card"); let mut cards=c.lodestone_list(tonic::Request::new(LodestoneListRequest {})).await.map_err(|e| e.to_string())?.into_inner().cards; if !only_card.is_empty() { cards.retain(|x| x == &only_card); } let terms: Vec<String> = { let mut v:Vec<String>=Vec::new(); for q in &qs { let low=q.to_lowercase(); let clean:String=low.chars().filter(|c| c.is_alphanumeric()).collect(); let cc:Vec<char>=clean.chars().collect(); for w in cc.windows(2) { v.push(w.iter().collect::<String>()); } for w in low.split(|c:char| !c.is_alphanumeric()).filter(|w| w.chars().count()>=2) { v.push(w.to_string()); } } v.sort(); v.dedup(); v }; if terms.is_empty() { return Err("lodestone recall: query has no usable terms".to_string()); } let mut hits: Vec<(usize, serde_json::Value)> = Vec::new(); let mut scanned=0usize; let mut seen_cards=0usize; for card in &cards { let lodes_r = match c.lodestone_read(tonic::Request::new(LodestoneReadRequest { card: card.clone(), depth: "lodes".to_string(), slug: String::new(), anchor: String::new() })).await { Ok(v)=>v.into_inner(), Err(_)=>continue }; seen_cards+=1; let metas: Vec<(String,String)> = lodes_r.text.lines().filter_map(|line| line.strip_prefix("# ")).filter_map(|rest| rest.rsplit_once("  [").map(|(t,s)| (t.to_string(), s.trim_end_matches(']').to_string()))).collect(); for (i, slug) in lodes_r.slugs.iter().enumerate() { let body = match c.lodestone_read(tonic::Request::new(LodestoneReadRequest { card: card.clone(), depth: "body".to_string(), slug: slug.clone(), anchor: String::new() })).await { Ok(v)=>v.into_inner().text, Err(_)=>continue }; scanned+=1; let (title,status)=metas.get(i).cloned().unwrap_or((slug.clone(), String::new())); let mut heading=String::new(); let mut best=0usize; let mut snip=String::new(); for line in body.lines() { let t=line.trim(); if t.is_empty() { continue; } if t.starts_with('#') { if t.starts_with("## ") || t.starts_with("### ") { heading=t.trim_start_matches('#').trim().to_string(); } continue; } let cand=if heading.is_empty() { format!("{} — {}", title, t) } else { format!("{} — {}: {}", title, heading, t) }; let low=cand.to_lowercase(); let sc=terms.iter().filter(|x| low.contains(x.as_str())).count(); if sc>best { best=sc; snip=cand; } } if best==0 { continue; } let handle=lodes_r.handles.get(i).cloned().unwrap_or_default(); hits.push((best, serde_json::json!({ "card": card, "slug": slug, "title": title, "status": status, "handle": handle, "snippet": snip, "score": best }))); } } hits.sort_by(|a,b| b.0.cmp(&a.0)); let total_hits=hits.len(); let mut out_hits: Vec<serde_json::Value> = Vec::new(); let mut used=0usize; let mut truncated=false; for (_, mut v) in hits.into_iter() { if out_hits.len() >= limit { truncated=true; break; } let sn=v["snippet"].as_str().unwrap_or("").to_string(); let take=max_chars.saturating_sub(used); if take < 20 { truncated=true; break; } if sn.chars().count() > take { v["snippet"]=serde_json::json!(format!("{}…", sn.chars().take(take).collect::<String>())); used += take; out_hits.push(v); truncated=true; break; } used += sn.chars().count(); out_hits.push(v); } let omitted=total_hits.saturating_sub(out_hits.len()); let hint=if total_hits==0 { "recall 没有命中。不要自动加载整卡；可换关键词再 recall，或 read 指定 lode。" } else if truncated { "结果已按预算截断；需要更多可再 recall 或缩小问题。" } else { "" }; Ok(serde_json::json!({ "ok": true, "queries": qs, "hits": out_hits, "total_hits": total_hits, "omitted": omitted, "used_chars": used, "truncated": truncated, "scanned_cards": seen_cards, "scanned_lodes": scanned, "hint": hint })) } "read" => { let r = c.lodestone_read(tonic::Request::new(LodestoneReadRequest { card: s("card"), depth: s("depth"), slug: s("slug"), anchor: s("anchor") })).await.map_err(|e| e.to_string())?.into_inner(); Ok(serde_json::json!({ "ok": true, "text": r.text, "diagnostics": r.diagnostics, "slugs": r.slugs, "handles": r.handles })) }
            "add_lode" | "create_card" | "absorb" | "converge" | "self_sign" | "compress" | "move_pointer" => { let op_name = if op == "create_card" { "add_lode".to_string() } else { op.clone() }; let r = c.lodestone_apply(tonic::Request::new(LodestoneApplyRequest { card: s("card"), op: op_name, slug: s("slug"), title: s("title"), text: s("text"), topic: s("topic"), signer: s("signer"), reason: s("reason") })).await.map_err(|e| e.to_string())?.into_inner(); Ok(serde_json::json!({ "ok": r.ok, "text": r.text, "audit": r.audit, "diagnostics": r.diagnostics, "event_seq": r.event_seq, "slug": r.slug, "handle": r.handle, "accepted_revisions": r.accepted_revisions, "hint": if op == "create_card" || op == "add_lode" { "请再用 read depth=lodes 验读。" } else { "" } })) }
            other => Err(format!("lodestone: unknown op: {other}")),
        }
    }

    async fn l2_claims(&self, query: &str) -> Result<Vec<crate::adapters::L2ClaimBrief>, String> {
        let req = L2ClaimListRequest { query: query.to_string(), include_non_citable: false, limit: self.config.l2_claim_limit };
        let r = self.client.clone().l2_claim_list(tonic::Request::new(req)).await.map_err(|e| e.to_string())?.into_inner();
        Ok(r.claims.into_iter().map(|c| crate::adapters::L2ClaimBrief {
            claim_id: c.claim_id, name: c.name, aliases: c.aliases, formal_json: c.formal_json,
            scope: c.scope, assumptions: c.assumptions, phase: c.phase, use_class: c.use_class,
            supported: c.supported, total: c.total, originators: c.originators,
            registrars: c.registrars, content_cid: c.content_cid,
        }).collect())
    }

    async fn verify_derivation(&self, args: &serde_json::Value) -> Result<serde_json::Value, String> {
        let arr = args.get("premises").and_then(|v| v.as_array()).ok_or("verify_derivation: premises must be an array")?;
        let mut premises = Vec::new();
        for p in arr {
            let claim_id = p.get("claim_id").and_then(|v| v.as_str()).ok_or("verify_derivation: premise.claim_id missing")?;
            let slot_id = p.get("slot_id").and_then(|v| v.as_str()).ok_or("verify_derivation: premise.slot_id missing")?;
            let vv = p.get("version").ok_or("verify_derivation: premise.version missing")?;
            let version = if let Some(n) = vv.as_u64() { n as u32 }
                else if let Some(t) = vv.as_str() { t.trim().trim_start_matches('v').parse::<u32>().map_err(|_| "verify_derivation: premise.version must be a number or vN")? }
                else { return Err("verify_derivation: premise.version must be a number or vN".into()); };
            premises.push(L2DerivationPremise { claim_id: claim_id.to_string(), version, slot_id: slot_id.to_string() });
        }
        let target_claim_id = args.get("target_claim_id").and_then(|v| v.as_str()).ok_or("verify_derivation: target_claim_id missing")?.to_string();
        let target_slot_id = args.get("target_slot_id").and_then(|v| v.as_str()).ok_or("verify_derivation: target_slot_id missing")?.to_string();
        let certificate_json = match args.get("certificate_json").or_else(|| args.get("certificate")) {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(v) => serde_json::to_string(v).map_err(|e| e.to_string())?,
            None => return Err("verify_derivation: certificate_json missing".into()),
        };
        let req = L2VerifyDerivationRequest { premises, target_claim_id, target_slot_id, certificate_json };
        let r = self.client.clone().l2_verify_derivation(tonic::Request::new(req)).await.map_err(|e| e.to_string())?.into_inner();
        let used = r.used_premises.iter().map(|p| serde_json::json!({"claim_id": p.claim_id, "version": p.version, "slot_id": p.slot_id})).collect::<Vec<_>>();
        Ok(serde_json::json!({"verdict": r.verdict, "reason": r.reason, "used_premise_indices": r.used_premise_indices,
            "used_premises": used, "target_claim_id": r.target_claim_id, "target_slot_id": r.target_slot_id,
            "target_version": r.target_version, "admitted": r.admitted, "derivation_json": r.derivation_json, "proof_chain": r.proof_chain}))
    }

    async fn conversation_append(&self, conversation_id: &str, turn_key: &str, entries: &[(String, String)], card: Option<&str>) -> Result<u64, String> { use crate::helix_mind_api::*; let mut c = self.client.clone(); let entries = entries.iter().map(|(role, text)| ConversationEntry { seq: 0, role: role.clone(), text: text.clone() }).collect::<Vec<_>>(); let r = c.conversation_append(tonic::Request::new(ConversationAppendRequest { conversation_id: conversation_id.to_string(), turn_key: turn_key.to_string(), entries, card: card.unwrap_or("").to_string() })).await.map_err(|e| e.to_string())?.into_inner(); Ok(r.as_of_seq) }
    async fn conversation_tail(&self, conversation_id: &str, limit: u32) -> Result<serde_json::Value, String> { use crate::helix_mind_api::*; let mut c = self.client.clone(); let r = c.conversation_tail(tonic::Request::new(ConversationTailRequest { conversation_id: conversation_id.to_string(), limit })).await.map_err(|e| e.to_string())?.into_inner(); let entries = r.entries.into_iter().map(|e| serde_json::json!({ "seq": e.seq, "role": e.role, "text": e.text })).collect::<Vec<_>>(); Ok(serde_json::json!({ "entries": entries, "as_of_seq": r.as_of_seq, "has_more": r.has_more })) } async fn conversation_card(&self, conversation_id: &str) -> Result<Option<String>, String> { use crate::helix_mind_api::*; let mut c = self.client.clone(); let r = c.conversation_card(tonic::Request::new(ConversationCardRequest { conversation_id: conversation_id.to_string() })).await.map_err(|e| e.to_string())?.into_inner(); Ok(r.found.then_some(r.card)) }

    fn set_complexity(&self, level: u8) { self.complexity.store(level.clamp(0, 3), Ordering::Relaxed); }
}

/// 生成 W3C TraceContext 根 `traceparent`：`00-<32hex trace_id>-<16hex span_id>-01`。
/// 零新依赖：uuid v4 `.simple()` 产生 32 hex（无连字符）。
fn generate_traceparent() -> String {
    let trace_id = Uuid::new_v4().simple().to_string(); // 32 hex
    let span_id: String = Uuid::new_v4().simple().to_string()[..16].to_string(); // 16 hex
    format!("00-{}-{}-01", trace_id, span_id)
}

/// 系统探针：归一化系统负载（0-1），取 CPU 与内存占用之较大者（保守）。
/// 激活 Mind 紧急通路（retrieval `system_load > 0.9` 触发纯算法降级）。
/// 同步轻量调用（P10a 最小；未来可 spawn_blocking）。
/// 探针失败回退 `fallback`（协议默认 0.5，中性保守——不假装空闲，也不假装满载）。
fn probe_system_load(fallback: f64) -> f64 {
    let mut sys = System::new_all();
    sys.refresh_cpu_usage();
    sys.refresh_memory();
    let cpu = sys.global_cpu_info().cpu_usage() as f64 / 100.0;
    let mem = if sys.total_memory() > 0 {
        sys.used_memory() as f64 / sys.total_memory() as f64
    } else {
        0.0
    };
    if cpu.is_nan() || mem.is_nan() {
        return fallback;
    }
    cpu.max(mem).clamp(0.0, 1.0)
}

/// 预算分级推导（ADR-0010 / Helix-Mind ADR-0010）。
/// 结合 query 特征 + 真实系统负载：高负载（> config.high_load）降级——不触发昂贵的
/// Exogenous 探索；极简→Endogenous（0-token 只查晶体）；长/探索且负载正常→
/// ExogenousRequired；默认 Augmentable。阈值与关键词均来自 MindConfig
/// （ADR-0022 O-4，DNA 原则 11）。P10b 接状态机驱动。
pub fn derive_budget_tier(query: &str, system_load: f64, cfg: &MindConfig) -> BudgetTier {
    let q = query.trim();
    let len = q.chars().count();
    if system_load > cfg.high_load {
        // 高负载：极致节能，抑制探索成本。
        return if q.is_empty() || len <= cfg.short_query {
            BudgetTier::Endogenous
        } else {
            BudgetTier::Augmentable
        };
    }
    if q.is_empty() || len <= cfg.short_query {
        BudgetTier::Endogenous
    } else if len >= cfg.long_query || exploratory_intent(q, cfg) {
        BudgetTier::ExogenousRequired
    } else {
        BudgetTier::Augmentable
    }
}

/// 认知模式推导（P10b T2 状态机驱动）：`complexity` 来自 Amygdala PreAssessment 状态输出
/// （1=简单→Skilled / 2=中等→Anchor / 3=复杂→Imagination）；`0`（未知/未设状态）时
/// 回退 query 长度启发式兜底（不 panic）。长度阈值来自 MindConfig
/// （ADR-0022 O-4，DNA 原则 11）。
/// Renders a wire mode value as its stable name.
///
/// An unrecognised value is **named as unknown** rather than defaulting to a real mode:
/// a mode this side cannot read is a fact worth seeing in the ProveTrack, and silently
/// reporting `Skilled` for it would be the same defect as reporting `Pass` for an
/// unreachable gate.
fn mode_name(raw: i32) -> String {
    match CognitiveMode::try_from(raw) {
        Ok(m) => m.as_str_name().to_string(),
        Err(_) => format!("unknown({raw})"),
    }
}

/// Build the outgoing `HelixQueryRequest`.
///
/// Pure: every field is a deterministic function of its arguments. It was inline
/// in `query()` before, which is exactly why the self-authorising
/// `allow_imagination: suggested_mode == Imagination` survived review — the
/// adapter needs a live gRPC channel, so an inline literal can only be checked by
/// reading it, never by running it. Extracting it is what makes *who decides
/// what* testable: `suggested_mode` is the body's **suggestion**,
/// `allow_imagination` is the human's **grant**, and `autonomy_level` is the
/// posture. Three different authorities, one struct — worth being able to assert.
///
/// Public so `tests/mind_grant_policy.rs` can assert the wiring: `src/` sits under
/// the line-count ratchet and `tests/` does not, so the assertions live there.
pub fn build_query_request(
    query: &str,
    include_recessive: bool,
    suggested_mode: CognitiveMode,
    system_load: f64,
    traceparent: String,
    cfg: &MindConfig,
) -> HelixQueryRequest {
    HelixQueryRequest {
        query: query.to_string(),
        // 身体可建议，不决策（VISION 原则 3）：这是建议。由调用方推导后传入，
        // 以便同一份建议既进请求、也进证轨（provenance），不会出现两个来源。
        suggested_mode: suggested_mode as i32,
        energy_context: Some(build_energy_context(query, system_load, cfg)),
        include_recessive,
        // 授权来自人类自己的措辞，不由身体自我签发。见 `exploratory_intent`。
        allow_imagination: exploratory_intent(query, cfg),
        autonomy_level: derive_autonomy_level() as i32,
        traceparent,
    }
}

/// Does the human's own wording ask to explore?
///
/// This is the **human's** signal, not the body's guess, and it is the only
/// thing that may grant Imagination (`allow_imagination`). Two things were wrong
/// before:
///
/// 1. **Self-authorisation.** The grant was `suggested_mode == Imagination` —
///    the body suggested Imagination and then permitted itself to use it, so the
///    gate could never refuse. A permission the requester issues to itself is not
///    a permission (VISION 原则 3: 身体可建议，不决策).
/// 2. **An inversion.** `suggested_mode` falls back to query *length*, so
///    「探索一下这个」 is short ⇒ suggested Skilled ⇒ the human's own explicit
///    request to explore was the one case that could never reach Imagination,
///    while a long technical question with no such request could.
///
/// Single source for the explore vocabulary (DNA principle 11): the same
/// `explore_keywords` in `MindConfig` that `derive_budget_tier` already trusts.
pub fn exploratory_intent(query: &str, cfg: &MindConfig) -> bool {
    let q = query.trim();
    cfg.explore_keywords.iter().any(|k| q.contains(k))
}

pub fn derive_suggested_mode(query: &str, complexity: u8, cfg: &MindConfig) -> CognitiveMode {
    match complexity {
        1 => CognitiveMode::Skilled,
        2 => CognitiveMode::Anchor,
        3 => CognitiveMode::Imagination,
        _ => {
            let len = query.trim().chars().count();
            if len <= cfg.skilled_len {
                CognitiveMode::Skilled
            } else if len < cfg.anchor_len {
                CognitiveMode::Anchor
            } else {
                CognitiveMode::Imagination
            }
        }
    }
}

/// 自治级别推导：默认 OPEN（与既有行为一致；会话建立后不可变）。
fn derive_autonomy_level() -> AutonomyLevel {
    AutonomyLevel::Open
}

/// 构造 `EnergyContext`（含 budget_tier 前置路由 + 真实系统负载）。
///
/// 生态手套感知（MCP/宇树/Unity/鸿蒙可用性）为 **P10b 渐进扩展**：P10a 无对应字段，
/// 预留扩展位（未来可经独立状态/新契约字段传递，勿增实体）。
fn build_energy_context(query: &str, system_load: f64, cfg: &MindConfig) -> EnergyContext {
    EnergyContext {
        token_budget: cfg.token_budget,
        // heliotropism=0.0: P10a unimplemented neutral (derived, ADR-0022).
        heliotropism: 0.0,
        pulse: cfg.pulse,
        vigilance: cfg.vigilance,
        latency_limit_ms: cfg.latency_limit_ms,
        system_load,
        familiarity: cfg.familiarity,
        // impasse_depth=0: cycle-start impasse (derived, ADR-0022).
        impasse_depth: 0,
        budget_tier: derive_budget_tier(query, system_load, cfg) as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traceparent_is_w3c_format() {
        let tp = generate_traceparent();
        // 00-{32 hex}-{16 hex}-01
        let parts: Vec<&str> = tp.split('-').collect();
        assert_eq!(parts.len(), 4, "4 段: {:?}", parts);
        assert_eq!(parts[0], "00");
        assert_eq!(parts[0..=0], ["00"]);
        assert_eq!(parts[1].len(), 32);
        assert_eq!(parts[2].len(), 16);
        assert_eq!(parts[3], "01");
        assert!(parts[1].chars().all(|c| c.is_ascii_hexdigit()));
        assert!(parts[2].chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn traceparent_is_unique() {
        let a = generate_traceparent();
        let b = generate_traceparent();
        assert_ne!(a, b, "每次生成必须唯一（根 trace）");
    }

    #[test]
    fn budget_tier_simple_is_endogenous() {
        assert_eq!(derive_budget_tier("现在几点", 0.2, &MindConfig::default()), BudgetTier::Endogenous);
        assert_eq!(derive_budget_tier("你好", 0.2, &MindConfig::default()), BudgetTier::Endogenous);
        assert_eq!(derive_budget_tier("", 0.2, &MindConfig::default()), BudgetTier::Endogenous);
    }

    #[test]
    fn budget_tier_default_is_augmentable() {
        assert_eq!(
            derive_budget_tier("帮我查一下昨天的会议记录", 0.2, &MindConfig::default()),
            BudgetTier::Augmentable
        );
    }

    #[test]
    fn budget_tier_long_or_explore_is_exogenous() {
        let long = "请深入探索这个分布式系统在极端故障场景下的全部可能性与未知边界以及多方案权衡";
        assert_eq!(derive_budget_tier(long, 0.2, &MindConfig::default()), BudgetTier::ExogenousRequired);
        assert_eq!(
            derive_budget_tier("帮我研究一下这个课题", 0.2, &MindConfig::default()),
            BudgetTier::ExogenousRequired
        );
    }

    #[test]
    fn budget_tier_high_load_suppresses_exogenous() {
        // 高负载（0.9）：探索性查询被降级为 Augmentable（极致节能）。
        assert_eq!(
            derive_budget_tier("帮我研究一下这个课题", 0.9, &MindConfig::default()),
            BudgetTier::Augmentable,
            "高负载不得触发昂贵探索"
        );
        // 高负载 + 极简 → Endogenous。
        assert_eq!(derive_budget_tier("你好", 0.9, &MindConfig::default()), BudgetTier::Endogenous);
    }

    #[test]
    fn suggested_mode_scales_with_length_fallback() {
        // 无状态（complexity=0）→ 长度启发式兜底
        assert_eq!(derive_suggested_mode("你好", 0, &MindConfig::default()), CognitiveMode::Skilled);
        assert_eq!(derive_suggested_mode("帮我查一下昨天的会议记录", 0, &MindConfig::default()), CognitiveMode::Anchor);
        let long = "请深入分析这个复杂系统的架构与多维度权衡并给出完整方案建议与风险边界以及所有潜在的未知变量和未来可能的演进方向与备选路径";
        assert_eq!(derive_suggested_mode(long, 0, &MindConfig::default()), CognitiveMode::Imagination);
    }

    #[test]
    fn suggested_mode_state_driven_overrides_length() {
        // 状态机驱动：complexity 明确时优先于 query 长度
        assert_eq!(derive_suggested_mode("你好", 3, &MindConfig::default()), CognitiveMode::Imagination, "复杂状态 → Imagination 无视短 query");
        assert_eq!(derive_suggested_mode(long_query(), 1, &MindConfig::default()), CognitiveMode::Skilled, "简单状态 → Skilled 无视长 query");
        assert_eq!(derive_suggested_mode("你好", 2, &MindConfig::default()), CognitiveMode::Anchor);
    }

    fn long_query() -> &'static str {
        "请深入分析这个复杂系统的架构与多维度权衡并给出完整方案建议与风险边界以及所有潜在的未知变量和未来可能的演进方向与备选路径"
    }

    #[test]
    fn energy_context_carries_budget_tier_and_load() {
        let ec = build_energy_context("帮我查一下昨天的会议记录", 0.3, &MindConfig::default());
        assert_eq!(ec.budget_tier, BudgetTier::Augmentable as i32);
        assert_eq!(ec.token_budget, 1000);
        assert!((ec.system_load - 0.3).abs() < 1e-9, "system_load 透传");
        let ec2 = build_energy_context("现在几点", 0.3, &MindConfig::default());
        assert_eq!(ec2.budget_tier, BudgetTier::Endogenous as i32);
    }

    #[test]
    fn probe_system_load_is_in_unit_range() {
        // sysinfo 探针在测试环境返回 [0,1] 归一化负载（macOS 可用）。
        let load = probe_system_load(MindConfig::default().probe_fallback);
        assert!(
            (0.0..=1.0).contains(&load),
            "system_load 必须在 [0,1]，实际 {}",
            load
        );
    }

    #[test]
    fn autonomy_defaults_open() {
        assert_eq!(derive_autonomy_level(), AutonomyLevel::Open);
    }
}
