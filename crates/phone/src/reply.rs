use crate::speech::{Playback, Speech};
use crate::Line;
use deepseek_code_im::agent_port::{AgentPort, CallRequest, CallSession};
pub use deepseek_code_im::calls::reply::greeting;
use deepseek_code_im::calls::reply::{apology, generate, Pieces};
use std::sync::Arc;
use tokio::{
    sync::mpsc,
    time::{timeout, Duration},
};
use tokio_util::sync::CancellationToken;

pub fn disclosure(line: &Line) -> String {
    let mut text = match (line.language.as_str(), line.record) {
        ("zh", true) => "您好，我是人工智能助手。本次通话将录音并转写。",
        ("zh", false) => "您好，我是人工智能助手。本次通话将转写，不录音。",
        (_, true) => "Hello, I'm an AI assistant. This call is recorded and transcribed.",
        (_, false) => "Hello, I'm an AI assistant. This call is transcribed, but not recorded.",
    }
    .to_owned();
    if let Some(company) = line.recognition.company() {
        text.push_str(&if line.language == "zh" {
            format!("您的语音会发送给 {company} 转写。")
        } else {
            format!(" Your speech is sent to {company} for transcription.")
        });
    }
    text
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
        pieces: Pieces,
    ) -> Self {
        let zh = lang == "zh";
        let (reply, text, tx) = Self::start(speech, lang.to_owned());
        let cancel = reply.model.clone();
        tokio::spawn(async move {
            let generate = generate(host.as_ref(), &session, request, zh, pieces, &text, || {
                let _ = tx.try_send(Playback::Token);
            });
            tokio::select! {
                _=cancel.cancelled()=>(),
                r=timeout(Duration::from_secs(30),generate)=>if !matches!(r,Ok(Ok(()))) {
                    if r.is_err() { eprintln!("[phone] model turn timed out"); }
                    let _=text.send(apology(zh).into()).await;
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
    fn a_goodbye_is_a_whole_word() {
        assert!(goodbye("Goodbye!"));
        assert!(!goodbye("standby"));
    }
}
