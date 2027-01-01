pub mod agui;
pub mod irreversible;
pub mod adapters;
pub mod judge;
pub mod run_cycle;
pub mod context_budget;
pub mod model_preference;
pub mod model_routing;
pub mod route_binding;
pub mod ci144;
pub mod states;
pub mod reflex;
#[cfg(test)]
mod reflex_tests;
pub mod config;
pub mod hitl;
pub mod lifecycle;
pub mod task_dag;
pub mod capability;
pub mod gate;
pub mod gloves;
pub mod events;
pub mod trace;
pub mod session_events;
pub mod health;
pub mod governance;
pub mod shutdown;
#[cfg(test)]
mod governance_tests;
pub mod bind;
pub mod http_auth;
pub mod contract;
pub mod evidence;
pub mod kernel;
pub mod runtime;
pub mod criteria;
pub mod ledger;
pub mod pipeline;
pub mod rails;
pub mod security;
pub mod foundation_entry;
pub mod identity_prompt;

// Include gRPC auto-generated Helix-Mind API
pub mod helix_mind_api {
    tonic::include_proto!("helix_mind");
}

pub mod tentacle_api {
    tonic::include_proto!("tentacle.v1");
}
