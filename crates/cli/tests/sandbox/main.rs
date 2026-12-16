//! Consolidated integration tests.
//!
//! Sandbox network regression. It sets DCL_SANDBOX_BRIDGE process-wide, so it stays in its own binary.

mod sandbox_network;
#[cfg(target_os = "linux")]
mod node;

fn init_bridge() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        deepseek_code_core::config::OrchestrationConfig::init_global().unwrap();
        std::env::set_var("DCL_SANDBOX_BRIDGE", env!("CARGO_BIN_EXE_dcl"));
    });
}
