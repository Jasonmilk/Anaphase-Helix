//! Controlled main-path loop: FlowModus route, Helix-Mind memory, Tuck gate,
//! HITL + safety audit, then Tentacle action — all journaled through the same
//! kernel journal. Bounded rounds preserve the legacy A→B→A no-progress stop.

use super::control::ControlChain;
use super::prompt::{self, PlanDecision};
use super::{evidence_list, report, verdict_record, Continuation, FoundationRuntime, RuntimeError, TaskReport, TaskRequest};
use crate::adapters::MemoryNode;
use crate::contract::{derive_job_id, derive_seen_bloom, Call};
use crate::evidence::EvidenceRecord;
use crate::hitl::HITLApprover;
use crate::kernel::{Kernel, RouteObservation, SessionJournal, StepState};
use crate::ledger::LedgerRecord;
use crate::run_cycle::safety_gate;
use crate::security::GateCheck;
use crate::session_events::try_allocate_period_id;
use std::collections::HashSet;

impl FoundationRuntime {
    pub(super) async fn run_controlled(
        &self,
        request: TaskRequest,
        continuation: Option<Continuation>,
    ) -> Result<TaskReport, RuntimeError> {
        let control = self.control.as_ref().expect("controlled runtime requires control");
        if request.input.trim().is_empty() {
            return Err(RuntimeError::InvalidTask("task input is empty".to_string()));
        }
        let job_id = derive_job_id(&request.input);
        let period_id = try_allocate_period_id(&job_id, self.clock.now()).map_err(RuntimeError::Identity)?;
        let mut journal = SessionJournal::create(self.session_events_dir.clone(), &period_id, &job_id, self.redact.clone())?;
        let mut kernel = Kernel::new(&period_id, &job_id, self.clock.clone());
        kernel.start(&mut journal, &request.input)?;
        if let Some(cont) = &continuation {
            kernel.record_continuation(&mut journal, &cont.parent_period_id)?;
        }
        if let Some(observation) = &self.identity_observation {
            kernel.record_identity_assembled(&mut journal, observation.clone())?;
        }
        kernel.checkpoint(&mut journal, "job_started")?;
        let history = continuation.as_ref().map(|c| c.history.as_str());

        let mut route_obs: Option<RouteObservation> = None;
        if let Some(route) = &control.route {
            let obs = route.resolve(&request.input, &period_id).await;
            kernel.record_route_observation(&mut journal, obs.clone())?;
            kernel.checkpoint(&mut journal, "route_resolved")?;
            if !obs.ok {
                let reason = format!("model_route_failed: {}", obs.error.clone().unwrap_or_else(|| "route refused".to_string()));
                self.fail_with_verdict(&mut kernel, &mut journal, false, &reason)?;
                return Ok(self.finish_report(&kernel, &journal, route_obs, &[]));
            }
            route_obs = Some(obs);
        }

        let (observation, nodes) = self.observe_memory(&request.input).await;
        kernel.record_memory(&mut journal, observation)?;
        kernel.checkpoint(&mut journal, "memory_observed")?;

        let mut round: u32 = 0;
        let mut seen: HashSet<String> = HashSet::new();
        let mut last_sig: Option<String> = None;
        loop {
            let raw = if round == 0 {
                self.reason.reason(&prompt::plan_prompt_with_history(&request.input, &nodes, history), "foundation", &period_id).await
            } else {
                let evidence = evidence_list(&kernel);
                self.reason
                    .reason(&prompt::continue_prompt_with_history(&request.input, &nodes, &evidence, history), "foundation", &period_id)
                    .await
            };
            let raw = match raw {
                Ok(text) => text,
                Err(e) => {
                    let label = if round == 0 { "reasoning_plan_failed" } else { "reasoning_continue_failed" };
                    self.fail_with_verdict(&mut kernel, &mut journal, false, &format!("{label}: {e}"))?;
                    return Ok(self.finish_report(&kernel, &journal, route_obs.clone(), &nodes));
                }
            };
            let decision = match prompt::interpret_plan(&raw) {
                Ok(d) => d,
                Err(reason) => {
                    self.fail_with_verdict(&mut kernel, &mut journal, false, &reason)?;
                    return Ok(self.finish_report(&kernel, &journal, route_obs.clone(), &nodes));
                }
            };
            match decision {
                PlanDecision::Answer(raw_answer) => {
                    let answer = match prompt::interpret_final(&raw_answer) {
                        Ok(a) => a,
                        Err(e) => {
                            self.fail_with_verdict(&mut kernel, &mut journal, false, &format!("answer_rejected: {e}"))?;
                            return Ok(self.finish_report(&kernel, &journal, route_obs.clone(), &nodes));
                        }
                    };
                    kernel.record_reply(&mut journal, &answer)?;
                    let record = verdict_record(&kernel, &job_id, true, kernel.clock_now());
                    kernel.record_ledger(&mut journal, record)?;
                    kernel.checkpoint(&mut journal, "verdict")?;
                    kernel.complete(&mut journal)?;
                    return Ok(self.finish_report(&kernel, &journal, route_obs.clone(), &nodes));
                }
                PlanDecision::Execute(calls) => {
                    let step_ids: Vec<String> = if round == 0 {
                        kernel.record_plan(&mut journal, calls.clone())?;
                        kernel.checkpoint(&mut journal, "plan")?;
                        (0..calls.len()).map(|i| format!("s{i}")).collect()
                    } else {
                        kernel.record_round_plan(&mut journal, round, calls.clone())?;
                        kernel.checkpoint(&mut journal, &format!("plan_round_{round}"))?;
                        (0..calls.len()).map(|i| format!("r{round}s{i}")).collect()
                    };
                    if self.execute_controlled_steps(&mut kernel, &mut journal, &period_id, &job_id, control, &step_ids).await? {
                        return Ok(self.finish_report(&kernel, &journal, route_obs.clone(), &nodes));
                    }
                    let sig = round_signature(&calls, &kernel, &step_ids);
                    let repeated = !seen.insert(sig.clone()) && last_sig.as_deref() != Some(sig.as_str());
                    last_sig = Some(sig);
                    if repeated {
                        kernel.checkpoint(&mut journal, "no_progress_stop")?;
                        self.fail_with_verdict(
                            &mut kernel,
                            &mut journal,
                            false,
                            "no_progress_stop: repeated tool round signature without new progress (A→B→A)",
                        )?;
                        return Ok(self.finish_report(&kernel, &journal, route_obs.clone(), &nodes));
                    }
                    if (round as usize) + 1 >= control.max_rounds.max(1) {
                        kernel.checkpoint(&mut journal, "round_limit_reached")?;
                        self.fail_with_verdict(&mut kernel, &mut journal, false, &format!("round_limit_reached: {} round(s)", round + 1))?;
                        return Ok(self.finish_report(&kernel, &journal, route_obs.clone(), &nodes));
                    }
                    round += 1;
                }
            }
        }
    }

    fn finish_report(
        &self,
        kernel: &Kernel,
        journal: &SessionJournal,
        route: Option<RouteObservation>,
        nodes: &[MemoryNode],
    ) -> TaskReport {
        let mut out = report(kernel, journal);
        out.route = route;
        out.memory_summary = Some(crate::run_cycle::memory_summary(nodes, &evidence_list(kernel)));
        out.identity_degraded = self.identity_observation.as_ref().map(|o| o.degraded.clone()).unwrap_or_default();
        out
    }

    async fn execute_controlled_steps(
        &self,
        kernel: &mut Kernel,
        journal: &mut SessionJournal,
        period_id: &str,
        job_id: &str,
        control: &ControlChain,
        step_ids: &[String],
    ) -> Result<bool, RuntimeError> {
        let mut steps: Vec<StepState> = Vec::with_capacity(step_ids.len());
        for id in step_ids {
            steps.push(kernel.state().step(id)?.clone());
        }
        let identity_label = self.identity_labels.get("identity").cloned();
        for step in steps {
            let params = serde_json::to_string(&step.args).map_err(|e| RuntimeError::InvalidTask(format!("serialize args: {e}")))?;
            let admission =
                safety_gate::admit_detailed(&control.hitl, control.safety.as_ref(), &step.tool, std::slice::from_ref(&params)).await;
            kernel.record_safety_checked(
                journal,
                &step.tool,
                step.index,
                admission.high_risk,
                admission.hitl_label(),
                admission.audit_label(),
                admission.cleared,
                admission.refusal_reason.clone(),
            )?;
            if !admission.cleared {
                let reason = admission.refusal_reason.unwrap_or_else(|| "safety_gate_refused".to_string());
                self.block_step(kernel, journal, job_id, &step, &reason, identity_label.as_deref())?;
                return Ok(true);
            }
            match &control.gate {
                Some(gate) => {
                    let check = GateCheck {
                        job_id: period_id.to_string(),
                        index: step.index,
                        scope: control.scope.clone(),
                        tool: step.tool.clone(),
                        args_json: params.clone(),
                        identity_labels: self.identity_labels.clone(),
                    };
                    let verdict = gate.check(&check).await;
                    let permits = verdict.permits();
                    let label = verdict.label();
                    let reason = if permits { None } else { Some(verdict.blocked_reason()) };
                    kernel.record_security_gate_checked(journal, &step.tool, step.index, "installed", &label, permits, reason.clone())?;
                    if let Some(reason) = reason {
                        self.block_step(kernel, journal, job_id, &step, &reason, identity_label.as_deref())?;
                        return Ok(true);
                    }
                }
                None => {
                    let reason = if admission.high_risk { Some(HITLApprover::capability_undeclared_reason().to_string()) } else { None };
                    kernel.record_security_gate_checked(
                        journal,
                        &step.tool,
                        step.index,
                        "gate=none",
                        "gate_none",
                        reason.is_none(),
                        reason.clone(),
                    )?;
                    if let Some(reason) = reason {
                        self.block_step(kernel, journal, job_id, &step, &reason, identity_label.as_deref())?;
                        return Ok(true);
                    }
                }
            }
            kernel.start_step(journal, &step.id)?;
            let trace_id = format!("{period_id}#{}", step.index);
            let bloom = derive_seen_bloom(&step.tool, &params);
            let outcome = self.action.execute(&step.tool, &params, &trace_id, self.identity_labels.clone(), bloom.clone()).await;
            match outcome {
                Err(crate::adapters::tentacle::TentacleExecutionError::ApprovalPending(pending)) => {
                    if pending.tool != step.tool {
                        let detail = "approval_pending_challenge_binding_mismatch";
                        self.block_named_step(
                            kernel,
                            journal,
                            job_id,
                            &step,
                            "tentacle_approval_protocol_error",
                            detail,
                            identity_label.as_deref(),
                        )?;
                        return Ok(true);
                    }
                    let invocation = super::approval::PendingInvocation {
                        request_id: pending.request_id.clone(),
                        expires_at_ms: pending.expires_at_ms,
                        action_fingerprint: pending.action_fingerprint.clone(),
                        critical_reason: pending.critical_reason.clone(),
                        handle: pending.handle.clone(),
                        tool: step.tool.clone(),
                        params: params.clone(),
                        args: step.args.clone(),
                        expect: step.expect.clone(),
                        trace_id: trace_id.clone(),
                        identity_labels: self.identity_labels.clone(),
                        bloom: bloom.clone(),
                        step_index: step.index,
                        original_period_id: period_id.to_string(),
                        original_job_id: job_id.to_string(),
                        identity_label: identity_label.clone(),
                        action: self.action.clone(),
                        events_dir: self.session_events_dir.clone(),
                        redact: self.redact.clone(),
                        clock: self.clock.clone(),
                    };
                    if let Err(detail) = self.approval_registry.remember(invocation) {
                        self.block_named_step(
                            kernel,
                            journal,
                            job_id,
                            &step,
                            "tentacle_approval_protocol_error",
                            &detail,
                            identity_label.as_deref(),
                        )?;
                        return Ok(true);
                    }
                    let ledger = LedgerRecord::approval_pending(
                        job_id,
                        &step.tool,
                        step.index,
                        &pending.request_id,
                        pending.expires_at_ms,
                        &pending.action_fingerprint,
                        &pending.critical_reason,
                        identity_label.as_deref(),
                    );
                    if let Err(e) = kernel.record_ledger(journal, ledger) {
                        self.approval_registry.discard(&pending.request_id);
                        return Err(e.into());
                    }
                    if let Err(e) = kernel.record_approval_pending_requested(
                        journal,
                        &step.tool,
                        step.index,
                        &pending.request_id,
                        pending.expires_at_ms,
                        &pending.action_fingerprint,
                        &pending.critical_reason,
                    ) {
                        self.approval_registry.discard(&pending.request_id);
                        return Err(e.into());
                    }
                    if let Err(e) = kernel.checkpoint(journal, "approval_pending") {
                        self.approval_registry.discard(&pending.request_id);
                        return Err(e.into());
                    }
                    return Ok(true);
                }
                Err(crate::adapters::tentacle::TentacleExecutionError::Other(transport)) => {
                    let evidence = EvidenceRecord::new(job_id, step.index, &step.tool, step.expect.clone(), false, &transport, 0);
                    kernel.finish_step(journal, &step.id, evidence)?;
                    let record =
                        LedgerRecord::execution_failed(job_id, &step.tool, step.index, "transport", &transport, identity_label.as_deref());
                    kernel.record_ledger(journal, record)?;
                    kernel.checkpoint(journal, "execution_failed")?;
                    kernel.fail(journal, &format!("tool_transport_failed: {}#{}", step.tool, step.index))?;
                    return Ok(true);
                }
                Err(err) => {
                    let class = err.code();
                    let detail = err.detail_named();
                    self.block_named_step(kernel, journal, job_id, &step, class, &detail, identity_label.as_deref())?;
                    return Ok(true);
                }
                Ok(resp) => {
                    let body = if resp.ok { resp.data } else { resp.error };
                    let evidence =
                        EvidenceRecord::new(job_id, step.index, &step.tool, step.expect.clone(), resp.ok, &body, resp.duration_ms);
                    let ok = evidence.ok;
                    kernel.finish_step(journal, &step.id, evidence)?;
                    kernel.checkpoint(journal, &format!("step-{}", step.index))?;
                    if !ok {
                        let reason = format!("tool_failed: {}#{}", step.tool, step.index);
                        self.fail_with_verdict(kernel, journal, false, &reason)?;
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    fn block_step(
        &self,
        kernel: &mut Kernel,
        journal: &mut SessionJournal,
        job_id: &str,
        step: &StepState,
        reason: &str,
        identity_label: Option<&str>,
    ) -> Result<(), RuntimeError> {
        kernel.block_step(journal, &step.id, reason)?;
        let record = LedgerRecord::blocked(job_id, &step.tool, step.index, reason, identity_label);
        kernel.record_ledger(journal, record)?;
        kernel.checkpoint(journal, "blocked")?;
        kernel.fail(journal, &format!("blocked: {reason}"))?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn block_named_step(
        &self,
        kernel: &mut Kernel,
        journal: &mut SessionJournal,
        job_id: &str,
        step: &StepState,
        class: &str,
        detail: &str,
        identity_label: Option<&str>,
    ) -> Result<(), RuntimeError> {
        let reason = format!("{class}: {detail}");
        kernel.block_step(journal, &step.id, &reason)?;
        let record = LedgerRecord::blocked(job_id, &step.tool, step.index, &reason, identity_label);
        kernel.record_ledger(journal, record)?;
        kernel.checkpoint(journal, "approval_failed")?;
        kernel.fail(journal, &format!("approval_failed: {class}"))?;
        Ok(())
    }
}

fn round_signature(calls: &[Call], kernel: &Kernel, step_ids: &[String]) -> String {
    let indices: HashSet<u32> = step_ids.iter().filter_map(|id| kernel.state().step(id).ok().map(|s| s.index)).collect();
    let mut evidence: Vec<&EvidenceRecord> = kernel.state().evidence.values().filter(|e| indices.contains(&e.call_index)).collect();
    evidence.sort_by_key(|e| e.call_index);
    let ev: Vec<serde_json::Value> = evidence
        .iter()
        .map(|e| {
            serde_json::json!({
                "tool": e.tool, "ok": e.ok, "data": e.data,
            })
        })
        .collect();
    serde_json::to_string(&serde_json::json!({ "calls": calls, "evidence": ev })).unwrap_or_default()
}
