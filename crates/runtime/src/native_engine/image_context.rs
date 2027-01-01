//! Keeps images from crowding the context. Each request carries only the
//! newer tool images, and a model that sees images gets them at the size its
//! provider would scale them to anyway. Only the request copy changes: saved
//! messages keep the original bytes, and local OCR reads them at full size.
use super::anthropic_client::{AnthropicContent, AnthropicMessage, ContentBlock};
use super::openai_client::{OpenAIContent, OpenAIContentPart, OpenAIMessage};
use base64::Engine;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

mod native;
pub(crate) use native::trim_window;

/// Providers scale larger images down to about this size before the model
/// sees them, so sending more pixels only costs tokens and upload time.
const MAX_EDGE: u32 = 1568;
const MAX_PIXELS: u64 = 1_150_000;
/// Leaving out an image changes the history and costs the prompt cache from
/// there on. So images collect up to `MAX_TOOL_IMAGES`, then all but the newest
/// `KEPT_TOOL_IMAGES` go at once, instead of one with every new screenshot.
const MAX_TOOL_IMAGES: usize = 20;
/// Enough for the pages a task is comparing. Fewer made the model read the same
/// screenshots again, several requests in a row.
const KEPT_TOOL_IMAGES: usize = 10;
/// Charge the encoded bytes as sent. Always allow the newest single result,
/// even if oversized, so a fresh Read can still show the model its image.
const MAX_TOOL_IMAGE_BYTES: usize = 6_000_000;
/// The step of an image in a compacted window, which the model has seen.
const SEEN: usize = usize::MAX;
/// A cleanup goes down to this. Stopping just below the limit would make every
/// later screenshot leave out one more image.
const KEPT_TOOL_IMAGE_BYTES: usize = MAX_TOOL_IMAGE_BYTES / 2;
/// A PNG with photographs or gradients can take ten times the bytes of a JPEG
/// of the same picture and the same number of tokens.
const LARGE_IMAGE: usize = 300_000;
const IMAGE_BATCH_STEPS: usize = 16;
pub(crate) const OMITTED_TOOL_IMAGE: &str = "[An earlier tool image was left out of this request to save context. Read the file or run the tool again to see it.]";
/// The text that opens the user message carrying a tool's images on the
/// OpenAI protocols (see `McpOutput::openai_images`).
const OPENAI_TOOL_IMAGES: &str = "Image content from tool result ";

/// A smaller copy of an image.
pub(crate) struct Scaled {
    pub bytes: Vec<u8>,
    pub media_type: &'static str,
    pub from: (u32, u32),
    pub to: (u32, u32),
}

/// How many of the oldest tool images to leave out, given the size and model
/// step of each in order. Adding an image never brings an omitted one back, and
/// between two cleanups the answer stays the same. Images of the newest step
/// were never shown to the model, so a cleanup takes them only when that step
/// alone is over the limit.
fn omitted_count(images: impl IntoIterator<Item = (usize, usize)>) -> usize {
    let mut live = std::collections::VecDeque::new();
    let (mut omitted, mut bytes) = (0, 0);
    for (size, step) in images {
        live.push_back((size, step));
        bytes += size;
        if live.len() <= MAX_TOOL_IMAGES && bytes <= MAX_TOOL_IMAGE_BYTES {
            continue;
        }
        while live.len() > 1 {
            let (oldest, from) = live[0];
            let (count, size) = if from == step && step != SEEN {
                (MAX_TOOL_IMAGES, MAX_TOOL_IMAGE_BYTES)
            } else {
                (KEPT_TOOL_IMAGES, KEPT_TOOL_IMAGE_BYTES)
            };
            if live.len() <= count && bytes <= size {
                break;
            }
            live.pop_front();
            bytes -= oldest;
            omitted += 1;
        }
    }
    omitted
}

/// The size an image is scaled to, or `None` when it already fits.
fn target_size(width: u32, height: u32) -> Option<(u32, u32)> {
    let pixels = u64::from(width) * u64::from(height);
    let by_edge = f64::from(MAX_EDGE) / f64::from(width.max(height));
    let by_area = (MAX_PIXELS as f64 / pixels as f64).sqrt();
    let scale = by_edge.min(by_area);
    (scale < 1.0).then(|| {
        let side = |value: u32| ((f64::from(value) * scale).floor() as u32).max(1);
        (side(width), side(height))
    })
}

/// The size at which a model sees an image, the space of any point it reports.
pub(crate) fn seen_size(width: u32, height: u32) -> (u32, u32) {
    target_size(width, height).unwrap_or((width, height))
}

/// Scales a PNG, JPEG or WebP image down to the size providers use. A GIF is
/// left alone because scaling would drop its animation; an image that cannot
/// be decoded is left for the caller to send unchanged.
pub(crate) fn downscale(bytes: &[u8], media_type: &str) -> Option<Scaled> {
    use image::ImageFormat;
    let format = match media_type {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/webp" => ImageFormat::WebP,
        _ => return None,
    };
    let decoded = image::load_from_memory_with_format(bytes, format).ok()?;
    let from = (decoded.width(), decoded.height());
    let to = target_size(from.0, from.1)?;
    let resized = decoded.resize_exact(to.0, to.1, image::imageops::FilterType::Triangle);
    let mut out = std::io::Cursor::new(Vec::new());
    // A photo stays a JPEG; screenshots and anything with transparency stay lossless.
    let media_type = if format == ImageFormat::Jpeg {
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85);
        resized.to_rgb8().write_with_encoder(encoder).ok()?;
        "image/jpeg"
    } else {
        resized.write_to(&mut out, ImageFormat::Png).ok()?;
        "image/png"
    };
    Some(Scaled {
        bytes: out.into_inner(),
        media_type,
        from,
        to,
    })
}

/// A JPEG of a large opaque PNG when it takes at most half the bytes.
fn photo_jpeg(bytes: &[u8]) -> Option<Vec<u8>> {
    let decoded = image::load_from_memory_with_format(bytes, image::ImageFormat::Png).ok()?;
    if decoded.color().has_alpha() && decoded.to_rgba8().pixels().any(|pixel| pixel[3] != 255) {
        return None;
    }
    let mut out = std::io::Cursor::new(Vec::new());
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90);
    decoded.to_rgb8().write_with_encoder(encoder).ok()?;
    let out = out.into_inner();
    (out.len() <= bytes.len() / 2).then_some(out)
}

/// The encoded length an image is sent with. Every request counts all images
/// in the history, so the lengths are remembered without keeping or hashing
/// the images: the end of a compressed file differs with its content.
fn sent_length(media_type: &str, data: &str) -> usize {
    use std::hash::{DefaultHasher, Hash, Hasher};
    static LENGTHS: Mutex<Option<HashMap<u64, usize>>> = Mutex::new(None);
    if data.len() < LARGE_IMAGE {
        return data.len();
    }
    let bytes = data.as_bytes();
    let mut hasher = DefaultHasher::new();
    let edges = (&bytes[..256], &bytes[bytes.len() - 256..]);
    (media_type, bytes.len(), edges).hash(&mut hasher);
    let key = hasher.finish();
    let lock = || LENGTHS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(length) = lock().get_or_insert_with(HashMap::new).get(&key) {
        return *length;
    }
    let length = scaled_base64(media_type, data).map_or(data.len(), |scaled| scaled.1.len());
    let mut lengths = lock();
    let lengths = lengths.get_or_insert_with(HashMap::new);
    if lengths.len() >= 16_384 {
        lengths.clear();
    }
    lengths.insert(key, length);
    length
}

/// [`sent_length`] of an image given as a data URL.
fn sent_url_length(url: &str) -> usize {
    match split_data_url(url) {
        Some((media_type, data)) => sent_length(media_type, data),
        None => url.len(),
    }
}

fn split_data_url(url: &str) -> Option<(&str, &str)> {
    url.strip_prefix("data:")?.split_once(";base64,")
}

/// A scaled copy as `(media type, base64)`, or `None` when the image is sent
/// as it is. Every request in a session carries the same images, so the result
/// is remembered by content instead of decoding them again each time.
fn scaled_base64(media_type: &str, data: &str) -> Option<Arc<(String, String)>> {
    static CACHE: Mutex<Option<HashMap<String, Option<Arc<(String, String)>>>>> = Mutex::new(None);
    let key = format!("{media_type}:{}", crate::ocr::sha256_hex(data.as_bytes()));
    if let Some(found) = CACHE
        .lock()
        .ok()?
        .get_or_insert_with(HashMap::new)
        .get(&key)
    {
        return found.clone();
    }
    let engine = base64::engine::general_purpose::STANDARD;
    let result = engine.decode(data).ok().and_then(|bytes| {
        let scaled = downscale(&bytes, media_type);
        let (kind, sent) = scaled
            .as_ref()
            .map_or((media_type, &bytes), |scaled| (scaled.media_type, &scaled.bytes));
        let jpeg = (kind == "image/png" && sent.len() / 3 * 4 >= LARGE_IMAGE)
            .then(|| photo_jpeg(sent))
            .flatten();
        let (kind, sent) = match (jpeg, scaled) {
            (Some(jpeg), _) => ("image/jpeg", jpeg),
            (None, Some(scaled)) => (scaled.media_type, scaled.bytes),
            (None, None) => return None,
        };
        Some(Arc::new((kind.to_owned(), engine.encode(&sent))))
    });
    let mut cache = CACHE.lock().ok()?;
    let cache = cache.get_or_insert_with(HashMap::new);
    if cache.len() >= 256 {
        cache.clear();
    }
    cache.insert(key, result.clone());
    result
}

fn scale_source(media_type: &mut String, data: &mut String) {
    if let Some(scaled) = scaled_base64(media_type, data) {
        media_type.clone_from(&scaled.0);
        data.clone_from(&scaled.1);
    }
}

fn scale_block(block: &mut Value) {
    if block["type"] != "image" || block["source"]["type"] != "base64" {
        return;
    }
    let source = &mut block["source"];
    let (Some(media_type), Some(data)) = (source["media_type"].as_str(), source["data"].as_str())
    else {
        return;
    };
    if let Some(scaled) = scaled_base64(media_type, data) {
        source["media_type"] = json!(scaled.0);
        source["data"] = json!(scaled.1);
    }
}

fn block_length(block: &Value) -> usize {
    let source = &block["source"];
    let media_type = source["media_type"].as_str().unwrap_or_default();
    source["data"].as_str().map_or(0, |data| sent_length(media_type, data))
}

/// Trims older tool images and, for a model that receives images, scales
/// the rest down. Applied to each request just before local OCR.
pub(crate) fn prepare_anthropic(
    messages: &mut [AnthropicMessage],
    model: &crate::native_engine::provider_manager::ModelConfig,
) {
    trim_anthropic_tool_images(messages);
    if crate::ocr::policy::image_mode(model).is_ocr() {
        return;
    }
    for message in messages.iter_mut() {
        let AnthropicContent::Blocks(blocks) = &mut message.content else {
            continue;
        };
        for block in blocks.iter_mut() {
            match block {
                ContentBlock::Image { source } if source.source_type == "base64" => {
                    scale_source(&mut source.media_type, &mut source.data);
                }
                ContentBlock::ToolResult {
                    content: Value::Array(parts),
                    ..
                } => {
                    parts.iter_mut().for_each(scale_block);
                }
                _ => {}
            }
        }
    }
}

/// [`prepare_anthropic`] for the OpenAI protocols.
pub(crate) fn prepare_openai(
    messages: &mut [OpenAIMessage],
    model: &crate::native_engine::provider_manager::ModelConfig,
) {
    trim_openai_tool_images(messages);
    if crate::ocr::policy::image_mode(model).is_ocr() {
        return;
    }
    for message in messages.iter_mut() {
        let OpenAIContent::Multi(parts) = &mut message.content else {
            continue;
        };
        for part in parts.iter_mut() {
            let OpenAIContentPart::Image { image_url } = part else {
                continue;
            };
            scale_url(&mut image_url.url);
        }
    }
}

fn scale_url(url: &mut String) {
    if let Some((media_type, data)) = split_data_url(url) {
        if let Some(scaled) = scaled_base64(media_type, data) {
            *url = format!("data:{};base64,{}", scaled.0, scaled.1);
        }
    }
}

/// Advance only at the end of each full batch of assistant steps. Keep that
/// batch and the unfinished one: images expire after 16–31 steps, without
/// rewriting the cached prefix on every step. Anchor batches to the history,
/// not the first surviving image, so budget evictions cannot shift them.
fn stale_prefix<T>(rows: &[T], assistant: impl Fn(&T) -> bool) -> usize {
    let mut cutoff = 0;
    let mut batch_start = 0;
    let mut steps = 0;
    for (index, row) in rows.iter().enumerate() {
        if !assistant(row) {
            continue;
        }
        if steps == 0 {
            batch_start = index;
        }
        steps += 1;
        if steps == IMAGE_BATCH_STEPS {
            cutoff = batch_start;
            steps = 0;
        }
    }
    cutoff
}

/// Normalized history uses image_url for user images and OpenAI tool images,
/// but Anthropic tool results still contain nested image blocks.
pub(super) fn prepare_compaction(
    rows: &mut [Value],
    model: &crate::native_engine::provider_manager::ModelConfig,
) {
    let scale = !crate::ocr::policy::image_mode(model).is_ocr();
    let mut sizes = Vec::new();
    for window in rows.iter_mut().filter_map(|r| r.get_mut("provider_content")) {
        native::collect(window, &mut sizes);
    }
    // Screenshots may cross one native cut, never two. Replay the entire
    // budget before expiry so old batch evictions cannot be undone.
    let mut expired = sizes.len();
    let cutoff = stale_prefix(rows, |row| row["role"] == "assistant");
    let mut step = 0;
    for (index, row) in rows.iter_mut().enumerate() {
        step += usize::from(row["role"] == "assistant");
        for_each_image(std::slice::from_mut(row), |image, from_tool| {
            if from_tool {
                let size = if image["type"] == "image" {
                    block_length(image)
                } else {
                    image["image_url"]["url"].as_str().map_or(0, sent_url_length)
                };
                sizes.push((size, step));
            }
        });
        if index < cutoff {
            expired = sizes.len();
        }
    }
    let mut excess = omitted_count(sizes).max(expired);
    for window in rows.iter_mut().filter_map(|r| r.get_mut("provider_content")) {
        native::omit(window, &mut excess);
    }
    for_each_image(rows, |image, from_tool| {
        if from_tool && excess > 0 {
            excess -= 1;
            *image = omitted(None, None);
        } else if !scale {
        } else if image["type"] == "image" {
            scale_block(image);
        } else if let Value::String(url) = &mut image["image_url"]["url"] {
            scale_url(url);
        }
    });
}

/// Every image in normalized history rows, oldest first, and whether a tool
/// returned it.
fn for_each_image(rows: &mut [Value], mut visit: impl FnMut(&mut Value, bool)) {
    for row in rows.iter_mut().filter(|row| row["role"] == "user") {
        let typed = row["origin"] == "typed";
        let Some(parts) = row["content"].as_array_mut() else {
            continue;
        };
        let mut from_tool = false;
        for part in parts.iter_mut() {
            if part["type"] == "text" {
                let text = part["text"].as_str().unwrap_or_default();
                from_tool = !typed && parse_tool_image_header(text).is_some()
                    || (from_tool && text == OMITTED_TOOL_IMAGE);
            } else if part["type"] == "image_url" {
                visit(part, from_tool);
            } else if part["type"] == "tool_result" {
                for block in part["content"].as_array_mut().into_iter().flatten() {
                    if block["type"] == "image" {
                        visit(block, true);
                    }
                }
            }
        }
    }
}

fn omitted(label: Option<&str>, tool_id: Option<&str>) -> Value {
    json!({"type": "text", "text": omitted_text(label, tool_id)})
}

fn omitted_text(label: Option<&str>, tool_id: Option<&str>) -> String {
    match (tool_id, label) {
        (Some(id), Some(path)) => {
            format!("{OPENAI_TOOL_IMAGES}{id} ({path}): {OMITTED_TOOL_IMAGE}")
        }
        (Some(id), None) => format!("{OPENAI_TOOL_IMAGES}{id}: {OMITTED_TOOL_IMAGE}"),
        (None, Some(path)) => format!("{path}: {OMITTED_TOOL_IMAGE}"),
        (None, None) => OMITTED_TOOL_IMAGE.to_owned(),
    }
}

fn parse_tool_image_header(text: &str) -> Option<(&str, Option<&str>)> {
    let body = text.strip_prefix(OPENAI_TOOL_IMAGES)?.strip_suffix(':')?;
    if let Some((id, rest)) = body.split_once(" (") {
        let label = rest.strip_suffix(')')?.trim();
        let id = id.trim();
        return (!id.is_empty() && !label.is_empty() && !id.contains(char::is_whitespace))
            .then_some((id, Some(label)));
    }
    (!body.is_empty() && !body.contains(char::is_whitespace)).then_some((body, None))
}

pub(super) fn extract_image_file_label(text: &str) -> Option<String> {
    let rest = text.strip_prefix("Image file ")?;
    let line = rest.lines().next().unwrap_or(rest).trim();
    let path = line
        .rsplit_once(" (")
        .map(|(head, _)| head)
        .unwrap_or(line)
        .trim();
    (!path.is_empty()).then(|| path.to_owned())
}

fn openai_tool_image_labels(messages: &[OpenAIMessage]) -> HashMap<String, String> {
    let mut labels = HashMap::new();
    for message in messages {
        if message.role == "tool" {
            if let (Some(id), OpenAIContent::Text(text)) = (&message.tool_call_id, &message.content)
            {
                if let Some(label) = extract_image_file_label(text) {
                    labels.insert(id.clone(), label);
                }
            }
        }
        if message.role == "assistant" {
            if let Some(calls) = &message.tool_calls {
                for call in calls {
                    if labels.contains_key(&call.id) {
                        continue;
                    }
                    if let Ok(args) = serde_json::from_str::<Value>(&call.function.arguments) {
                        if let Some(path) = args
                            .get("file_path")
                            .or_else(|| args.get("path"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            labels.insert(call.id.clone(), path.to_owned());
                        }
                    }
                }
            }
        }
    }
    labels
}

/// Replaces the older images inside Anthropic tool results (`omitted_count`).
/// Images the user attached are not tool results and are always kept.
pub(crate) fn trim_anthropic_tool_images(messages: &mut [AnthropicMessage]) -> usize {
    let mut positions: Vec<(usize, usize, usize, Option<String>)> = Vec::new();
    let mut sizes = Vec::new();
    let mut step = 0;
    for (msg_idx, message) in messages.iter().enumerate() {
        step += usize::from(message.role == "assistant");
        let AnthropicContent::Blocks(blocks) = &message.content else {
            continue;
        };
        for (block_idx, block) in blocks.iter().enumerate() {
            if let ContentBlock::ToolResult {
                content: Value::Array(parts),
                ..
            } = block
            {
                let label = parts
                    .iter()
                    .find_map(|part| part["text"].as_str().and_then(extract_image_file_label));
                for (part_idx, part) in parts.iter().enumerate() {
                    if part["type"] == "image" {
                        positions.push((msg_idx, block_idx, part_idx, label.clone()));
                        sizes.push((block_length(part), step));
                    }
                }
            }
        }
    }
    let excess = omitted_count(sizes);
    for (msg_idx, block_idx, part_idx, label) in positions.into_iter().take(excess) {
        if let AnthropicContent::Blocks(blocks) = &mut messages[msg_idx].content {
            if let ContentBlock::ToolResult {
                content: Value::Array(parts),
                ..
            } = &mut blocks[block_idx]
            {
                parts[part_idx] = omitted(label.as_deref(), None);
            }
        }
    }
    excess
}

/// The same for the OpenAI protocols, where a tool's images follow its result
/// in a user message of their own. When every image under a tool-result header
/// is omitted, the standalone header block is collapsed into the omitted text
/// so each omitted image occupies one block instead of two.
pub(crate) fn trim_openai_tool_images(messages: &mut [OpenAIMessage]) -> usize {
    let labels = openai_tool_image_labels(messages);
    let mut positions: Vec<(usize, usize, Option<String>, Option<String>)> = Vec::new();
    let mut sizes = Vec::new();
    for window in messages.iter_mut().filter_map(|m| m.provider_content.as_mut()) {
        native::collect(window, &mut sizes);
    }
    let mut step = 0;
    for (msg_idx, message) in messages.iter().enumerate() {
        step += usize::from(message.role == "assistant");
        let OpenAIContent::Multi(parts) = &message.content else {
            continue;
        };
        if message.role != "user" {
            continue;
        }
        let mut current_id: Option<String> = None;
        let mut current_label: Option<String> = None;
        for (part_idx, part) in parts.iter().enumerate() {
            match part {
                OpenAIContentPart::Text { text } => {
                    if let Some((id, label)) = parse_tool_image_header(text) {
                        current_id = Some(id.to_owned());
                        current_label = label.map(str::to_owned);
                    } else if !text.ends_with(OMITTED_TOOL_IMAGE) {
                        current_id = None;
                    }
                }
                OpenAIContentPart::Image { image_url } => {
                    if current_id.is_none() {
                        continue;
                    }
                    positions.push((msg_idx, part_idx, current_id.clone(), current_label.clone()));
                    sizes.push((sent_url_length(&image_url.url), step));
                }
            }
        }
    }
    let excess = omitted_count(sizes);
    if excess == 0 {
        return 0;
    }
    let mut remaining = excess;
    for window in messages.iter_mut().filter_map(|m| m.provider_content.as_mut()) {
        native::omit(window, &mut remaining);
    }
    let mut touched_messages = Vec::new();
    for (msg_idx, part_idx, tool_id, header_label) in positions.into_iter().take(remaining) {
        let label = header_label
            .as_deref()
            .or_else(|| tool_id.as_deref().and_then(|id| labels.get(id)).map(String::as_str));
        if let OpenAIContent::Multi(parts) = &mut messages[msg_idx].content {
            parts[part_idx] = OpenAIContentPart::Text {
                text: omitted_text(label, tool_id.as_deref()),
            };
            if touched_messages.last() != Some(&msg_idx) {
                touched_messages.push(msg_idx);
            }
        }
    }
    // Drop any `Image content from tool result <id>:` header that no longer
    // precedes any live image block.
    for msg_idx in touched_messages {
        let OpenAIContent::Multi(parts) = &mut messages[msg_idx].content else {
            continue;
        };
        let mut keep_flags = vec![true; parts.len()];
        let mut idx = 0;
        while idx < parts.len() {
            let is_header = matches!(
                &parts[idx],
                OpenAIContentPart::Text { text } if parse_tool_image_header(text).is_some()
            );
            if !is_header {
                idx += 1;
                continue;
            }
            let mut end = idx + 1;
            let mut has_live_image = false;
            while end < parts.len() {
                match &parts[end] {
                    OpenAIContentPart::Text { text } if parse_tool_image_header(text).is_some() => {
                        break;
                    }
                    OpenAIContentPart::Image { .. } => {
                        has_live_image = true;
                    }
                    OpenAIContentPart::Text { .. } => {}
                }
                end += 1;
            }
            if !has_live_image {
                keep_flags[idx] = false;
            }
            idx = end;
        }
        let mut keep_iter = keep_flags.into_iter();
        parts.retain(|_| keep_iter.next().unwrap_or(true));
    }
    excess
}

#[cfg(test)]
mod age_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_engine::openai_client::ImageUrl;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(width, height)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn large_images_shrink_to_the_provider_size_and_small_ones_stay() {
        assert_eq!(target_size(1568, 700), None);
        assert_eq!(target_size(3136, 1000), Some((1568, 500)));
        // A square within the edge limit can still exceed the pixel budget.
        let (width, height) = target_size(1500, 1500).unwrap();
        assert!(width == height && u64::from(width) * u64::from(height) <= MAX_PIXELS);

        assert!(downscale(&png(800, 600), "image/png").is_none());
        let scaled = downscale(&png(3200, 1800), "image/png").unwrap();
        assert_eq!(
            (scaled.from, scaled.to, scaled.media_type),
            ((3200, 1800), (1429, 804), "image/png")
        );
        let decoded = image::load_from_memory(&scaled.bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), scaled.to);
        assert!(downscale(&png(3200, 1800), "image/gif").is_none());
        assert!(downscale(b"not an image", "image/png").is_none());
    }

    #[test]
    fn only_the_newest_tool_images_are_sent() {
        let image = |n: usize| json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":format!("img{n}")}});
        let result = |n: usize| ContentBlock::ToolResult {
            tool_use_id: format!("t{n}"),
            content: json!([{"type":"text","text":"Image file"}, image(n)]),
            is_error: None,
        };
        let user_image = ContentBlock::Image {
            source: crate::native_engine::anthropic_client::ImageSource {
                source_type: "base64".into(),
                media_type: "image/png".into(),
                data: "pasted".into(),
            },
        };
        let say = |role: &str, blocks| AnthropicMessage {
            role: role.into(),
            content: AnthropicContent::Blocks(blocks),
        };
        let mut messages = vec![say("user", vec![user_image])];
        for n in 0..21 {
            messages.push(say("assistant", Vec::new()));
            messages.push(say("user", vec![result(n)]));
        }
        assert_eq!(trim_anthropic_tool_images(&mut messages), 11);
        let blocks: Vec<_> = messages
            .iter()
            .flat_map(|message| match &message.content {
                AnthropicContent::Blocks(blocks) => blocks.iter(),
                _ => panic!(),
            })
            .collect();
        assert!(
            matches!(blocks[0], ContentBlock::Image { .. }),
            "a pasted image stays"
        );
        let kept: Vec<_> = blocks[1..]
            .iter()
            .map(|block| match block {
                ContentBlock::ToolResult { content, .. } => {
                    content[1]["type"].as_str().unwrap().to_owned()
                }
                _ => panic!(),
            })
            .collect();
        assert!(kept[..11].iter().all(|kind| kind == "text"), "{kept:?}");
        assert_eq!(kept[11..], ["image"; 10]);

        let part = |url: &str| OpenAIContentPart::Image {
            image_url: ImageUrl { url: url.into() },
        };
        let say = |role: &str, parts: Vec<OpenAIContentPart>| OpenAIMessage {
            role: role.into(),
            content: OpenAIContent::Multi(parts),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            provider_content: None,
        };
        let message = |parts| say("user", parts);
        let header = |id: &str| OpenAIContentPart::Text {
            text: format!("{OPENAI_TOOL_IMAGES}{id}:"),
        };
        let mut messages = vec![
            message(vec![
                OpenAIContentPart::Text {
                    text: "look".into(),
                },
                part("pasted"),
            ]),
            message(
                std::iter::once(header("a"))
                    .chain((0..18).map(|n| part(&format!("a{n}"))))
                    .collect(),
            ),
            say("assistant", Vec::new()),
            message(vec![header("b"), part("b1"), part("b2"), part("b3")]),
        ];
        assert_eq!(trim_openai_tool_images(&mut messages), 11);
        let urls: Vec<_> = messages
            .iter()
            .flat_map(|message| match &message.content {
                OpenAIContent::Multi(parts) => parts.clone(),
                OpenAIContent::Text(_) => Vec::new(),
            })
            .filter_map(|part| match part {
                OpenAIContentPart::Image { image_url } => Some(image_url.url),
                OpenAIContentPart::Text { .. } => None,
            })
            .collect();
        assert_eq!(
            urls,
            ["pasted", "a11", "a12", "a13", "a14", "a15", "a16", "a17", "b1", "b2", "b3"]
        );
    }

    #[test]
    fn old_images_go_in_batches_so_that_the_history_rarely_changes() {
        let steps = |size: usize, count: usize| omitted_count((0..count).map(|n| (size, n)));
        let small = |count: usize| steps(200_000, count);
        let counts: Vec<_> = (1..=40).map(small).collect();
        assert_eq!(counts[..20], [0; 20]);
        assert_eq!(counts[20..31], [11; 11]);
        // Two cleanups in forty screenshots, not twenty.
        assert_eq!(counts[31..], [22; 9]);
        // Large images leave room too, instead of one going with every new one.
        let medium = |count: usize| steps(700_000, count);
        let counts: Vec<_> = (1..=14).map(medium).collect();
        assert_eq!(counts, [0, 0, 0, 0, 0, 0, 0, 0, 5, 5, 5, 5, 5, 10]);
        // Large images go earlier; keep an oversized fresh Read usable.
        let large = |count: usize| steps(9_000_000, count);
        assert_eq!((large(1), large(2), large(9)), (0, 1, 8));
    }

    #[test]
    fn images_the_model_has_not_seen_yet_are_not_cleared() {
        // Images of earlier steps, then several from one step.
        let count = |size: usize, old: usize, new: usize| {
            omitted_count((0..old + new).map(|n| (size, n.min(old))))
        };
        assert_eq!(count(200_000, 18, 15), 18);
        assert_eq!(count(1_000_000, 2, 5), 2);
        // One step alone over the limit still has to fit.
        assert_eq!(count(200_000, 0, 25), 5);
        assert_eq!(count(1_000_000, 3, 8), 5);
        // Nothing marks a compacted window's images as new.
        assert_eq!(omitted_count([(200_000, SEEN); 21]), 11);
    }

    #[test]
    fn a_large_opaque_png_is_sent_and_counted_as_a_jpeg() {
        let engine = base64::engine::general_purpose::STANDARD;
        // Noise on a gradient: poor for PNG, ordinary for a photograph.
        let picture = |alpha: u8| {
            let mut seed = 7u32;
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbaImage::from_fn(900, 600, |x, y| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let noise = (seed >> 16) as u8 % 12;
                image::Rgba([(x / 4) as u8 + noise, (y / 3) as u8 + noise, 90 + noise, alpha])
            })
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
            engine.encode(out.into_inner())
        };
        let opaque = picture(255);
        assert!(opaque.len() > LARGE_IMAGE, "{}", opaque.len());
        let sent = scaled_base64("image/png", &opaque).unwrap();
        assert_eq!(sent.0, "image/jpeg");
        assert!(sent.1.len() <= opaque.len() / 2);
        let decoded = image::load_from_memory(&engine.decode(&sent.1).unwrap()).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (900, 600));
        for _ in 0..2 {
            assert_eq!(sent_length("image/png", &opaque), sent.1.len());
            let url = format!("data:image/png;base64,{opaque}");
            assert_eq!(sent_url_length(&url), sent.1.len());
        }
        // Transparency would be lost, and a small image gains nothing.
        let clear = picture(120);
        assert!(scaled_base64("image/png", &clear).is_none());
        assert_eq!(sent_length("image/png", &clear), clear.len());
        assert!(scaled_base64("image/png", &engine.encode(png(40, 30))).is_none());
    }

    #[test]
    fn a_model_that_sees_images_gets_scaled_copies_and_ocr_gets_the_original() {
        let engine = base64::engine::general_purpose::STANDARD;
        let large = engine.encode(png(3200, 1800));
        let small = engine.encode(png(40, 30));
        let request = || {
            vec![AnthropicMessage {
                role: "user".into(),
                content: AnthropicContent::Blocks(vec![
                    ContentBlock::Image {
                        source: crate::native_engine::anthropic_client::ImageSource {
                            source_type: "base64".into(),
                            media_type: "image/png".into(),
                            data: large.clone(),
                        },
                    },
                    ContentBlock::ToolResult {
                        tool_use_id: "t".into(),
                        content: json!([{"type":"image","source":{"type":"base64","media_type":"image/png","data":small.clone()}}]),
                        is_error: None,
                    },
                ]),
            }]
        };
        let size = |data: &str| {
            let image = image::load_from_memory(&engine.decode(data).unwrap()).unwrap();
            (image.width(), image.height())
        };
        let mut model: crate::native_engine::provider_manager::ModelConfig =
            serde_json::from_value(json!({"id":"claude-sonnet-5-5","name":"Sonnet","enabled":true,"supports_web_search":false})).unwrap();
        let mut messages = request();
        prepare_anthropic(&mut messages, &model);
        let AnthropicContent::Blocks(blocks) = &messages[0].content else {
            panic!()
        };
        let ContentBlock::Image { source } = &blocks[0] else {
            panic!()
        };
        assert_eq!(size(&source.data), (1429, 804));
        let ContentBlock::ToolResult { content, .. } = &blocks[1] else {
            panic!()
        };
        assert_eq!(
            content[0]["source"]["data"], small,
            "a small image is sent unchanged"
        );

        model.image_mode = Some("ocr_text".into());
        let mut messages = request();
        prepare_anthropic(&mut messages, &model);
        let AnthropicContent::Blocks(blocks) = &messages[0].content else {
            panic!()
        };
        let ContentBlock::Image { source } = &blocks[0] else {
            panic!()
        };
        assert_eq!(source.data, large, "OCR reads the full-size image");

        let mut messages = vec![OpenAIMessage {
            role: "user".into(),
            content: OpenAIContent::Multi(vec![OpenAIContentPart::Image {
                image_url: ImageUrl {
                    url: format!("data:image/png;base64,{large}"),
                },
            }]),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            provider_content: None,
        }];
        model.image_mode = None;
        prepare_openai(&mut messages, &model);
        let OpenAIContent::Multi(parts) = &messages[0].content else {
            panic!()
        };
        let OpenAIContentPart::Image { image_url } = &parts[0] else {
            panic!()
        };
            assert_eq!(
                size(
                    image_url
                        .url
                        .strip_prefix("data:image/png;base64,")
                        .unwrap()
                ),
                (1429, 804)
            );
    }

    #[test]
    fn omitted_openai_tool_images_collapse_headers_and_include_file_path() {
        let img = |url: &str| OpenAIContentPart::Image {
            image_url: ImageUrl { url: url.into() },
        };
        let mut messages = vec![
            OpenAIMessage {
                role: "tool".into(),
                content: OpenAIContent::Text(
                    "Image file D:/docs/a.png (image/png, 1234 bytes)".into(),
                ),
                tool_calls: None,
                tool_call_id: Some("call-a".into()),
                reasoning_content: None,
                provider_content: None,
            },
            OpenAIMessage {
                role: "tool".into(),
                content: OpenAIContent::Text(
                    "Image file D:/docs/b.png (image/png, 5678 bytes)".into(),
                ),
                tool_calls: None,
                tool_call_id: Some("call-b".into()),
                reasoning_content: None,
                provider_content: None,
            },
            OpenAIMessage {
                role: "user".into(),
                content: OpenAIContent::Multi(vec![
                    OpenAIContentPart::Text {
                        text: "Image content from tool result call-a:".into(),
                    },
                    img("img-a"),
                    OpenAIContentPart::Text {
                        text: "Image content from tool result call-b (D:/docs/b.png):".into(),
                    },
                    img("img-b"),
                    img("b2"),
                    img("b3"),
                    img("b4"),
                    img("b5"),
                    img("b6"),
                    img("b7"),
                    img("b8"),
                    img("b9"),
                    img("b10"),
                ]),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                provider_content: None,
            },
            OpenAIMessage {
                role: "assistant".into(),
                content: OpenAIContent::Text("next".into()),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                provider_content: None,
            },
            OpenAIMessage {
                role: "user".into(),
                content: OpenAIContent::Multi(
                    std::iter::once(OpenAIContentPart::Text {
                        text: "Image content from tool result call-c (D:/docs/c.png):".into(),
                    })
                    .chain((0..10).map(|n| img(&format!("c{n}"))))
                    .collect(),
                ),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                provider_content: None,
            },
        ];

        assert_eq!(trim_openai_tool_images(&mut messages), 11);
        let OpenAIContent::Multi(parts) = &messages[2].content else {
            panic!("expected Multi parts");
        };
        // Without their two headers, the eleven omitted images take eleven blocks.
        assert_eq!(parts.len(), 11, "{parts:?}");
        assert!(matches!(
            &parts[0],
            OpenAIContentPart::Text { text }
                if text == &format!("Image content from tool result call-a (D:/docs/a.png): {OMITTED_TOOL_IMAGE}")
        ));
        assert!(matches!(
            &parts[1],
            OpenAIContentPart::Text { text }
                if text == &format!("Image content from tool result call-b (D:/docs/b.png): {OMITTED_TOOL_IMAGE}")
        ));
        assert_eq!(trim_openai_tool_images(&mut messages), 0);
    }
}
