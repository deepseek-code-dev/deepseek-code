//! Telegram takes plain text plus UTF-16 ranges, never Markdown or raw HTML.
use crate::channel::OutboundMessage;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use serde_json::{json, Value};

struct Span {
    start: usize,
    end: usize,
    entity: Value,
}

#[derive(Default)]
struct Document {
    text: String,
    units: usize,
    spans: Vec<Span>,
    styles: Vec<Value>,
    active: Vec<usize>,
}

impl Document {
    fn push(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        // Code and pre exclude every other style. Keep only the outermost
        // link/quote, and reopen interrupted styles after the exclusive run.
        let styles = self
            .styles
            .iter()
            .find(|s| s["type"] == "pre" || s["type"] == "code")
            .map(std::slice::from_ref)
            .unwrap_or(&self.styles);
        let mut structural = false;
        let mut depth = 0;
        for style in styles {
            if style["type"] == "blockquote" || style["type"] == "text_link" {
                if structural {
                    continue;
                }
                structural = true;
            }
            if style.is_null()
                || self.active[..depth]
                    .iter()
                    .any(|&i| self.spans[i].entity == *style)
            {
                continue;
            }
            if self
                .active
                .get(depth)
                .is_none_or(|&i| self.spans[i].entity != *style)
            {
                self.active.truncate(depth);
                self.active.push(self.spans.len());
                self.spans.push(Span {
                    start: self.units,
                    end: self.units,
                    entity: style.clone(),
                });
            }
            depth += 1;
        }
        self.active.truncate(depth);
        self.text.push_str(text);
        self.units += text.encode_utf16().count();
        for &i in &self.active {
            self.spans[i].end = self.units;
        }
    }

    fn newline(&mut self) {
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.push("\n");
        }
    }

    /// Keeps the blank line that the source has before a top-level block.
    fn block_gap(&mut self, before: &str) {
        let before = before.trim_end_matches([' ', '\t', '\r']);
        let Some(before) = before.strip_suffix('\n') else {
            return;
        };
        if before.trim_end_matches([' ', '\t', '\r']).ends_with('\n') && !self.text.is_empty() {
            self.newline();
            if !self.text.ends_with("\n\n") {
                self.push("\n");
            }
        }
    }

    fn parts(&self, limit: usize) -> Vec<OutboundMessage> {
        let limit = limit.clamp(2, 4096);
        let mut result = Vec::new();
        let mut start = 0;
        let mut rest = self.text.as_str();
        let mut spans = self.spans.as_slice();
        while !rest.is_empty() {
            // Move a fitting code block intact. Oversized blocks continue as
            // independent pre entities with the same language, preferably by line.
            let mut stop = start + limit;
            for span in spans.iter().take_while(|s| s.start < stop) {
                if span.end > stop
                    && span.start > start
                    && span.end - span.start <= limit
                    && (span.entity["type"] == "pre" || span.entity["type"] == "code")
                {
                    stop = span.start;
                    break;
                }
            }
            let mut end = start;
            let mut bytes = 0;
            let mut line = None;
            for c in rest.chars() {
                if end + c.len_utf16() > stop {
                    break;
                }
                end += c.len_utf16();
                bytes += c.len_utf8();
                if c == '\n' {
                    line = Some((end, bytes));
                }
            }
            if bytes < rest.len() && !rest[bytes..].starts_with('\n') && stop == start + limit {
                if let Some(boundary) = line {
                    (end, bytes) = boundary;
                }
            }
            let (text, tail) = rest.split_at(bytes);
            if !text.trim().is_empty() {
                let entities = spans
                    .iter()
                    .take_while(|s| s.start < end)
                    .filter(|s| s.end > start && s.end > s.start)
                    .map(|s| {
                        let mut e = s.entity.clone();
                        e["offset"] = json!(s.start.saturating_sub(start));
                        e["length"] = json!(s.end.min(end) - s.start.max(start));
                        e
                    })
                    .collect();
                result.push(OutboundMessage {
                    telegram_entities: Some(entities),
                    ..OutboundMessage::text(text)
                });
            }
            start = end;
            rest = tail;
            while spans.first().is_some_and(|s| s.end <= start) {
                spans = &spans[1..];
            }
        }
        result
    }
}

pub(super) fn render(source: &str, limit: usize) -> Vec<OutboundMessage> {
    let mut doc = Document::default();
    let mut lists = Vec::new();
    let mut first_cell = true;
    let options = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES;
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        let block = matches!(
            event,
            Event::Rule
                | Event::Start(
                    Tag::Paragraph
                        | Tag::Heading { .. }
                        | Tag::CodeBlock(_)
                        | Tag::BlockQuote(_)
                        | Tag::HtmlBlock
                        | Tag::Table(_)
                        | Tag::List(_)
                )
        );
        if block && lists.is_empty() {
            doc.block_gap(&source[..range.start]);
        }
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { .. } | Tag::Strong => doc.styles.push(json!({"type":"bold"})),
                Tag::Emphasis => doc.styles.push(json!({"type":"italic"})),
                Tag::Strikethrough => doc.styles.push(json!({"type":"strikethrough"})),
                Tag::BlockQuote(_) => doc.styles.push(json!({"type":"blockquote"})),
                Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                    let url = dest_url.as_ref();
                    let valid = reqwest::Url::parse(url)
                        .is_ok_and(|u| matches!(u.scheme(), "http" | "https" | "tg" | "mailto"));
                    doc.styles.push(if valid {
                        json!({"type":"text_link","url":url})
                    } else {
                        Value::Null
                    });
                }
                Tag::CodeBlock(kind) => {
                    let mut pre = json!({"type":"pre"});
                    if let CodeBlockKind::Fenced(info) = kind {
                        if let Some(lang) = info.split_whitespace().next() {
                            pre["language"] = json!(lang);
                        }
                    }
                    doc.styles.push(pre);
                }
                Tag::Table(_) => doc.styles.push(json!({"type":"pre"})),
                Tag::TableHead | Tag::TableRow => first_cell = true,
                Tag::TableCell => {
                    if !first_cell {
                        doc.push(" | ");
                    }
                    first_cell = false;
                }
                Tag::List(start) => lists.push(start),
                Tag::Item => {
                    doc.newline();
                    doc.push(&"  ".repeat(lists.len().saturating_sub(1)));
                    if let Some(Some(n)) = lists.last_mut() {
                        doc.push(&format!("{n}. "));
                        *n += 1;
                    } else {
                        doc.push("• ");
                    }
                }
                _ => {}
            },
            Event::End(tag) => {
                match tag {
                    TagEnd::Heading(_)
                    | TagEnd::Strong
                    | TagEnd::Emphasis
                    | TagEnd::Strikethrough
                    | TagEnd::BlockQuote(_)
                    | TagEnd::Link
                    | TagEnd::Image
                    | TagEnd::CodeBlock
                    | TagEnd::Table => {
                        doc.styles.pop();
                        // The separator after a block is not part of its contents.
                        // In particular, a 4096-unit block plus LF still fits.
                        if matches!(
                            tag,
                            TagEnd::CodeBlock | TagEnd::Table | TagEnd::BlockQuote(_)
                        ) {
                            if doc.text.ends_with('\n') {
                                for &i in &doc.active {
                                    doc.spans[i].end = doc.units - 1;
                                }
                            }
                            doc.active.clear();
                        }
                    }
                    TagEnd::List(_) => {
                        lists.pop();
                    }
                    _ => {}
                }
                match tag {
                    TagEnd::Heading(_)
                    | TagEnd::Paragraph
                    | TagEnd::BlockQuote(_)
                    | TagEnd::Item
                    | TagEnd::CodeBlock
                    | TagEnd::TableHead
                    | TagEnd::TableRow => doc.newline(),
                    _ => {}
                }
            }
            Event::Text(s) | Event::Html(s) | Event::InlineHtml(s) => doc.push(&s),
            Event::Code(s) => {
                doc.styles.push(json!({"type":"code"}));
                doc.push(&s);
                doc.styles.pop();
            }
            Event::SoftBreak | Event::HardBreak => doc.push("\n"),
            Event::Rule => doc.push("───\n"),
            _ => {}
        }
    }
    if doc.text.trim().is_empty() || matches!(source.trim(), "*" | "-" | "+" | "#") {
        // A stream can consist of just the opening fence or a lone marker.
        doc = Document::default();
        doc.push(source);
    } else if doc.text.ends_with('\n') {
        doc.text.pop();
    }
    doc.parts(limit)
}
