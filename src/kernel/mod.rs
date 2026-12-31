//! Helix Kernel foundation — deterministic work state, fold, checkpoints,
//! clock/wakeup and replay. No LLM, no network, no UI and no adapter
//! dependencies belong here; the journal is the existing session event stream.

mod engine;
mod journal;
mod state;

pub use engine::Kernel;
pub use journal::{event_kinds, SessionJournal, StoredKernelEvent};
pub use state::{
    Checkpoint, IdentityObservation, JobState, JobStatus, KernelError, KernelEvent, MemoryObservation, PendingApprovalState,
    RouteObservation, StepState, StepStatus, Wakeup, WakeupStatus, KERNEL_SCHEMA,
};
