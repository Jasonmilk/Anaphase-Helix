//! Prompt strings and response interpretation for the narrow foundation
//! slice. No hidden model logic: plans use the existing structured contract,
//! final answers must be natural language.

use crate::adapters::MemoryNode;
use crate::contract::{contains_tool_request, parse_reasoning_output, Call};
use crate::evidence::EvidenceRecord;

const MAX_NODES: usize = 8;
const NODE_CHARS: usize = 400;
const MAX_EVIDENCE: usize = 8;
const EVIDENCE_CHARS: usize = 800;

#[derive(Debug, Clone, PartialEq)]
pub enum PlanDecision {
    Execute(Vec<Call>),
    Answer(String),
}

fn history_block(history: Option<&str>) -> String {
    match history.map(str::trim).filter(|s| !s.is_empty()) {
        Some(h) => format!("\n\n{h}"),
        None => String::new(),
    }
}

fn memory_block(nodes: &[MemoryNode]) -> String {
    if nodes.is_empty() {
        return "(no memory nodes available)".to_string();
    }
    nodes.iter().take(MAX_NODES).map(|n| {
        let content: String = n.content.chars().take(NODE_CHARS).collect();
        format!("- [{}] {}", n.id, content)
    }).collect::<Vec<_>>().join("\n")
}

pub fn plan_prompt_with_history(input: &str, nodes: &[MemoryNode], history: Option<&str>) -> String {
    format!(
        "Task:\n{input}{}\n\nMemory (read-only context from Helix-Mind):\n{}\n\n\
         Respond with either a single JSON object {{\"calls\":[{{\"tool\":\"<name>\",\"args\":{{}},\"expect\":\"ok\"}}]}} \
         when a tool is required, or a plain natural-language answer when no tool is needed. \
         Do not mix prose and a plan.",
        history_block(history),
        memory_block(nodes)
    )
}

pub fn plan_prompt(input: &str, nodes: &[MemoryNode]) -> String {
    plan_prompt_with_history(input, nodes, None)
}

pub fn final_prompt_with_history(input: &str, nodes: &[MemoryNode], evidence: &[EvidenceRecord], history: Option<&str>) -> String {
    let facts = if evidence.is_empty() {
        "(no tool evidence)".to_string()
    } else {
        evidence.iter().take(MAX_EVIDENCE).map(|e| {
            let body: String = e.data.chars().take(EVIDENCE_CHARS).collect();
            format!("- {} ok={} expect={} data={}", e.tool, e.ok, e.expect.as_str(), body)
        }).collect::<Vec<_>>().join("\n")
    };
    format!(
        "Task:\n{input}{}\n\nMemory:\n{}\n\nTool evidence:\n{facts}\n\n\
         Write the final natural-language answer for the user using only the facts above. \
         Do not call tools and do not output a JSON plan.",
        history_block(history),
        memory_block(nodes)
    )
}

pub fn final_prompt(input: &str, nodes: &[MemoryNode], evidence: &[EvidenceRecord]) -> String {
    final_prompt_with_history(input, nodes, evidence, None)
}

pub fn continue_prompt_with_history(input: &str, nodes: &[MemoryNode], evidence: &[EvidenceRecord], history: Option<&str>) -> String {
    let facts = if evidence.is_empty() {
        "(no tool evidence)".to_string()
    } else {
        evidence.iter().take(MAX_EVIDENCE).map(|e| {
            let body: String = e.data.chars().take(EVIDENCE_CHARS).collect();
            format!("- {} ok={} expect={} data={}", e.tool, e.ok, e.expect.as_str(), body)
        }).collect::<Vec<_>>().join("\n")
    };
    format!(
        "Task:\n{input}{}\n\nMemory:\n{}\n\nTool evidence:\n{facts}\n\n\
         Either write the final natural-language answer if the task is complete, or respond with one \
         JSON object {{\"calls\":[{{\"tool\":\"<name>\",\"args\":{{}},\"expect\":\"ok\"}}]}} if another tool \
         round is required. Do not mix prose and a plan.",
        history_block(history),
        memory_block(nodes)
    )
}

/// Structured plan or plain answer; malformed plan-shaped output is an error.
pub fn interpret_plan(raw: &str) -> Result<PlanDecision, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty_reasoning_output".to_string());
    }
    match parse_reasoning_output(trimmed) {
        Ok(signal) if !signal.calls.is_empty() => Ok(PlanDecision::Execute(signal.calls)),
        Ok(signal) if signal.impasse => Err("reasoning_impasse: model reported impasse".to_string()),
        Ok(_) => Err("reasoning_no_plan: structured output contained no calls".to_string()),
        Err(e) => {
            if contains_tool_request(trimmed) {
                Err(format!("invalid_plan: {e}"))
            } else {
                Ok(PlanDecision::Answer(trimmed.to_string()))
            }
        }
    }
}

/// Final answer must be non-empty natural language, never a plan.
pub fn interpret_final(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty_final_answer".to_string());
    }
    if contains_tool_request(trimmed) {
        return Err("final_answer_contains_tool_plan".to_string());
    }
    if parse_reasoning_output(trimmed).is_ok() {
        return Err("final_answer_is_structured_json_not_natural_language".to_string());
    }
    Ok(trimmed.to_string())
}