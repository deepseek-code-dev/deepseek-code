//! Checkpoint: the session is a Supervisor that plans, checks and accepts, and
//! one Operator child session does the work between the checks. Chosen in
//! `/orchestration`. The code that runs the Operator is `run.rs`, a part of the
//! tool loop.
pub mod config;
pub(crate) mod evidence;
pub mod task;
pub mod tools;

pub use config::{CheckpointConfig, RoleModel};
pub use task::{Task, TaskStatus, Verdict};
