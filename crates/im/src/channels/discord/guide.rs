//! What people need to know about Discord itself. Answered without a model.
use crate::i18n::t;
use chrono::{DateTime, Utc};
use serde_json::Value;

/// View Channels, Send Messages, Attach Files, Read Message History, Connect,
/// Speak, Create Public Threads and Send Messages in Threads.
const PERMISSIONS: u64 =
    1 << 10 | 1 << 11 | 1 << 15 | 1 << 16 | 1 << 20 | 1 << 21 | 1 << 35 | 1 << 38;

/// People invite a bot as they invite a friend, but bots cannot follow an
/// invite. A longer message may be about the server behind the link.
pub(super) fn asks_to_be_added(text: &str) -> bool {
    let text = text.trim();
    if text.eq_ignore_ascii_case("/invite") {
        return true;
    }
    let invite = |word: &str| {
        let word = word.trim_start_matches("https://").trim_start_matches("http://");
        let word = word.trim_start_matches("www.");
        ["discord.gg/", "discord.com/invite/", "discordapp.com/invite/"]
            .iter()
            .any(|host| word.strip_prefix(host).is_some_and(|code| !code.is_empty()))
    };
    let (links, rest): (Vec<_>, Vec<_>) = text.split_whitespace().partition(|word| invite(word));
    !links.is_empty() && rest.concat().chars().count() <= 20
}

pub(super) fn how_to_add(bot: &str) -> String {
    let url = format!(
        "https://discord.com/oauth2/authorize?client_id={bot}&scope=bot&permissions={PERMISSIONS}"
    );
    crate::tf!(
        "Bots cannot join through an invite link. To add me to a server:\n1. Open [Add me to a server]({})\n2. Choose the server and select **Authorize**. You need its **Manage Server** permission.\n\nIf Discord says the bot is private, only its owner can add it.",
        "机器人不能通过邀请链接加入服务器。请这样添加我：\n1. 打开 [把我添加到服务器]({})\n2. 选择服务器，点 **授权**。你需要有那个服务器的 **管理服务器** 权限。\n\n如果 Discord 提示这是私有机器人，只有机器人的主人能添加。",
        url
    )
}

/// The channel to greet, if the bot has only just been added. Discord sends the
/// same event for every server each time the bot connects.
pub(super) fn newly_added(server: &Value, now: DateTime<Utc>) -> Option<String> {
    let joined = DateTime::parse_from_rfc3339(server["joined_at"].as_str()?).ok()?;
    let recent = (now - joined.with_timezone(&Utc)).num_seconds().abs() < 60;
    server["system_channel_id"]
        .as_str()
        .filter(|id| recent && super::snowflake(id))
        .map(str::to_owned)
}

pub(super) fn welcome(bot: &str, calls: bool) -> String {
    let me = format!("<@{bot}>");
    let mut text = crate::tf!(
        "👋 I'm here. Only people my owner has allowed can use me.\n• Ask: {} and your question\n• Continue an existing session: {} `/resume`",
        "👋 我来了。只有主人允许的用户可以使用我。\n• 提问：{} 加上你的问题\n• 接着用已有会话：{} `/resume`",
        me,
        me
    );
    if calls {
        text.push_str(&crate::tf!(
            "\n• Transcribe a call: enter a voice channel, then send {} `join` here. Send {} `leave` to stop. The call is recorded, so ask everyone first.",
            "\n• 转写通话：先进入语音频道，再在这里发 {} `join`，结束时发 {} `leave`。通话会录音，请先征得所有人同意。",
            me,
            me
        ));
    }
    text.push_str(t(
        "\nPick my name from the list that appears after you type @.",
        "\n输入 @ 后，请从弹出的列表里选我的名字。",
    ));
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_invite_is_answered_and_a_question_about_it_is_not() {
        for text in [
            "https://discord.gg/2abcDEF",
            " discord.com/invite/abc ",
            "加入我的服务器 https://discord.gg/abc",
            "/invite",
        ] {
            assert!(asks_to_be_added(text), "{text}");
        }
        for text in [
            "",
            "join",
            "https://discord.gg/",
            "https://example.com/discord.gg/abc",
            "Summarise what the community behind https://discord.gg/abc is about",
        ] {
            assert!(!asks_to_be_added(text), "{text}");
        }
        let answer = how_to_add("11");
        assert!(answer.contains("client_id=11&scope=bot&permissions=309240892416)"), "{answer}");
    }

    #[test]
    fn only_a_server_just_joined_is_greeted() {
        let now = Utc::now();
        let server = |ago: i64, channel: Value| {
            json!({"joined_at":(now - chrono::Duration::seconds(ago)).to_rfc3339(),"system_channel_id":channel})
        };
        assert_eq!(newly_added(&server(5, json!("22")), now).as_deref(), Some("22"));
        assert!(newly_added(&server(600, json!("22")), now).is_none());
        assert!(newly_added(&server(5, Value::Null), now).is_none());
        assert!(newly_added(&json!({"id":"12"}), now).is_none());
        assert!(welcome("11", true).contains("<@11> `join`"));
        assert!(!welcome("11", false).contains("join"));
    }
}
