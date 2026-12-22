//! Consolidated integration tests.
//!
//! SDK, export, compaction stream and task catalog regressions.

mod bundled_resources;
mod compaction_summary_stream;
mod migration;
mod plugin_import;
mod scheduled;
mod sdk;
mod session_export;
mod tasks_catalog;
mod tasks_import;

#[cfg(target_os = "linux")]
#[path = "../../../runtime/tests/support/executable.rs"]
mod test_executable;
#[cfg(target_os = "linux")]
#[path = "../support/replaced_executable.rs"]
mod replaced_executable;
