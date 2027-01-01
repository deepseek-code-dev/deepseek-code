//! Use the provider transports, never the normal agent prompt, memory or executor.
use deepseek_code_core::{
    native_engine::{
        anthropic_client::{AnthropicClient, AnthropicContent, AnthropicMessage},
        openai_client::{OpenAIClient, OpenAIContent, OpenAIMessage},
        provider_manager::{ApiFormat, ResolvedProvider},
        provider_runtime::{self, ProviderStream},
    },
    performance,
    streaming::sse_parser::consume_sse_payloads,
};
use deepseek_code_im::agent_port::{AgentTurnEvent, CallMessage, CallRequest};
use futures::{stream::BoxStream, StreamExt};
use serde_json::Value;

fn configure(provider: &mut ResolvedProvider, requested: Option<&str>) -> u32 {
    let policy = provider.effort_policy();
    let effort = match requested {
        Some(level) => policy.resolve(Some(level)),
        None => provider_runtime::auxiliary_effort(provider)
            .unwrap_or_else(|| policy.resolve(Some("off"))),
    };
    provider.model.effort = effort.map(str::to_owned);
    // Leave room for hidden tokens even on proxies that ignore `none`.
    // The speech path independently bounds the visible answer.
    let budget = match effort {
        Some("medium") => 6144,
        Some("high") => 11264,
        Some("xhigh") => 17408,
        Some("max") => 32768,
        _ if !policy.enabled() => 1024,
        _ => 4096,
    };
    budget.min(
        provider
            .model
            .max_tokens
            .filter(|&n| n > 0)
            .unwrap_or(budget),
    )
}

fn role(assistant: bool) -> String {
    if assistant { "assistant" } else { "user" }.into()
}

async fn open(
    provider: &ResolvedProvider,
    system: &str,
    history: Vec<CallMessage>,
    budget: u32,
) -> anyhow::Result<ProviderStream> {
    if provider.provider.builtin_id.is_none()
        && matches!(provider.provider.api_format, ApiFormat::Anthropic)
    {
        let messages = history
            .into_iter()
            .map(|m| AnthropicMessage {
                role: role(m.assistant),
                content: AnthropicContent::Text(m.text),
            })
            .collect();
        AnthropicClient::new()
            .send_message_stream(provider, messages, Some(system), vec![], budget)
            .await
    } else {
        let messages = history
            .into_iter()
            .map(|m| OpenAIMessage {
                role: role(m.assistant),
                content: OpenAIContent::Text(m.text),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                provider_content: None,
            })
            .collect();
        OpenAIClient::new()
            .send_message_stream(provider, messages, Some(system), vec![], budget)
            .await
    }
}

// Some compatible providers embed thinking in content, with tags split across
// chunks. Never release an incomplete tag or an unterminated thinking block.
#[derive(Default)]
struct Visible {
    tag: String,
    depth: usize,
}

impl Visible {
    fn push(&mut self, text: &str) -> String {
        let mut out = String::new();
        for c in text.chars() {
            if c == '<' || !self.tag.is_empty() {
                if self.tag.len() < 128 {
                    self.tag.push(c.to_ascii_lowercase());
                }
                if c == '>' {
                    let tag = self
                        .tag
                        .trim_matches(['<', '>'])
                        .split_whitespace()
                        .next()
                        .unwrap_or("");
                    if matches!(
                        tag.trim_start_matches('/'),
                        "think" | "thinking" | "reasoning" | "analysis"
                    ) {
                        if tag.starts_with('/') {
                            self.depth = self.depth.saturating_sub(1);
                        } else {
                            self.depth += 1;
                        }
                    }
                    self.tag.clear();
                }
            } else if self.depth == 0 {
                out.push(c);
            }
        }
        out
    }
}

fn transport_error(e: &anyhow::Error) -> String {
    // No provider body, model content, headers, request URLs or raw error chains.
    let class = performance::classify(e);
    if let Some(http) = e.downcast_ref::<performance::ApiError>() {
        return format!("HTTP {} ({class:?})", http.status);
    }
    if let Some(http) = e.downcast_ref::<reqwest::Error>() {
        if http.is_timeout() {
            return "request timeout".into();
        }
        if http.is_connect() {
            return "connection failed".into();
        }
        if http.is_body() || http.is_decode() {
            return "response body interrupted".into();
        }
    }
    format!("provider transport ({class:?})")
}

fn events(mut stream: ProviderStream) -> BoxStream<'static, Result<Value, String>> {
    Box::pin(async_stream::try_stream! {
        let mut buffer = String::new();
        let mut finished = false;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| transport_error(&e))?;
            if buffer.len() + chunk.len() > 1024 * 1024 { Err("oversized stream event")?; }
            buffer.push_str(&chunk);
            let batch = consume_sse_payloads(&buffer);
            buffer = batch.remainder;
            for payload in batch.payloads {
                if payload == "[DONE]" { return; }
                let event: Value = serde_json::from_str(&payload).map_err(|_| "invalid stream JSON")?;
                if !event["error"].is_null() || event["type"] == "error" { Err("provider error event")?; }
                if event["choices"][0]["finish_reason"] == "length" || event["delta"]["stop_reason"] == "max_tokens" {
                    Err("output token limit reached")?;
                }
                finished |= !event["choices"][0]["finish_reason"].is_null() || event["type"] == "message_stop";
                yield event;
            }
        }
        if !finished { Err("stream closed before completion")?; }
    })
}

fn failure(cause: &str) -> AgentTurnEvent {
    eprintln!("[phone] model: {cause}");
    AgentTurnEvent::TurnFailed {
        error: cause.into(),
    }
}

pub fn turn(
    mut provider: ResolvedProvider,
    request: CallRequest,
) -> BoxStream<'static, AgentTurnEvent> {
    let budget = configure(&mut provider, request.effort.as_deref());
    Box::pin(async_stream::stream! {
        let stream = match open(&provider, &request.system, request.history, budget).await {
            Ok(stream) => stream,
            Err(e) => { yield failure(&transport_error(&e)); return; }
        };
        let mut events = events(stream);
        let mut visible = Visible::default();
        let mut spoken = false;
        while let Some(event) = events.next().await {
            let event = match event {
                Ok(value) => value,
                Err(cause) => { yield failure(&cause); return; }
            };
            let text = if event["delta"]["type"] == "text_delta" {
                &event["delta"]["text"]
            } else {
                &event["choices"][0]["delta"]["content"]
            };
            if let Some(s) = text.as_str() {
                let delta = visible.push(s);
                if !delta.is_empty() && (spoken || !delta.trim().is_empty()) {
                    spoken = true;
                    yield AgentTurnEvent::TextDelta(delta);
                }
            }
        }
        if !spoken { yield failure("no visible response"); }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepseek_code_core::native_engine::provider_manager::Provider;
    use serde_json::json;

    #[test]
    fn line_effort_respects_the_provider_floor_and_output_cap() {
        let provider: Provider = serde_json::from_value(json!({
            "id":"fixture","name":"fixture","enabled":true,"api_format":"openai",
            "api_key":"","base_url":"http://127.0.0.1",
            "models":[{"id":"m","name":"m","enabled":true,"supports_web_search":false,
                "thinkingLevelMap":{"low":"low","high":"high"}}]
        }))
        .unwrap();
        let mut p = ResolvedProvider {
            model: provider.models[0].clone(),
            provider,
        };
        assert_eq!(configure(&mut p, None), 4096);
        assert_eq!(p.model.effort.as_deref(), Some("low"));
        p.model.max_tokens = Some(8192);
        assert_eq!(configure(&mut p, Some("max")), 8192);
        assert_eq!(p.model.effort.as_deref(), Some("high"));
        p.model.reasoning = Some(false);
        assert_eq!(configure(&mut p, None), 1024);
        assert!(p.model.effort.is_none());
    }

    #[test]
    fn suppress_split_thinking_tags() {
        let mut v = Visible::default();
        assert_eq!(v.push("<th"), "");
        assert_eq!(v.push("ink>Private! </thi"), "");
        assert_eq!(v.push("nk>Visible.<analysis>Private"), "Visible.");
    }

    #[tokio::test]
    async fn stream_failure_is_not_an_answer_or_a_raw_log_message() {
        let source = futures::stream::iter([
            Ok("data: {\"choices\":[]}\n\n".to_owned()),
            Err(anyhow::anyhow!("do not log this")),
        ]);
        let mut events = events(Box::pin(source));
        assert!(events.next().await.unwrap().is_ok());
        let cause = events.next().await.unwrap().unwrap_err();
        assert!(!cause.contains("do not log"));
        assert!(cause.contains("transport"));
    }
}
