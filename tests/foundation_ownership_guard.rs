//! Ownership guard: the kernel must stay deterministic and free of adapters,
//! network, LLM and UI dependencies; the runtime must not open a second event
//! store or write the session journal behind the kernel's back.

use std::fs;

fn source(rel: &str) -> String {
    fs::read_to_string(format!("{}/{}", env!("CARGO_MANIFEST_DIR"), rel))
        .unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

fn assert_absent(text: &str, rel: &str, needles: &[&str]) {
    for needle in needles {
        assert!(
            !text.contains(needle),
            "{rel} must not contain forbidden dependency token `{needle}`"
        );
    }
}

#[test]
fn kernel_has_no_adapter_network_llm_or_ui_dependencies() {
    let files = [
        ("src/kernel/mod.rs", source("src/kernel/mod.rs")),
        ("src/kernel/state.rs", source("src/kernel/state.rs")),
        ("src/kernel/journal.rs", source("src/kernel/journal.rs")),
        ("src/kernel/engine.rs", source("src/kernel/engine.rs")),
    ];
    let forbidden = [
        "crate::adapters",
        "crate::run_cycle",
        "crate::pipeline",
        "helix_mind_api",
        "tentacle_api",
        "use tonic",
        "tonic::",
        "use reqwest",
        "reqwest::",
        "use axum",
        "axum::",
        "use tokio",
        "tokio::",
        "async_trait",
        "OpenOptions",
        "std::fs::write",
    ];
    for (rel, text) in &files {
        assert_absent(text, rel, &forbidden);
    }
    // Kernel persistence is the existing session stream, not a new file.
    let journal = &files[2].1;
    assert!(journal.contains("SessionEventStream"), "kernel journal must reuse SessionEventStream");
    assert!(journal.contains("read_period"), "kernel replay must reuse read_period");
    assert!(!journal.contains("File::create"), "kernel must not create a parallel file store");
}

#[test]
fn runtime_uses_contract_ports_and_never_writes_events_directly() {
    let files = [
        ("src/runtime/mod.rs", source("src/runtime/mod.rs")),
        ("src/runtime/action.rs", source("src/runtime/action.rs")),
        ("src/runtime/prompt.rs", source("src/runtime/prompt.rs")),
    ];
    let forbidden_fs = [
        "SessionEventStream",
        "read_period",
        "OpenOptions",
        "File::create",
        "std::fs::write",
        "std::fs::File",
    ];
    for (rel, text) in &files {
        assert_absent(text, rel, &forbidden_fs);
    }
    let runtime = &files[0].1;
    assert!(runtime.contains("MemoryAdapter"), "runtime memory must go through MemoryAdapter");
    assert!(runtime.contains("ReasoningAdapter"), "runtime reasoning must go through ReasoningAdapter");
    assert!(runtime.contains("ActionPort"), "runtime action must go through ActionPort");
    assert!(runtime.contains("SessionJournal"), "runtime persistence must go through kernel journal");

    let action = &files[1].1;
    assert!(action.contains("GrpcTentacleAdapter"), "action port must use Tentacle adapter");
    assert!(
        action.contains("execute_tool_classified"),
        "action must carry trace/identity/bloom through the classified Tentacle call"
    );
}

#[test]
fn cli_wires_real_adapters_and_marks_them_as_external() {
    let cli = source("src/bin/foundation_run.rs");
    for required in ["GrpcMindAdapter", "HttpReasoningAdapter", "GrpcTentacleAdapter", "TentacleAction", "FoundationRuntime"] {
        assert!(cli.contains(required), "foundation_run must wire {required}");
    }
}