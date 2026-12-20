use anaphase::run_cycle::AgentSnapshot;
use serde_json::json;

#[test]
fn projected_snapshot_carries_conversation_tail() {
    let snap = AgentSnapshot {
        mode: anaphase::config::Mode::Partner,
        state: anaphase::states::HelixState::Perception,
        episode: None,
        ledger: vec![],
        ecosystem: vec![],
        conversation: Some(json!({
            "entries": [{"seq": 1, "role": "driver", "text": "hello"}],
            "as_of_seq": 1,
            "has_more": false
        })),
        context_budget: None, conversation_root: None, model_preference: None, active_model: None,
    };
    let projected = anaphase::ci144::project_snapshot(&snap, 1700000000);
    let wire = serde_json::to_value(&projected).unwrap();
    assert_eq!(wire["conversation"]["as_of_seq"], 1);
    assert_eq!(wire["conversation"]["entries"][0]["text"], "hello");
}
