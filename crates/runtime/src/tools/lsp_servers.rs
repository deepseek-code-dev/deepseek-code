//! Bind discovery and installation to the current account's resource directory.
use anyhow::Result;
use deepseek_code_tool_lsp::servers;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub use deepseek_code_tool_lsp::servers::*;

pub fn install_dir() -> Result<PathBuf> {
    Ok(
        crate::data_layout::DataLayout::from_root(&crate::runtime::resolve_default_data_dir()?)
            .lsp(),
    )
}

pub fn locate(language: &Language, workspace: &Path) -> Option<Launch> {
    INSTALL_DIR.sync_scope(install_dir().ok(), || servers::locate(language, workspace))
}

pub fn initialization_options(language: &Language) -> Option<Value> {
    INSTALL_DIR.sync_scope(install_dir().ok(), || {
        servers::initialization_options(language)
    })
}

pub fn resolve_command(command: &str, workspace: &Path) -> Option<Launch> {
    INSTALL_DIR.sync_scope(install_dir().ok(), || {
        servers::resolve_command(command, workspace)
    })
}

pub fn project_summary(workspace: &Path, configured: &[Value]) -> Option<String> {
    INSTALL_DIR.sync_scope(install_dir().ok(), || {
        servers::project_summary(workspace, configured)
    })
}

pub fn status(workspace: &Path) -> Vec<Value> {
    INSTALL_DIR.sync_scope(install_dir().ok(), || servers::status(workspace))
}

pub async fn health(workspace: &Path) -> Vec<Value> {
    INSTALL_DIR
        .scope(install_dir().ok(), servers::health(workspace))
        .await
}

pub async fn install(language: &Language, progress: &(dyn Fn(&str) + Sync)) -> Result<Launch> {
    INSTALL_DIR
        .scope(Some(install_dir()?), servers::install(language, progress))
        .await
}
