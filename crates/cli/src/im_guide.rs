//! Setup guides for the built-in IM channels, shown by `/im CHANNEL`.

use deepseek_code_core::config::ui_language::text as t;
use deepseek_code_im::channels::slack::SLACK_APP_MANIFEST;

/// One line per channel for the `/im` overview.
pub fn overview() -> String {
    let rows = [
        ("wechat", t("WeChat, scan a QR code", "微信，扫码登录")),
        ("hula", t("HuLa bot on tio-chat-server", "HuLa 自建机器人（tio-chat-server）")),
        (
            "feishu",
            t(
                "Feishu custom app (open.feishu.cn)",
                "飞书企业自建应用（open.feishu.cn）",
            ),
        ),
        (
            "lark",
            t(
                "Lark custom app (open.larksuite.com)",
                "Lark 自建应用（open.larksuite.com）",
            ),
        ),
        (
            "dingtalk",
            t("DingTalk robot or group webhook", "钉钉机器人或群 Webhook"),
        ),
        (
            "telegram",
            t(
                "Telegram bot from @BotFather",
                "Telegram 机器人（@BotFather）",
            ),
        ),
        (
            "slack",
            t("Slack app in Socket Mode", "Slack 应用（Socket Mode）"),
        ),
        ("discord", t("Discord bot (Gateway)", "Discord 机器人（Gateway）")),
        (
            "qq",
            t(
                "QQ bot, scan a QR code with mobile QQ",
                "QQ 机器人，手机 QQ 扫码",
            ),
        ),
    ];
    let mut text = String::from(t("Setup guides:", "接入指引："));
    for (id, summary) in rows {
        text.push_str(&format!("\n  /im {id:<9} {summary}"));
    }
    text.push_str(t(
        "\nAfter logging in, run `dcl im run` in a terminal to start answering messages.",
        "\n登录后在终端运行 `dcl im run` 开始收发消息。",
    ));
    text
}

/// The setup steps for one channel, or `None` for an unknown name.
pub fn guide(channel: &str, extra: &str) -> Option<String> {
    let steps: &str = match channel {
        "hula" => t(
            "HuLa\n  1. Create a bot in HuLa Settings. Set DCL_IM_HULA_TOKEN securely to its one-time token.\n  2. dcl im login hula --server https://chat.example.org\n  3. dcl im run. Only the owner can DM the bot or mention/reply to it in an authorized group. Text only. Group replies are public to the group.",
            "HuLa\n  1. 在 HuLa 设置中创建机器人，将仅显示一次的令牌安全地设为 DCL_IM_HULA_TOKEN。\n  2. dcl im login hula --server https://chat.example.org\n  3. dcl im run。仅创建者可以私聊或在授权群中 @、回复机器人。仅支持文本，群内回复对全群可见。",
        ),
        "wechat" => t(
            "WeChat (iLink)
  1. dcl im login wechat [--name ALIAS]
     Scan the QR code with WeChat on your phone and confirm.
  2. dcl im run
  3. Send /help to the bot in WeChat.",
            "微信（iLink）
  1. dcl im login wechat [--name 备注名]
     用手机微信扫描终端里的二维码并确认。
  2. dcl im run
  3. 在微信里给机器人发送 /help。",
        ),
        "feishu" | "lark" => {
            return Some(if channel == "feishu" {
                feishu_guide("Feishu", "飞书", "https://open.feishu.cn/app", "feishu")
            } else {
                feishu_guide("Lark", "Lark", "https://open.larksuite.com/app", "lark")
            })
        }
        "dingtalk" => t(
            "DingTalk
  Robot (private chat and direct sends):
  1. On https://open-dev.dingtalk.com create an internal app and add the Robot feature.
  2. Copy its AppKey, AppSecret and RobotCode.
  3. dcl im login dingtalk --app-id APPKEY --app-secret APPSECRET --robot-code ROBOTCODE
  Group webhook (notifications only):
     dcl im login dingtalk --webhook-url \"https://oapi.dingtalk.com/robot/send?access_token=...\"",
            "钉钉
  企业内部机器人（私聊与单发）：
  1. 在 https://open-dev.dingtalk.com 创建企业内部应用并添加机器人能力。
  2. 复制 AppKey、AppSecret 和 RobotCode。
  3. dcl im login dingtalk --app-id APPKEY --app-secret APPSECRET --robot-code ROBOTCODE
  自定义群机器人 Webhook（仅推送通知）：
     dcl im login dingtalk --webhook-url \"https://oapi.dingtalk.com/robot/send?access_token=...\"",
        ),
        "telegram" => t(
            "Telegram
  1. In Telegram, message @BotFather, send /newbot and follow the prompts.
  2. Copy the bot token (123456789:AA...) and the bot username.
  3. dcl im login telegram --token TOKEN --robot-code BOT_USERNAME
  4. dcl im run, then message the bot. For group attachments, include @BOT_USERNAME
     in the caption. Albums are grouped by sender and conversation.",
            "Telegram
  1. 在 Telegram 里给 @BotFather 发送 /newbot，按提示创建机器人。
  2. 复制 Bot Token（123456789:AA...）和机器人用户名。
  3. dcl im login telegram --token TOKEN --robot-code 机器人用户名
  4. dcl im run，然后给机器人发消息。群内发附件须在说明中提及正确的 @机器人用户名。
     同一发送者在同一会话中的同一相册合并处理。",
        ),
        "discord" => t(
            "Discord (Gateway, no public callback URL)
  1. https://discord.com/developers/applications → New Application → Bot.
     Enable Message Content Intent and save. Leave Interactions Endpoint URL empty.
  2. OAuth2 URL Generator: scope bot, View Channels, Send Messages, Send Messages in Threads,
     Attach Files, Read Message History (274878008320). Open the link to invite the bot.
     Voice adds only Connect and Speak (274881154048); no Administrator or Create Threads.
  3. Run dcl im allow discord <your user ID> first (without a list everyone may use the bot).
     Run dcl im login discord and paste the Bot Token at the hidden prompt, never in arguments.
  4. dcl im run. DM the bot or @mention it in a channel or thread. Uploads: one file ≤10 MiB.
  5. Optional discord-voice build (off by default): dcl voice-config local --model tinyasr.
     With consent, join voice and send @bot join in an existing thread. Explicit allowlist
     required. Recording starts after the public notice. Stop with @bot leave.
     After dcl phone setup, listed users can also ask aloud: "Hey assistant, …" (dcl im voice).",
            "Discord（Gateway，无需公网回调）
  1. https://discord.com/developers/applications → New Application → Bot。
     开启 Message Content Intent 并保存。Interactions Endpoint URL 留空。
  2. OAuth2 URL Generator 选 bot，勾选查看频道、发消息、线程中发消息、附件、读历史
     （274878008320）。打开生成的链接邀请机器人。语音只额外需要连接（Connect）和说话（Speak），
     合计 274881154048，不需要管理员或创建线程权限。
  3. 先运行 dcl im allow discord <你的用户 ID>（未设名单时任何人都能使用机器人）。
     运行 dcl im login discord，在不回显的提示符粘贴 Bot Token，不要放入命令参数。
  4. dcl im run。私聊机器人，或在频道、线程中 @ 它。每次可发一个不超过 10 MiB 的文件。
  5. 可选 discord-voice 构建（默认关闭）：运行 dcl voice-config local --model tinyasr。
     征得同意后，白名单用户进入语音频道，在已有文字线程发送 @机器人 join。
     公开公告后才录音，@机器人 leave 停止。空名单不能入会。
     运行过 dcl phone setup 后，名单内用户还可以出声提问：“助手，……”（dcl im voice）。",
        ),
        "slack" if extra == "manifest" => return Some(SLACK_APP_MANIFEST.trim_end().to_string()),
        "slack" => t(
            "Slack (Socket Mode, no public URL needed)
  1. Open https://api.slack.com/apps?new_app=1, Create an App, Paste a manifest.
     Pick the workspace, then paste the manifest that /im slack manifest prints (YAML tab),
     Next, Create.
  2. Under Install App, install to your workspace and Allow. Copy the
     Bot User OAuth Token (xoxb-...).
  3. Under Basic Information > App-Level Tokens, Generate Token and Scopes,
     add the scope connections:write and copy the token (xapp-...).
  4. Set DCL_IM_SLACK_TOKEN and DCL_IM_SLACK_APP_TOKEN securely, then run dcl im login slack.
     The manifest includes files:read for downloads and files:write for uploads.
     Reinstall and reauthorize existing apps after adding missing bot scopes.
  5. dcl im run, then open the app under Apps in Slack and send it a message.
     Slack keeps messages that start with / for its own commands, so send
     commands as @DeepSeek Code /help. In a channel, /invite the app and
     @mention it. Attach files in DMs (including file_share) or @mention the app
     in a channel (app_mention), including when continuing a thread.",
            "Slack（Socket Mode，无需公网地址）
  1. 打开 https://api.slack.com/apps?new_app=1，点 Create an App，选 Paste a manifest。
     选择工作区，在 YAML 页粘贴 /im slack manifest 输出的清单，点 Next 再点 Create。
  2. 在 Install App 安装到工作区并点 Allow，复制
     Bot User OAuth Token（xoxb-...）。
  3. 在 Basic Information > App-Level Tokens 点 Generate Token and Scopes，
     添加 connections:write 权限，复制生成的令牌（xapp-...）。
  4. 安全设置 DCL_IM_SLACK_TOKEN 和 DCL_IM_SLACK_APP_TOKEN，然后运行 dcl im login slack。
     清单包含机器人权限 files:read（接收附件）和 files:write（发送附件）。
     旧应用补齐权限后请重新安装到工作区并重新授权。
  5. dcl im run，然后在 Slack 的 Apps 下打开应用给它发消息。
     Slack 会拦截以 / 开头的消息，指令请这样发：@DeepSeek Code /help。
     私信可直接发附件（含 file_share）。频道先 /invite 应用，发附件时 @ 它（app_mention），
     话题中继续 @ 它会沿用原会话。",
        ),
        "qq" => t(
            "QQ (QQ Open Platform bot)
  1. dcl im login qq [--name ALIAS]
     Scan the QR code with mobile QQ and confirm; this creates a bot bound to you.
     For an existing bot from https://q.qq.com, set DCL_IM_QQ_APP_SECRET securely,
     then run dcl im login qq --app-id APPID.
  2. dcl im run, then message the bot in QQ. In a group, add the bot and @ it.
  C2C and GROUP_AT attachments require a usable official CDN URL from the QQ gateway.
  Within 60 minutes QQ accepts 4 replies per private message or 5 per group @mention.
  ImNotify can send one file up to 200 MiB. An optional comment is a second message.
  A queued notification waits for another message in the same chat.",
            "QQ（QQ 开放平台机器人）
  1. dcl im login qq [--name 备注名]
     用手机 QQ 扫码并确认，会创建一个绑定到你的机器人。
     使用 https://q.qq.com 上已有的机器人时，先安全设置 DCL_IM_QQ_APP_SECRET，
     再运行 dcl im login qq --app-id APPID。
  2. dcl im run，然后在 QQ 里给机器人发消息。群聊中先把机器人拉进群，再 @ 它。
  私聊（C2C）和群 @（GROUP_AT）仅接收 QQ 网关提供可用官方 CDN 地址的附件。
  60 分钟内，每条私聊消息最多回复 4 条，每条群聊 @ 消息最多回复 5 条。
  ImNotify 每次可发一个不超过 200 MiB 的文件，说明文字另占一条消息。
  待发通知会在同一聊天收到新消息时尝试补发。",
        ),
        _ => return None,
    };
    let mut text = steps.to_string();
    if matches!(channel, "telegram" | "slack" | "discord" | "qq") {
        text.push_str(t(
            "\n  Incoming attachments: optional text, first 10 files, any size that fits
  on the disk (Telegram: 20 MB each).
  Downloads start after allowed_senders and mention checks. Redirects are refused.
  Limits and failures are reported. Text is kept, not run as a slash command.
  Saved under <data-dir>/data/im/<session-id>/attachments. Images depend on vision/OCR
  and input budget. Audio uses native model support or configured dcl voice-config
  transcription, otherwise just a path. Videos and other files get paths only.",
            "\n  接收附件：可带或不带文字，每批取前 10 个，大小不限，磁盘空间不足时拒收（Telegram 单件 20 MB）。
  先检查 allowed_senders 和群聊提及，再下载，不跟随跳转。超限或失败会提示，文字保留且不执行斜线指令。
  保存到 <数据目录>/data/im/<会话 ID>/attachments。图片按视觉/OCR 能力和输入预算处理。
  音频用模型原生能力或已配置的 dcl voice-config 转写服务，否则只提供路径。视频和其他文件只提供路径。",
        ));
    }
    Some(text)
}

fn feishu_guide(name_en: &str, name_zh: &str, console: &str, id: &str) -> String {
    if deepseek_code_core::config::ui_language::is_chinese() {
        format!(
            "{name_zh}
  1. 在 {console} 创建企业自建应用，添加机器人（Bot）能力。
  2. 权限管理中添加 im:message.p2p_msg:readonly 和 im:message:send_as_bot；
     群内 @ 还需要 im:message.group_at_msg:readonly。
  3. dcl im login {id} --app-id APP_ID --app-secret APP_SECRET
  4. 事件与回调中选择长连接接收事件，添加 im.message.receive_v1。
  5. 创建版本并发布，然后运行 dcl im run，在{name_zh}里给机器人发 /help。"
        )
    } else {
        format!(
            "{name_en}
  1. On {console} create a custom app and add the Bot feature.
  2. Under Permissions & Scopes add im:message.p2p_msg:readonly and im:message:send_as_bot;
     group @mentions also need im:message.group_at_msg:readonly.
  3. dcl im login {id} --app-id APP_ID --app-secret APP_SECRET
  4. Under Events & Callbacks choose the persistent connection and add im.message.receive_v1.
  5. Create and publish a version, run dcl im run, then send /help to the bot in {name_en}."
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepseek_code_im::channels::BUILTIN_CHANNELS;

    #[test]
    fn every_builtin_channel_has_a_guide_and_an_overview_row() {
        let overview = overview();
        for id in BUILTIN_CHANNELS {
            let guide = guide(id, "").unwrap_or_else(|| panic!("{id} has no guide"));
            assert!(
                guide.contains(&format!("dcl im login {id}")),
                "{id}: {guide}"
            );
            assert!(overview.contains(&format!("/im {id}")), "{id}");
        }
        assert!(guide("matrix", "").is_none());
    }

    #[test]
    fn slack_manifest_is_printable() {
        let manifest = guide("slack", "manifest").unwrap();
        assert!(manifest.contains("socket_mode_enabled: true"));
        assert!(manifest.contains("- files:read"));
        assert!(manifest.contains("- files:write"));
        let steps = guide("slack", "").unwrap();
        assert!(steps.contains("/im slack manifest"));
        assert!(steps.contains("files:read"));
        assert!(steps.contains("files:write"));
    }
}
