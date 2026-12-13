use crate::services::shell_settings::{document, save_document};
use anyhow::{ensure, Result};
use std::path::Path;

pub const CHOICES: &[&str] = &["auto", "http"];
const KEY: &str = "responsesTransport";

pub fn load(root: &Path) -> Result<&'static str> {
    Ok(if document(root)?[KEY] == "http" {
        "http"
    } else {
        "auto"
    })
}

pub fn set(root: &Path, value: &str) -> Result<()> {
    ensure!(
        CHOICES.contains(&value),
        "Usage: /config responses-transport [auto|http]"
    );
    let mut settings = document(root)?;
    settings[KEY] = value.into();
    save_document(root, &settings)
}

pub(crate) fn force_http(root: Option<&Path>) -> bool {
    match std::env::var("DEEPSEEK_CODE_RESPONSES_TRANSPORT")
        .unwrap_or_default()
        .trim()
    {
        "http" => true,
        "auto" => false,
        _ => root.is_some_and(|path| matches!(load(path), Ok("http"))),
    }
}
