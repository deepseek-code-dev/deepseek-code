//! Consolidated integration tests.
//!
//! CLI tool surfaces and standalone command regressions.

mod applet;
mod apply_patch_tool;
mod batch;
mod github_tool;
mod handoff;
mod im_login;
mod initial_user_message;
mod magic_docs;
mod memory_compaction;
mod memory_files;
mod model_tips;
mod no_subprocess;
mod node_tool;
mod output_errors;
mod peripheral;
mod persistent_mode;
mod shell_commands;
mod skills;
mod final_reply;
mod standalone;
mod turn_reminder_replay;
mod watch;

#[path = "../../../runtime/tests/support/executable.rs"]
mod test_executable;
