//! Environment overrides belong to individual subprocesses, not the test runner.

#[cfg(unix)]
mod executable_fixtures;
mod node_tool;
mod python_tool;
#[path = "../support/test_env.rs"]
mod test_env;
#[cfg(unix)]
#[path = "../support/executable.rs"]
mod test_executable;
mod worker_environment;

fn isolated_data_dir() -> Option<std::path::PathBuf> {
    test_env::temp_dir(deepseek_code_core::runtime::DATA_DIR_ENV)
}
