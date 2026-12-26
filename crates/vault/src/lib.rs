//! Local encrypted credential storage. Lists expose field names, never values.
mod auto;
mod commands;
mod references;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod shared;
mod storage;
#[cfg(test)]
mod tests;

pub use auto::{is_desktop, set_desktop};
pub use commands::{command, env_file, run};
pub use references::References;
use serde::{Deserialize, Serialize};
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use shared::agent::run_agent_from_args;
pub use storage::{generate_password, State, Vault};
pub use zeroize::Zeroizing;

/// Why a new field was refused. It holds no name or value.
pub const FIELD_TAKEN: &str = "This Vault entry already has that field, or is disabled or expired. Fields are never overwritten; change it in /vault.";

pub type Fields = std::collections::BTreeMap<String, Zeroizing<String>>;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub description: String,
    pub fields: Vec<String>,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    pub expires_at: Option<i64>,
}

fn enabled_by_default() -> bool {
    true
}

impl Default for Entry {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            fields: Vec::new(),
            enabled: enabled_by_default(),
            expires_at: None,
        }
    }
}

pub fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
