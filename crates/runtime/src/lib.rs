//! Frontend-independent engine shared by the terminal and desktop applications.

// Desktop-only modules are compiled out for the CLI build. The feature is on by
// default so the Desktop frontend and `cargo test -p deepseek-code-runtime` keep
// the full API.
pub mod tools;
pub use deepseek_code_toolscript as toolscript;
#[cfg(feature = "desktop")]
pub mod research;
pub mod prompt;
pub mod session_files;
pub mod mcp;
pub use deepseek_code_foundation::streaming;
#[cfg(feature = "desktop")]
pub mod task;
// The standalone watch host shares the five-field parser, not Desktop's executor.
#[cfg(not(feature = "desktop"))]
pub(crate) mod task {
    pub mod cron;
}
pub mod skills;
pub mod git;
#[cfg(feature = "desktop")]
pub mod github;
pub mod config;
pub mod modes;
pub use deepseek_code_foundation::data_layout;
pub use deepseek_code_foundation::fs;
pub mod terminal;
pub use deepseek_code_computer_use as computer_use;
pub use deepseek_code_computer_control as computer_control;
pub mod foreground;
pub mod executable;
pub mod hidden_window;
#[cfg(feature = "desktop")]
pub mod process;
#[cfg(feature = "desktop")]
pub mod watcher;
#[cfg(feature = "desktop")]
pub mod clipboard;
#[cfg(feature = "desktop")]
pub mod notification;
pub use deepseek_code_foundation::logger;
pub mod worktree;
pub mod cli_commands;
#[cfg(feature = "desktop")]
pub mod ide;
#[cfg(feature = "desktop")]
pub mod analytics;
#[cfg(feature = "desktop")]
pub mod slash_commands;
pub mod subprocess;
pub use deepseek_code_foundation::cost_tracker;
pub mod native_engine;
pub mod ocr;
#[cfg(feature = "desktop")]
pub mod upload;
pub mod project_instructions;
pub mod remote_project;
#[cfg(feature = "desktop")]
pub mod ask_user;
#[cfg(feature = "desktop")]
pub mod document;
#[cfg(feature = "desktop")]
pub mod sandbox;
#[cfg(feature = "desktop")]
pub mod multiagent;
pub mod orchestration;
/// The Desktop multi-agent workflow.
#[cfg(feature = "desktop")]
pub mod workflow;
pub mod db;
pub mod permissions;
pub mod memory;
pub mod experience;
mod project_records;
pub mod project_knowledge;
#[cfg(feature = "desktop")]
pub mod scheduler;
pub use deepseek_code_foundation::diff;
#[cfg(feature = "desktop")]
pub mod im_integration;
pub use deepseek_code_foundation::cache;
pub mod prefetch;
pub mod metrics;
#[cfg(feature = "desktop")]
pub mod agent_bus;
#[cfg(feature = "desktop")]
pub mod preview_engine;
#[cfg(feature = "desktop")]
pub mod app_studio;
#[cfg(feature = "desktop")]
pub mod knowledge;
pub mod runtime;
pub mod media;
pub mod services;

pub mod super_agent;

pub mod learning;
pub mod large_paste;
pub mod performance;
pub use deepseek_code_foundation::structured_output;

pub use deepseek_code_foundation::request_usage;

#[cfg(feature = "desktop")]
pub mod engine;

#[cfg(feature = "desktop")]
pub mod project;

#[cfg(test)]
#[path = "../tests/support/test_env.rs"]
mod test_env;
#[cfg(test)]
#[path = "../tests/support/executable.rs"]
mod test_executable;
#[cfg(all(test, unix))]
mod test_permissions;
