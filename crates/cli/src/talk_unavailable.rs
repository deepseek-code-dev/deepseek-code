//! `/voice` in a build without the `devices` feature.
use crate::session::Session;
use anyhow::Result;
use deepseek_code_core::runtime::RuntimePaths;

pub struct Guard;

pub fn is_on() -> bool {
    false
}
pub fn text(_: &str) {}
pub fn event(_: &serde_json::Value) {}
pub fn interrupt() {}
pub async fn heard() {
    std::future::pending().await
}
pub fn follow(_: &Session) -> Result<()> {
    Ok(())
}
pub fn stop() -> &'static str {
    "Voice is not available in this build."
}
pub async fn command(
    _: &str,
    _: &RuntimePaths,
    _: &Session,
    _: std::sync::mpsc::Sender<String>,
) -> Result<String> {
    Ok(stop().into())
}
