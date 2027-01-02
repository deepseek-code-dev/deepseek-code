use crate::speech::{Playback, Speech};
use crate::Line;
use anyhow::bail;
use deepseek_code_im::agent_port::{AgentPort, AgentTurnEvent, CallRequest, CallSession};
use futures::StreamExt;
use regex::Regex;
use std::sync::{Arc, LazyLock};
use tokio::{
    sync::mpsc,
    time::{timeout, Duration},
};
use tokio_util::sync::CancellationToken;

pub fn disclosure(line: &Line) -> String {
    match (line.language.as_str(), line.record) {
        ("zh", true) => "您好，我是人工智能助手。本次通话将录音并转写。",
        ("zh", false) => "您好，我是人工智能助手。本次通话将转写，不录音。",
        (_, true) => "Hello, I'm an AI assistant. This call is recorded and transcribed.",
        (_, false) => "Hello, I'm an AI assistant. This call is transcribed, but not recorded.",
    }
    .to_owned()
}

pub fn goodbye(text: &str) -> bool {
    let text = text
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    [
        "再见", "拜拜", "挂了", "goodbye", "bye", "bye bye", "hang up",
    ]
    .iter()
    .any(|s| text == *s || text.ends_with(&format!(" {s}")) || (!s.is_ascii() && text.ends_with(s)))
}

pub fn farewell(zh: bool) -> String {
    if zh {
        "谢谢您的来电，再见。"
    } else {
        "Thank you. Goodbye."
    }
    .into()
}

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

#[derive(Default)]
struct Clauses {
    pending: String,
    code: bool,
    first: bool,
}
impl Clauses {
    fn push(&mut self, delta: &str, zh: bool) -> Vec<String> {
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
            if period
                || matches!(c, '。' | '！' | '？' | '!' | '?' | '\n' | '；' | ';')
                || (!self.first && matches!(c, ',' | '，') && self.pending.chars().count() >= 5)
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

pub fn greeting(text: &str, zh: bool) -> String {
    Clauses::default()
        .push(&format!("{text}\n"), zh)
        .join(if zh { "" } else { " " })
}

pub struct Reply {
    pub rx: mpsc::Receiver<Playback>,
    tts: CancellationToken,
    model: CancellationToken,
}

impl Drop for Reply {
    fn drop(&mut self) {
        // The entire audio queue belongs to this reply, not the next one.
        self.rx.close();
        while self.rx.try_recv().is_ok() {}
        self.tts.cancel();
        self.model.cancel();
    }
}

impl Reply {
    fn start(
        speech: Arc<dyn Speech>,
        lang: String,
    ) -> (Self, mpsc::Sender<String>, mpsc::Sender<Playback>) {
        // Ten seconds: speech made ahead of playback covers a later slow moment.
        let (send, rx) = mpsc::channel(500);
        let (text, mut clauses) = mpsc::channel::<String>(6);
        let reply = Self {
            rx,
            tts: CancellationToken::new(),
            model: CancellationToken::new(),
        };
        let cancel = reply.tts.clone();
        let tx = send.clone();
        tokio::spawn(async move {
            while let Some(s) = clauses.recv().await {
                if cancel.is_cancelled() || speech.speak(&s, &lang, &tx, &cancel).await.is_err() {
                    return;
                }
                if tx.send(Playback::Played(s)).await.is_err() {
                    return;
                }
            }
            let _ = tx.send(Playback::Done).await;
        });
        (reply, text, send)
    }
    pub fn say(speech: Arc<dyn Speech>, lang: &str, lines: Vec<String>) -> Self {
        let (reply, text, _) = Self::start(speech, lang.to_owned());
        for s in lines {
            if !s.is_empty() {
                let _ = text.try_send(s);
            }
        }
        reply
    }
    pub fn answer(
        speech: Arc<dyn Speech>,
        lang: &str,
        host: Arc<dyn AgentPort>,
        session: Arc<CallSession>,
        request: CallRequest,
    ) -> Self {
        let zh = lang == "zh";
        let (reply, text, tx) = Self::start(speech, lang.to_owned());
        let cancel = reply.model.clone();
        tokio::spawn(async move {
            let generate = async {
                let mut stream = host.call_turn(&session, request).await?;
                let mut clauses = Clauses::default();
                let mut first = true;
                let mut waiting = None;
                let mut announced = false;
                let mut size = 0;
                loop {
                    let event = tokio::select! {
                        e = stream.next()=>e,
                        _ = async { if let Some(deadline) = waiting { tokio::time::sleep_until(deadline).await; } }, if waiting.is_some()=>{
                            text.send(if zh {"请稍等。"} else {"One moment, please."}.into()).await?;
                            announced=true; waiting=None;continue
                        }
                    };
                    match event {
                        Some(AgentTurnEvent::TextDelta(s)) if !s.is_empty() => {
                            waiting = None;
                            if first {
                                tx.send(Playback::Token).await?;
                                first = false;
                            }
                            size += s.len();
                            if size > 4096 {
                                break;
                            }
                            for clause in clauses.push(&s, zh) {
                                text.send(clause).await?;
                            }
                        }
                        // Include the provider round trip after a fast lookup.
                        Some(AgentTurnEvent::ToolStarted { .. }) if !announced => {
                            waiting.get_or_insert_with(|| {
                                tokio::time::Instant::now() + Duration::from_secs(2)
                            });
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
                anyhow::ensure!(clauses.first, "empty response");
                Ok::<(), anyhow::Error>(())
            };
            tokio::select! {
                _=cancel.cancelled()=>(),
                r=timeout(Duration::from_secs(30),generate)=>if !matches!(r,Ok(Ok(()))) {
                    if r.is_err() { eprintln!("[phone] model turn timed out"); }
                    let _=text.send(if zh {"抱歉，我暂时无法回答。"}else{"Sorry, I can't answer that right now."}.into()).await;
                }
            }
        });
        reply
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert!(goodbye("Goodbye!"));
        assert!(!goodbye("standby"));
    }
}
