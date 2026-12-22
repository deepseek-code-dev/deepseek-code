use super::{hash, invalid, safe_component, Result};
use serde::Serialize;
use std::path::Path;

/// Project IDs come only from trusted host records, never from workspace files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MemoryScope {
    key: String,
    // Only private scopes need an owner identity in addition to their storage key.
    #[serde(skip_serializing_if = "Option::is_none")]
    identity: Option<Vec<u8>>,
}

impl MemoryScope {
    pub(crate) fn project(id: &str) -> Result<Self> {
        safe_component(id)?;
        // Reserve the private-owner namespace, including on case-insensitive disks.
        if id.contains('.') || id.starts_with("v1-") || id.bytes().any(|b| b.is_ascii_uppercase()) {
            return Err(invalid("invalid project memory ID"));
        }
        Ok(Self {
            key: id.to_owned(),
            identity: None,
        })
    }

    /// Pass the persistent private workspace owner (parent for owned children).
    pub fn private(owner: &str) -> Result<Self> {
        if owner.is_empty()
            || owner.len() > 128
            || !owner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        {
            return Err(invalid("invalid private workspace owner"));
        }
        let mut identity = b"private-v1\0".to_vec();
        identity.extend_from_slice(&(owner.len() as u64).to_be_bytes());
        identity.extend_from_slice(owner.as_bytes());
        Ok(Self {
            key: format!("v1-{}", hash(&identity)),
            identity: Some(identity),
        })
    }

    pub fn is_private(&self) -> bool {
        self.identity.is_some()
    }

    pub fn key(&self) -> &str {
        &self.key
    }
}

pub(super) fn reject_network(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        let text = path.as_os_str().to_string_lossy();
        if text.starts_with(r"\\?\UNC\") || (text.starts_with(r"\\") && !text.starts_with(r"\\?\"))
        {
            return Err(invalid("network memory/project roots are unsupported"));
        }
    }
    let _ = path;
    Ok(())
}
