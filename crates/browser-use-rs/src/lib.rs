//! Native Browser for DeepSeek Code.
//!
//! ```text
//! model code ─▶ QuickJS (restricted prelude) ─▶ Rust operations ─▶ CDP ─▶ Chrome
//! ```
//!
//! No Node.js, Java, Python, dsb or MCP browser service takes part. The CDP
//! driver lives in `deepseek-code-browser-cdp`; this crate adds the script
//! realm and the ownership of a session's page.

#[cfg(unix)]
pub mod managed;
pub mod script;
pub mod session;

pub use browser_cdp::*;
pub use deepseek_code_toolscript::Cancellation;
