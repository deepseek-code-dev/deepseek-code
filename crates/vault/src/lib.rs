//! Local credential storage. Callers can inspect metadata and request a scoped
//! operation, but cannot export a credential or supply a program to run.
mod storage;
#[cfg(test)]
mod tests;
mod transport;

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fmt, str::FromStr};
pub use storage::{State, Vault};
pub use zeroize::Zeroizing;

macro_rules! choices {
    ($ty:ident, $default:ident $(, $other:ident)*) => {
        #[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $ty { #[default] $default, $($other),* }

        impl $ty {
            pub const ALL: &'static [Self] = &[Self::$default, $(Self::$other),*];
        }

        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self {
                    Self::$default => f.write_str(stringify!($default)),
                    $(Self::$other => f.write_str(stringify!($other)),)*
                }
            }
        }

        impl FromStr for $ty {
            type Err = anyhow::Error;
            fn from_str(s: &str) -> Result<Self> {
                let normalized = s.replace(['_', '-'], "");
                Self::ALL.iter().copied().find(|v| v.to_string().eq_ignore_ascii_case(&normalized))
                    .ok_or_else(|| anyhow::anyhow!(concat!("Invalid Vault ", stringify!($ty))))
            }
        }
    };
}

choices!(Kind, Bearer, Basic, ApiKey, OAuth, SshKey, Database);
choices!(Policy, Auto, Ask, Deny);

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub description: String,
    pub kind: Kind,
    pub target: String,
    pub operations: Vec<String>,
    pub policy: Policy,
    pub expires_at: Option<i64>,
}

struct Secret {
    username: Zeroizing<String>,
    value: Zeroizing<String>,
}

pub enum Action {
    Request {
        method: String,
        url: String,
        body: Option<Value>,
    },
    Exec {
        operation: String,
        project: Option<String>,
    },
}

impl Action {
    pub fn operation(&self) -> &str {
        match self {
            Self::Request { method, .. } => method,
            Self::Exec { operation, .. } => operation,
        }
    }
}

fn authorize(entry: &Entry, action: &Action) -> Result<()> {
    ensure!(entry.policy != Policy::Deny, "Credential disabled");
    ensure!(
        entry.expires_at.is_none_or(|t| t > storage::now()),
        "Credential expired"
    );
    transport::authorize(entry, action)
}

/// Single-use, immutable request. Reopening the record after a prompt catches
/// revocation, replacement, expiry or a local lock while approval was pending.
pub struct Permit {
    vault: Vault,
    entry: Entry,
    revision: Vec<u8>,
    action: Action,
}

impl Permit {
    pub fn needs_approval(&self) -> bool {
        self.entry.policy == Policy::Ask
    }

    pub fn target(&self) -> &str {
        &self.entry.target
    }

    pub fn deny(self) -> Result<()> {
        self.vault
            .record(&self.entry.name, self.action.operation(), "denied")
    }

    pub async fn execute(self, approved: bool) -> Result<Value> {
        if self.needs_approval() && !approved {
            self.deny()?;
            anyhow::bail!("Credential needs one-time approval");
        }
        let secret = self.vault.recheck(&self)?;
        let result = transport::execute(&self.entry, &self.action, &secret).await;
        drop(secret);
        let status = if result.is_ok() {
            "completed"
        } else {
            "failed"
        };
        self.vault
            .record(&self.entry.name, self.action.operation(), status)
            .map_err(|_| {
                anyhow::anyhow!(
                    "Vault operation attempted; audit failed. Verify the outcome before retrying."
                )
            })?;
        result
    }
}
