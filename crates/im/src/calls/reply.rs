//! Model text to short spoken clauses. Shared by telephone calls and group calls.
use crate::agent_port::{AgentPort, AgentTurnEvent, CallRequest, CallSession};
use anyhow::{bail, ensure};
use futures::StreamExt;
use regex::Regex;
use std::sync::LazyLock;
use tokio::sync::mpsc;
use tokio::time::{sleep_until, Duration, Instant};

fn chinese_number(word: &str, year: bool) -> String {
    const DIGITS: [char; 10] = ['零', '一', '二', '三', '四', '五', '六', '七', '八', '九'];
    let digit = |b: u8| DIGITS[(b - b'0') as usize];
    let (whole, fraction) = word.split_once('.').unwrap_or((word, ""));
    let mut result = String::new();
    if year || whole.len() > 4 || whole.starts_with('0') {
        result.extend(whole.bytes().map(digit));
    } else {
        let mut zero = false;
        for (i, b) in whole.bytes().enumerate() {
            let power = whole.len() - i - 1;
            if b == b'0' {
                zero = true;
                continue;
            }
            if zero {
                result.push('零');
                zero = false;
            }
            if !(power == 1 && b == b'1' && i == 0) {
                result.push(digit(b));
            }
            if power > 0 {
                result.push(['十', '百', '千'][power - 1]);
            }
        }
    }
    if !fraction.is_empty() {
        result.push('点');
        result.extend(fraction.bytes().map(digit));
    }
    result
}

fn spoken(text: &str, zh: bool) -> String {
    static LINKS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:[a-z]+://|www\.|[a-z0-9-]+\.[a-z]{2,})[^\s，。！？]*").unwrap()
    });
    static WORDS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[A-Za-z]+|[0-9]+(?:\.[0-9]+)?").unwrap());
    let text = LINKS
        .replace_all(text, "")
        .replace(['*', '_', '#', '~', '[', ']', '(', ')', '>', '|'], " ");
    let text = if zh {
        WORDS
            .replace_all(&text, |caps: &regex::Captures| {
                let word = &caps[0];
                if word.as_bytes()[0].is_ascii_digit() {
                    let year = caps
                        .get(0)
                        .is_some_and(|m| text[m.end()..].starts_with('年'));
                    chinese_number(word, year)
                } else {
                    format!(" {word} ")
                }
            })
            .into_owned()
    } else {
        text
    };
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How a voice wants the text of an answer.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pieces {
    /// Sentences in one piece, and short ones together. It sounds better, if
    /// the voice is fast enough.
    pub whole: bool,
    /// Words it can say at once. An answer that begins with one is split there.
    pub openers: &'static [&'static str],
}

impl Pieces {
    /// Asks for an answer that can be heard at once, while the rest of it is
    /// still being spoken.
    pub fn beginning(&self, zh: bool) -> Option<String> {
        let openers = self.openers.iter().filter(|o| o.is_ascii() != zh);
        let openers: Vec<_> = openers.map(|o| format!("\"{o}\"")).collect();
        (!openers.is_empty()).then(|| {
            format!(
                "begin with the one of these that fits best, then a comma and the answer, and vary them: {}",
                openers.join(" ")
            )
        })
    }
}

/// Letters only, to compare what is written in different ways.
pub fn plain(text: &str) -> String {
    let letters = text.chars().filter(|c| c.is_alphanumeric());
    letters.flat_map(char::to_lowercase).collect()
}

/// Cuts an answer into pieces to speak while it is being written.
#[derive(Default)]
pub struct Clauses {
    pending: String,
    code: bool,
    first: bool,
    pieces: Pieces,
}

/// Speech of about two seconds: enough to have the next sentence ready.
const SENTENCE: usize = 24;

fn width(text: &str) -> usize {
    text.chars().map(|c| if c.is_ascii() { 1 } else { 3 }).sum()
}

impl Clauses {
    pub fn new(pieces: Pieces) -> Self {
        Self {
            pieces,
            ..Default::default()
        }
    }

    pub fn push(&mut self, delta: &str, zh: bool) -> Vec<String> {
        let mut out = vec![];
        for c in delta.chars() {
            if c == '`' {
                self.code = !self.code;
                continue;
            }
            if self.code {
                continue;
            }
            let period = self.pending.ends_with('.') && c.is_whitespace();
            self.pending.push(c);
            if self.pending.len() > 2048 {
                self.pending.clear();
            }
            // Do not split the query or fragment away from a URL: both must
            // be removed together, even when they span multiple deltas.
            if matches!(c, '?' | '!' | ',' | ';')
                && self
                    .pending
                    .split_whitespace()
                    .last()
                    .is_some_and(|w| w.contains("://") || w.contains('.'))
            {
                continue;
            }
            let sentence = period || matches!(c, '。' | '！' | '？' | '!' | '?' | '；' | ';');
            let opener = !self.first
                && matches!(c, ',' | '.' | '!' | '，' | '。' | '！')
                && self
                    .pieces
                    .openers
                    .iter()
                    .any(|o| plain(o) == plain(&self.pending));
            if c == '\n'
                || opener
                || (sentence && (!self.pieces.whole || width(&self.pending) >= SENTENCE))
                || (!self.pieces.whole
                    && !self.first
                    && matches!(c, ',' | '，')
                    && self.pending.chars().count() >= 5)
            {
                let s = spoken(&std::mem::take(&mut self.pending), zh);
                if !s.is_empty() {
                    out.push(s);
                    self.first = true;
                }
            }
        }
        out
    }
}

impl Clauses {
    /// What is left of the text before a tool runs. The model may stop in the
    /// middle of a sentence there, which would run into the answer.
    pub fn interrupt(&mut self, zh: bool) -> Vec<String> {
        let end = |c: char| matches!(c, '.' | '!' | '?' | '。' | '！' | '？');
        let whole = self.pending.rfind(end);
        let keep = whole.map_or(0, |at| {
            at + self.pending[at..].chars().next().map_or(0, char::len_utf8)
        });
        self.pending.truncate(keep);
        self.push("\n", zh)
    }
}

pub fn greeting(text: &str, zh: bool) -> String {
    Clauses::default()
        .push(&format!("{text}\n"), zh)
        .join(if zh { "" } else { " " })
}

/// Said while a tool runs: first, and again.
pub const NOTICES: [[&str; 2]; 2] = [
    ["One moment, please.", "请稍等。"],
    ["Still looking.", "还在查，请稍等。"],
];
/// Said when a person seems to have spoken, but no sound of it arrived.
pub const UNHEARD: [&str; 2] = [
    "Sorry, I didn't hear that. Could you say it again?",
    "抱歉，我没听到，请再说一遍。",
];
/// Silence after a notice before the next one.
const AGAIN: Duration = Duration::from_secs(8);
const MAX_NOTICES: usize = 3;

/// Streams one answer as clauses that can be spoken. `token` runs once, when
/// the model starts to write. Dropping the future cancels the model.
pub async fn generate(
    host: &dyn AgentPort,
    session: &CallSession,
    request: CallRequest,
    zh: bool,
    pieces: Pieces,
    text: &mpsc::Sender<String>,
    mut token: impl FnMut() + Send,
) -> anyhow::Result<()> {
    let mut stream = host.call_turn(session, request).await?;
    let mut clauses = Clauses {
        pieces,
        ..Default::default()
    };
    let mut first = true;
    let mut waiting = None;
    let mut announced = 0;
    let mut size = 0;
    // Whether more than an opener was said before the tool.
    let mut told = false;
    loop {
        let event = tokio::select! {
            e = stream.next() => e,
            _ = async { if let Some(at) = waiting { sleep_until(at).await } }, if waiting.is_some() => {
                let notice = NOTICES[usize::from(announced > 0)][usize::from(zh)];
                text.send(notice.into()).await?;
                announced += 1;
                waiting = (announced < MAX_NOTICES).then(|| Instant::now() + AGAIN);
                continue;
            }
        };
        match event {
            Some(AgentTurnEvent::TextDelta(s)) if !s.is_empty() => {
                waiting = None;
                if std::mem::take(&mut first) {
                    token();
                }
                size += s.len();
                if size > 4096 {
                    break;
                }
                for clause in clauses.push(&s, zh) {
                    told |= width(&clause) >= SENTENCE;
                    text.send(clause).await?;
                }
            }
            // Include the provider round trip after a fast lookup.
            Some(AgentTurnEvent::ToolStarted { tool_name, .. }) => {
                for clause in clauses.interrupt(zh) {
                    told |= width(&clause) >= SENTENCE;
                    text.send(clause).await?;
                }
                if announced == 0 {
                    // A web search always takes seconds.
                    let delay = match tool_name.as_str() {
                        _ if told => AGAIN,
                        "WebSearch" => Duration::ZERO,
                        _ => Duration::from_secs(2),
                    };
                    waiting.get_or_insert_with(|| Instant::now() + delay);
                }
            }
            Some(
                AgentTurnEvent::ApprovalRequested { .. }
                | AgentTurnEvent::QuestionRequested { .. }
                | AgentTurnEvent::RestartRequested { .. }
                | AgentTurnEvent::TurnFailed { .. },
            ) => bail!("turn refused"),
            Some(AgentTurnEvent::TurnCompleted { .. }) | None => break,
            _ => (),
        }
    }
    for clause in clauses.push("\n", zh) {
        text.send(clause).await?;
    }
    ensure!(clauses.first, "empty response");
    Ok(())
}

pub fn apology(zh: bool) -> &'static str {
    if zh {
        "抱歉，我暂时无法回答。"
    } else {
        "Sorry, I can't answer that right now."
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn whole_sentences_are_not_cut_at_commas() {
        let mut c = Clauses {
            pieces: Pieces {
                whole: true,
                openers: &["Sure", "好的"],
            },
            ..Default::default()
        };
        assert!(c.push("Yes. Well, it opens at ten", false).is_empty());
        assert_eq!(
            c.push(", on Mondays. Then", false),
            ["Yes. Well, it opens at ten, on Mondays."]
        );
        assert_eq!(c.push("\n", false), ["Then"]);
        assert_eq!(c.push("好的，今天下午会下雨。", true).len(), 1);
    }

    #[test]
    fn unfinished_text_before_a_tool_is_not_joined_to_the_answer() {
        let mut c = Clauses::default();
        assert!(c.push("Let me check that for", false).is_empty());
        assert!(c.interrupt(false).is_empty());
        assert_eq!(c.push("It is warm.\n", false), ["It is warm."]);
        c.push("好的。我查一下天气。今天", true);
        assert!(c.interrupt(true).is_empty());
        c.pieces.whole = true;
        assert!(c.push("I look. Then", false).is_empty());
        assert_eq!(c.interrupt(false), ["I look."]);
    }

    #[test]
    fn an_opener_is_spoken_at_once_but_only_in_front() {
        let pieces = Pieces {
            whole: true,
            openers: &["Sure", "Got it", "好的"],
        };
        let clauses = || Clauses {
            pieces,
            ..Default::default()
        };
        let mut c = clauses();
        assert!(c.push("Got", false).is_empty());
        assert_eq!(c.push(" it, noodles in town. Sure, I", false), ["Got it,"]);
        assert_eq!(c.push("\n", false), ["noodles in town. Sure, I"]);
        assert_eq!(clauses().push("好的，我来查。", true), ["好的，"]);
        assert!(clauses().push("Surely, that is so", false).is_empty());
    }

    #[test]
    fn never_speak_code_or_urls_across_deltas() {
        let mut c = Clauses::default();
        assert!(c.push("`echo ", true).is_empty());
        let result = c.push("123` **请用Rust** 1.2。 https://example.test/ok\n", true);
        assert_eq!(result, ["请用 Rust 一点二。"]);
        assert_eq!(
            greeting("2027年订12个USB，105.5元，电话5550100。", true),
            "二零二七年订十二个 USB ，一百零五点五元，电话五五五零一零零。"
        );
        assert_eq!(
            greeting("See https://example.test/p?q=test now.", false),
            "See now."
        );
    }
}
