//! Checkpoint: two models take turns in one session. The Supervisor plans,
//! checks and accepts; the Operator does the work between the checks. Chosen in
//! `/orchestration`. The code that switches them is `run.rs`, a part of the
//! tool loop.
pub mod config;
pub(crate) mod evidence;
pub mod task;
pub mod tools;

pub use config::{CheckpointConfig, RoleModel};
pub use task::{Task, TaskStatus, Verdict};
