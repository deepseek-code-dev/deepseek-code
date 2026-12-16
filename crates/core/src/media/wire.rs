//! Expand only message content, immediately before transport. In particular,
//! never rewrite function arguments, assistant text, instructions or schemas.
use super::{
    delivery::{Part, Route},
    *,
};
use crate::native_engine::provider_manager::ModelConfig;
use futures::FutureExt;

impl Route {
    fn text(self, text: &str) -> Value {
        match self {
            Self::Gemini | Self::Other => json!({"text":text}),
            Self::Responses | Self::Codex => json!({"type":"input_text","text":text}),
            _ => json!({"type":"text","text":text}),
        }
    }
    pub(super) fn encode(self, part: Part) -> Value {
        let (mime, name, data) = match part {
            Part::Text(text) | Part::Notice(text) => return self.text(&text),
            Part::Data { mime, name, bytes } => (mime, name, STANDARD.encode(bytes)),
        };
        let url = || format!("data:{mime};base64,{data}");
        let format = if mime == "audio/mpeg" { "mp3" } else { "wav" };
        match self {
            Self::Gemini => json!({"inlineData":{"mimeType":mime,"data":data}}),
            Self::Anthropic => {
                json!({"type":if mime=="application/pdf"{"document"}else{"image"},"source":{"type":"base64","media_type":mime,"data":data}})
            }
            Self::Chat if mime == "application/pdf" => {
                json!({"type":"file","file":{"filename":name,"file_data":url()}})
            }
            Self::Chat if mime.starts_with("image/") => {
                json!({"type":"image_url","image_url":{"url":url()}})
            }
            Self::Chat => json!({"type":"input_audio","input_audio":{"data":data,"format":format}}),
            Self::Codex | Self::Responses if mime == "application/pdf" => {
                json!({"type":"input_file","filename":name,"file_data":url()})
            }
            Self::Codex | Self::Responses if mime.starts_with("image/") => {
                json!({"type":"input_image","image_url":url()})
            }
            Self::Codex | Self::Responses => json!({"type":"input_audio","audio_url":url()}),
            Self::Other => self.text("[Unsupported media omitted.]"),
        }
    }
}

struct Request<'a> {
    model: &'a ModelConfig,
    route: Route,
    dir: PathBuf,
    remaining: usize,
    count: usize,
}
impl Request<'_> {
    async fn parts(&mut self, mut text: &str) -> Vec<Value> {
        let mut result = vec![];
        // A PDF Read appends page text to its marker. Suppress only the
        // generated missing-package blocks accounted for by that delivery.
        let mut resolved_pages = Vec::new();
        let append = |result: &mut Vec<Value>, text: &str, pages: &mut Vec<u32>| {
            let mut tail = std::borrow::Cow::Borrowed(text);
            for page in pages.drain(..) {
                use crate::ocr::pdf::{failed_block, MISSING_PACKAGE};
                tail = tail
                    .replace(&failed_block(page, MISSING_PACKAGE), "")
                    .into();
            }
            if !tail.is_empty() {
                result.push(self.route.text(&tail));
            }
        };
        while let Some((before, rest)) = text.split_once(PREFIX) {
            let Some((id, after)) = rest.split_once("]]") else {
                break;
            };
            append(&mut result, before, &mut resolved_pages);
            text = after;
            let Ok(id) = Uuid::parse_str(id) else {
                turn::warn("Attachment", "Not sent: invalid media reference.").await;
                result.push(self.route.text("[Invalid media reference.]"));
                continue;
            };
            if self.count >= 16 || self.remaining < 1024 {
                turn::warn(
                    &format!("Attachment {}", self.count + 1),
                    "Not sent: request budget reached.",
                )
                .await;
                result.push(self.route.text(
                    "[Media omitted: request budget reached. Use Read with a smaller range.]",
                ));
                continue;
            }
            self.count += 1;
            // Keep PDF OCR and decoder futures out of the transport's layout.
            let (name, parts, pages) =
                delivery::resolve(&self.dir, id, self.model, self.route, self.remaining)
                    .boxed()
                    .await
                    .unwrap_or_else(|_| {
                        (
                            format!("Attachment {}", self.count),
                            vec![Part::Notice(
                                "Not sent: stored media unavailable. Use Read to attach it again."
                                    .into(),
                            )],
                            Vec::new(),
                        )
                    });
            resolved_pages = pages;
            for part in parts {
                let size = part.cost();
                if size > self.remaining {
                    turn::warn(&name, "Not sent: 29 MiB request budget reached.").await;
                    result.push(self.route.text("[Media omitted: 29 MiB request budget. Select fewer pages or a shorter segment.]"));
                    resolved_pages.clear();
                    break;
                }
                if let Part::Notice(message) = &part {
                    turn::warn(&name, message).await;
                }
                self.remaining -= size;
                result.push(self.route.encode(part));
            }
        }
        append(&mut result, text, &mut resolved_pages);
        result
    }

    async fn content(&mut self, content: &mut Value) {
        if let Some(text) = content.as_str().filter(|s| s.contains(PREFIX)) {
            *content = Value::Array(self.parts(text).await);
        } else if let Some(blocks) = content.as_array_mut() {
            let mut output = vec![];
            for block in std::mem::take(blocks) {
                if let Some(s) = block["text"].as_str().filter(|s| s.contains(PREFIX)) {
                    output.extend(self.parts(s).await);
                } else {
                    output.push(block);
                }
            }
            *blocks = output;
        }
    }

    async fn messages(&mut self, messages: &mut Vec<Value>) {
        let mut follow = vec![];
        for mut row in std::mem::take(messages) {
            if row["role"] != "tool" && !follow.is_empty() {
                messages.push(json!({"role":"user","content":std::mem::take(&mut follow)}));
            }
            if row["type"] == "function_call_output" {
                self.content(&mut row["output"]).await;
            } else if row["role"] == "tool" && self.route == Route::Chat {
                if let Some(s) = row["content"].as_str().filter(|s| s.contains(PREFIX)) {
                    let mut notes = vec![];
                    let parts = self.parts(s).await;
                    for part in &parts {
                        if let Some(text) = part["text"].as_str() {
                            notes.push(text.to_string());
                        }
                    }
                    // Chat tool messages only carry text. Keep the tool-call
                    // group adjacent and move any rich output exactly once.
                    if notes.len() == parts.len() {
                        row["content"] = json!(notes.join("\n"));
                    } else {
                        row["content"] = json!("Media follows in the next user message.");
                        follow.extend(parts);
                    }
                }
            } else if row["role"] == "user" {
                let field = if self.route == Route::Gemini {
                    "parts"
                } else {
                    "content"
                };
                self.content(&mut row[field]).await;
                if let Some(blocks) = row[field].as_array_mut() {
                    let mut previews = Vec::new();
                    for block in blocks.iter_mut() {
                        if block["type"] == "tool_result" {
                            self.content(&mut block["content"]).await;
                        }
                        if let Some(s) = block
                            .pointer("/functionResponse/response/result")
                            .and_then(Value::as_str)
                            .filter(|s| s.contains(PREFIX))
                        {
                            let parts = self.parts(s).await;
                            // Gemini functionResponse.parts only accepts media.
                            // Keep video labels adjacent in ordinary user parts
                            // after the complete group of function responses.
                            if parts
                                .iter()
                                .any(|p| p["inlineData"]["mimeType"] == "image/jpeg")
                            {
                                block["functionResponse"]["response"]["result"] =
                                    json!("Video samples follow.");
                                previews.extend(parts);
                                continue;
                            }
                            let (notes, media): (Vec<_>, Vec<_>) =
                                parts.into_iter().partition(|p| p["text"].is_string());
                            block["functionResponse"]["response"]["result"] = json!(notes
                                .iter()
                                .filter_map(|p| p["text"].as_str())
                                .collect::<Vec<_>>()
                                .join("\n"));
                            if !media.is_empty() {
                                block["functionResponse"]["parts"] = Value::Array(media);
                            }
                        }
                        if let Some(result) = block.pointer_mut("/toolResult/content") {
                            self.content(result).await;
                        }
                    }
                    blocks.extend(previews);
                }
            }
            messages.push(row);
        }
        if !follow.is_empty() {
            messages.push(json!({"role":"user","content":follow}));
        }
    }
}

pub(crate) async fn expand(mut body: Value, model: &ModelConfig, protocol: &str) -> Value {
    let (route, field) = match protocol {
        "openai-codex-responses" => (Route::Codex, "input"),
        "openai-responses" | "azure-openai-responses" => (Route::Responses, "input"),
        "openai-completions" => (Route::Chat, "messages"),
        "anthropic-messages" => (Route::Anthropic, "messages"),
        "google-generative-ai" | "google-vertex" => (Route::Gemini, "contents"),
        _ => (Route::Other, "messages"),
    };
    fn contains(value: &Value) -> bool {
        match value {
            Value::String(s) => s.contains(PREFIX),
            Value::Array(a) => a.iter().any(contains),
            Value::Object(m) => m.values().any(contains),
            _ => false,
        }
    }
    if !contains(&body[field]) {
        return body;
    }
    let remaining =
        (29 * 1024 * 1024usize).saturating_sub(serde_json::to_vec(&body).map_or(0, |v| v.len()));
    if let Some(rows) = body[field].as_array_mut() {
        if let Ok(dir) = root() {
            Request {
                model,
                route,
                dir,
                remaining,
                count: 0,
            }
            .messages(rows)
            .await;
        }
    }
    body
}
