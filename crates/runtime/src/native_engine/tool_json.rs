pub(super) use deepseek_code_provider_client::events::tool_json::{
    normalize, ExcessWhitespace, Guard, ERROR,
};

pub(super) const RESUME: &str = "Tool generation stopped due to excessive whitespace outside JSON strings. No tools from that response ran. Reissue the needed calls from the beginning using compact JSON, preserving string contents. Do not repeat delivered text.";
