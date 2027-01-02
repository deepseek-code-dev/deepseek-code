//! CLI commands for built-in IM channels (`dcl im login|run|restart|status|disconnect`).
//!
//! Shares `<data_dir>/state/im/state.json` with Desktop (`dcd`) and `dc-server`,
//! so logging in via `dcl im login wechat` works seamlessly across all hosts.

use crate::args::ImCommands;
use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use deepseek_code_core::config::ui_language::{is_chinese, text as t};
use deepseek_code_core::db::conversation_repo::WorkspaceMode;
use deepseek_code_core::db::session_store::{Projects, Stores};
use deepseek_code_core::native_engine::engine_core::ChatRequest;
use deepseek_code_core::native_engine::provider_manager::ProviderManager;
use deepseek_code_core::native_engine::tool_loop::EngineEvent;
use deepseek_code_core::mcp::{McpServerManager, McpToolRegistry};
use deepseek_code_core::native_engine::NativeEngine;
use deepseek_code_core::permissions::{AuditLogger, PermissionManager, PermissionMode};
use deepseek_code_core::runtime::{self, RuntimePaths};
use deepseek_code_core::services::{chat_commands, chat_turns};
use deepseek_code_core::cache::FileCache;
use deepseek_code_im::agent_port::{
    AgentPort, AgentTurnEvent, BackgroundWork, ImRestartRequest, ModelCatalog, ModelInfo, ModelSelection,
    PermissionDecision, PermissionModeView, PromptInput, QuestionAnswer, RestartSupport,
    SessionSummary, WorkspaceInfo,
};
use deepseek_code_im::calls::Recognition;
use deepseek_code_speech_services::{DeepSeek, OpenAi, SpeechService};
use deepseek_code_im::channel::{AuthState, ImChannel};
use deepseek_code_im::channels::dingtalk::{DingTalkAccount, DingTalkChannel};
use deepseek_code_im::channels::discord::DiscordChannel;
use deepseek_code_im::channels::hula::HulaChannel;
use deepseek_code_im::channels::feishu::{FeishuAccount, FeishuChannel};
use deepseek_code_im::channels::qq::QqChannel;
use deepseek_code_im::channels::slack::SlackChannel;
use deepseek_code_im::channels::{is_builtin, normalize_channel_id, BUILTIN_CHANNELS};
use deepseek_code_im::channels::telegram::{TelegramAccount, TelegramChannel};
use deepseek_code_im::channels::wechat::{render_qr_terminal, WeChatChannel};
use deepseek_code_im::hub::ImHub;
use deepseek_code_im::ownership;
use deepseek_code_im::state::{AccountRecord, ImStateStore};
use deepseek_code_im::{ImError, ImResult};
use futures::stream::BoxStream;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;

/// Resolve `<data_dir>/state/im` and transparently migrate any legacy `<data_dir>/im/state.json`.
pub(crate) fn resolve_im_dir(paths: &RuntimePaths) -> PathBuf {
    let target = paths.layout().state_root().join("im");
    let legacy = paths.data_dir.join("im");
    let legacy_state = legacy.join("state.json");
    let target_state = target.join("state.json");
    if legacy_state.exists() && !target_state.exists() {
        let _ = std::fs::create_dir_all(&target);
        if std::fs::rename(&legacy_state, &target_state).is_ok() {
            let _ = std::fs::remove_dir(&legacy);
        }
    }
    target
}

pub async fn run(paths: &RuntimePaths, action: &ImCommands) -> Result<()> {
    deepseek_code_im::i18n::set_language_source(deepseek_code_core::config::ui_language::is_chinese);
    let result = run_command(paths, action).await;
    if matches!(action, ImCommands::Login { .. }) {
        return result.map_err(|err| anyhow::anyhow!("{err:#}\n{}", t(
            "After correcting the error, retry login. If you already have configured accounts, you can still run `dcl im run` to listen for them.",
            "请修正错误后重新登录。如已有其他配置好的账号，仍可运行 `dcl im run` 监听这些账号的消息。"
        )));
    }
    result
}

/// A login secret from its flag, else from the channel's own variable such as
/// `DCL_IM_LARK_APP_SECRET`.
fn or_channel_env(flag: &Option<String>, channel: &str, name: &str) -> Option<String> {
    flag.clone().or_else(|| {
        std::env::var(format!("DCL_IM_{}_{name}", channel.to_uppercase()))
            .ok()
            .filter(|value| !value.trim().is_empty())
    })
}

fn configured_providers(
    paths: &RuntimePaths,
    config: &deepseek_code_core::config::AppConfig,
) -> ProviderManager {
    ProviderManager::in_memory(
        config.providers.iter().map(runtime::provider_from_config).collect(),
        paths.layout().config_file("providers.json"),
    )
}

/// The speech services take the keys of the companies' own APIs.
pub(crate) fn speech_services(paths: &RuntimePaths) -> [(Recognition, Arc<dyn SpeechService>); 2] {
    [
        (Recognition::DeepSeek, Arc::new(DeepSeek::new(provider_key(paths, "api.deepseek.com")))),
        (Recognition::OpenAi, Arc::new(openai(paths))),
    ]
}

pub(crate) fn openai(paths: &RuntimePaths) -> OpenAi {
    let settings = paths.clone();
    OpenAi::new(provider_key(paths, "api.openai.com")).with_models(move || crate::speech_models::load(&settings))
}

/// Checks that these settings have the API key they need.
pub(crate) fn chosen_speech(paths: &RuntimePaths, voice: Option<&str>, recognition: Option<&str>) -> Result<Option<Recognition>> {
    let recognition = recognition.map(|name| match name {
        "deepseek" => Recognition::DeepSeek,
        "openai" => Recognition::OpenAi,
        _ => Recognition::Local,
    });
    for (setting, service) in speech_services(paths) {
        let chosen = recognition == Some(setting) || voice.is_some_and(|v| service.voices().contains(&v));
        if chosen && !service.ready() {
            let name = service.name();
            bail!("{name}'s speech services need an enabled provider for api.{}.com with an API key.", name.to_lowercase());
        }
    }
    Ok(recognition)
}

fn provider_key(paths: &RuntimePaths, service: &'static str) -> impl Fn() -> Option<String> + Send + Sync + 'static {
    let paths = paths.clone();
    move || {
        let config = paths.read_config().unwrap_or_default();
        let providers = configured_providers(&paths, &config);
        let found = providers.list_providers().iter().find(|p| {
            let host = reqwest::Url::parse(&p.base_url).ok().and_then(|url| url.host_str().map(str::to_owned));
            p.enabled && !p.api_key.trim().is_empty() && host.as_deref() == Some(service)
        })
        .map(|p| p.api_key.trim().to_owned());
        found
    }
}

fn known_model(paths: &RuntimePaths, model: &str) -> Result<()> {
    let Some((provider, id)) = model.split_once("::") else {
        bail!("Name the model as PROVIDER::MODEL.");
    };
    let config = paths.read_config().unwrap_or_default();
    if configured_providers(paths, &config).resolve_selected(provider, id).is_none() {
        bail!("Model '{model}' is not set up. Use a provider and model from /model.");
    }
    Ok(())
}

async fn run_command(paths: &RuntimePaths, action: &ImCommands) -> Result<()> {
    let im_dir = resolve_im_dir(paths);
    let state = Arc::new(ImStateStore::open(im_dir.join("state.json"))?);
    let media_dir = im_dir.join("media");

    match action {
        ImCommands::Login {
            channel,
            server,
            app_id,
            app_secret,
            token,
            app_token,
            robot_code,
            webhook_url,
            name,
        } => {
            let ch = normalize_channel_id(channel);
            // The app secret's variable only counts next to --app-id: `dcl im
            // login qq` without one scans a QR code, dingtalk may use a webhook.
            let app_secret = &if app_id.is_some() {
                or_channel_env(app_secret, &ch, "APP_SECRET")
            } else {
                app_secret.clone()
            };
            if ch == "discord" && (token.is_some() || app_token.is_some() || app_secret.is_some()) {
                bail!("{}", t(
                    "Discord: enter the Bot Token at the hidden prompt or via stdin, not as an argument.",
                    "Discord：请在隐藏提示符下输入 Bot Token 或使用标准输入，不要用命令行参数。"
                ));
            }
            let token = &or_channel_env(token, &ch, "TOKEN");
            let app_token = &or_channel_env(app_token, &ch, "APP_TOKEN");
            let required = |value: &Option<String>, flag: &str| {
                value.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
                    .ok_or_else(|| anyhow::anyhow!("{ch}: {} {flag}", t("missing", "缺少参数")))
            };
            match ch.as_str() {
                "hula" => {
                    HulaChannel::new(state.clone())?
                        .login(&required(server, "--server")?, &required(token, "DCL_IM_HULA_TOKEN")?, name.as_deref())
                        .await?;
                }
                "wechat" => {
                    login_wechat(state.clone(), media_dir.clone(), name.clone()).await?;
                }
                "feishu" | "lark" => {
                    let account = FeishuAccount {
                        app_id: required(app_id, "--app-id")?,
                        app_secret: required(app_secret, "--app-secret")?,
                        verification_token: None,
                    };
                    let channel = if ch == "lark" {
                        FeishuChannel::lark(state.clone())?
                    } else {
                        FeishuChannel::feishu(state.clone())?
                    };
                    channel.login(account, name.as_deref()).await.map_err(|err| {
                        let hint = if matches!(err, ImError::AuthRequired(_)) {
                            t("Login failed. Check the App ID and App Secret for this platform.",
                              "登录失败，请核对该平台上同一应用的 App ID 和 App Secret。")
                        } else {
                            t("Login failed.", "登录失败。")
                        };
                        anyhow::Error::new(err).context(format!("{ch}: {hint}"))
                    })?;
                }
                "dingtalk" => {
                    let key = app_id
                        .as_deref()
                        .map(str::trim)
                        .unwrap_or("")
                        .to_string();
                    let secret = app_secret
                        .as_deref()
                        .map(str::trim)
                        .unwrap_or("")
                        .to_string();
                    let webhook = webhook_url.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    if webhook.is_none() && (key.is_empty() || secret.is_empty()) {
                        bail!("Provide --app-id + --app-secret, or --webhook-url for dingtalk");
                    }
                    let acc_id = if !key.is_empty() {
                        key.clone()
                    } else {
                        "webhook".to_string()
                    };
                    let data = serde_json::to_value(DingTalkAccount {
                        app_key: key,
                        app_secret: secret,
                        robot_code: robot_code.clone(),
                        webhook_url: webhook.map(str::to_owned),
                    })?;
                    state
                        .save_account(AccountRecord {
                            channel_id: "dingtalk".into(),
                            account_id: acc_id.clone(),
                            display_name: name.as_deref().map(str::trim).filter(|s| !s.is_empty())
                                .map(str::to_owned).or(Some(acc_id)),
                            data,
                            updated_at: Utc::now(),
                        })
                        .await?;
                }
                "discord" => {
                    let secret = tokio::task::spawn_blocking(|| -> Result<String> {
                        use std::io::IsTerminal;
                        if io::stdin().is_terminal() {
                            return crate::server_account::read_hidden("Discord Bot Token: ");
                        }
                        let mut line = String::new();
                        io::stdin().read_line(&mut line)?;
                        Ok(line)
                    })
                    .await??;
                    DiscordChannel::new(state.clone())?
                        .login(&secret, name.as_deref())
                        .await
                        .context(t("Discord login failed. See /im discord.", "Discord 登录失败，请查看 /im discord。"))?;
                }
                "slack" => {
                    let bot_token = required(token, "--token")?;
                    let app_token = required(app_token, "--app-token")?;
                    SlackChannel::new(state.clone())?
                        .login(&bot_token, &app_token, name.as_deref())
                        .await
                        .map_err(|err| anyhow::Error::new(err).context(t(
                            "slack: login failed. Check the Bot User OAuth Token (xoxb-) and the App-Level Token (xapp-, scope connections:write); run /im slack for the steps",
                            "slack：登录失败，请核对 Bot User OAuth Token（xoxb-）和 App-Level Token（xapp-，需 connections:write 权限）；运行 /im slack 查看步骤",
                        )))?;
                }
                "qq" => {
                    if app_id.is_some() || app_secret.is_some() {
                        let id = required(app_id, "--app-id")?;
                        let secret = required(app_secret, "--app-secret")?;
                        QqChannel::new(state.clone())?
                            .login(&id, &secret, name.as_deref())
                            .await
                            .map_err(|err| anyhow::Error::new(err).context(t(
                                "qq: login failed. Check the bot's AppID and AppSecret on q.qq.com",
                                "qq：登录失败，请在 q.qq.com 核对机器人的 AppID 和 AppSecret",
                            )))?;
                    } else {
                        login_qq(state.clone(), name.clone()).await?;
                    }
                }
                "telegram" => {
                    let bot_token = token
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| anyhow::anyhow!("--token is required for telegram"))?
                        .trim()
                        .to_string();
                    let acc_id = bot_token
                        .split(':')
                        .next()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("telegram-bot")
                        .to_string();
                    let data = serde_json::to_value(TelegramAccount {
                        account_id: acc_id.clone(),
                        bot_token,
                        bot_username: robot_code.clone(),
                    })?;
                    state
                        .save_account(AccountRecord {
                            channel_id: "telegram".into(),
                            account_id: acc_id.clone(),
                            display_name: name.as_deref().map(str::trim).filter(|s| !s.is_empty())
                                .map(str::to_owned).or_else(|| robot_code.clone()).or(Some(acc_id)),
                            data,
                            updated_at: Utc::now(),
                        })
                        .await?;
                }
                other => bail!(
                    "Unsupported built-in IM channel '{other}'. Supported: {}.",
                    BUILTIN_CHANNELS.join(", ")
                ),
            }
            println!();
            print_status(&state, &media_dir, false).await?;
            println!(
                "{}",
                t(
                    "Run `dcl im run` to start listening for messages in this terminal.",
                    "运行 `dcl im run` 即可在当前终端开始监听消息。"
                )
            );
            Ok(())
        }
        ImCommands::Rename {
            channel,
            account_id,
            name,
        } => {
            let ch = normalize_channel_id(channel);
            let key = ImStateStore::account_key(&ch, account_id);
            let updated = state
                .update(|s| {
                    if let Some(rec) = s.accounts.get_mut(&key) {
                        rec.display_name = Some(name.clone());
                        rec.updated_at = Utc::now();
                        true
                    } else {
                        false
                    }
                })
                .await?;
            if !updated {
                bail!("Account '{account_id}' not found on channel '{ch}'.");
            }
            println!("✅ Renamed {ch}/{account_id} -> {name}");
            print_status(&state, &media_dir, false).await
        }
        ImCommands::Voice {
            off,
            on,
            names,
            default_name,
            voice,
            speed,
            model,
            session_model,
            recognition,
        } => {
            for name in names {
                if name.chars().count() > 40 || !name.chars().any(char::is_alphanumeric) {
                    bail!("Invalid name '{name}'.");
                }
            }
            if speed.is_some_and(|s| !(0.8..=1.5).contains(&s)) {
                bail!("Choose a speed from 0.8 to 1.5.");
            }
            if let Some(model) = model {
                known_model(paths, model)?;
            }
            let recognition = chosen_speech(paths, voice.as_deref(), recognition.as_deref())?;
            let changed = recognition.is_some() || voice.is_some() || speed.is_some() || model.is_some() || *session_model;
            let voice = if changed || *off || *on || *default_name || !names.is_empty() {
                state
                    .update(|s| {
                        let talk = &mut s.settings.call_voice;
                        talk.enabled = *on || (talk.enabled && !*off);
                        if let Some(name) = voice {
                            talk.voice = name.clone();
                        }
                        if let Some(speed) = speed {
                            talk.speed = *speed;
                        }
                        if let Some(recognition) = recognition {
                            talk.recognition = recognition;
                        }
                        if model.is_some() || *session_model {
                            talk.model = model.clone();
                        }
                        if *default_name || !names.is_empty() {
                            talk.names = names.iter().map(|n| n.trim().to_owned()).collect();
                        }
                        talk.clone()
                    })
                    .await?
            } else {
                state.read(|s| s.settings.call_voice.clone()).await
            };
            println!(
                "{} · {} · {} {}x · {} · {}",
                if voice.enabled {
                    t("Spoken answers in calls: on", "通话中出声回答：开")
                } else {
                    t("Spoken answers in calls: off", "通话中出声回答：关")
                },
                if voice.names.is_empty() {
                    "assistant / 助手".to_owned()
                } else {
                    voice.names.join(", ")
                },
                voice.voice,
                voice.speed,
                voice
                    .model
                    .as_deref()
                    .unwrap_or(t("the chat session's model", "聊天会话的模型")),
                match voice.recognition {
                    Recognition::Local => t("transcribed on this computer", "本机转写"),
                    Recognition::DeepSeek => t("transcribed by DeepSeek", "DeepSeek 转写"),
                    Recognition::OpenAi => t("transcribed by OpenAI", "OpenAI 转写"),
                }
            );
            Ok(())
        }
        ImCommands::Allow {
            channel,
            sender_ids,
            remove,
        } => {
            let ch = normalize_channel_id(channel);
            if !is_builtin(&ch) {
                bail!("Unsupported IM channel '{ch}'.");
            }
            for id in sender_ids {
                let valid = !id.is_empty()
                    && !id.contains(char::is_whitespace)
                    && (ch != "discord" || id.parse::<u64>().is_ok_and(|n| n > 0));
                if !valid {
                    bail!("Invalid {ch} sender ID '{id}'.");
                }
            }
            let list = if sender_ids.is_empty() {
                state
                    .read(|s| s.settings.allowed_senders.get(&ch).cloned())
                    .await
                    .unwrap_or_default()
            } else {
                state
                    .update(|s| {
                        let list = s.settings.allowed_senders.entry(ch.clone()).or_default();
                        list.retain(|id| !sender_ids.contains(id));
                        if !remove {
                            for id in sender_ids {
                                if !list.contains(id) {
                                    list.push(id.clone());
                                }
                            }
                        }
                        list.clone()
                    })
                    .await?
            };
            if list.is_empty() {
                println!(
                    "{ch}: {}",
                    t(
                        "no list, so everyone who can reach the bot may use it",
                        "未设名单，能联系到机器人的人都可以使用"
                    )
                );
            } else {
                println!("{ch}: {}", list.join(", "));
            }
            Ok(())
        }
        ImCommands::Run { workspace, model } => {
            run_daemon(paths, &im_dir, state, media_dir, workspace.clone(), model.clone()).await
        }
        ImCommands::Restart {
            workspace,
            model,
            detach,
        } => {
            restart_daemon(
                paths,
                &im_dir,
                state,
                media_dir,
                workspace.clone(),
                model.clone(),
                *detach,
            )
            .await
        }
        ImCommands::Status { json } => print_status(&state, &media_dir, *json).await,
        ImCommands::Disconnect { channel, account } => {
            let ch = normalize_channel_id(channel);
            if !is_builtin(&ch) {
                bail!("Unsupported IM channel '{ch}'.");
            }
            if let Some(acc_id) = account {
                let removed = state.remove_account(&ch, acc_id).await?.is_some();
                if removed {
                    println!("✅ Disconnected {ch} account {acc_id}.");
                } else {
                    println!("⚠️ Account {acc_id} not found on {ch}.");
                }
            } else {
                for a in state.list_channel_accounts(&ch).await {
                    let _ = state.remove_account(&ch, &a.account_id).await;
                }
                println!("✅ Disconnected all accounts on {ch}.");
            }
            Ok(())
        }
    }
}

async fn print_status(state: &Arc<ImStateStore>, media_dir: &Path, json_out: bool) -> Result<()> {
    let channels = builtin_channels(state, media_dir)?;
    let strict = state.read(|s| s.settings.strict_account_isolation).await;

    if json_out {
        let mut arr = Vec::new();
        for (id, ch) in &channels {
            let accounts = state.list_channel_accounts(id).await;
            let st = ch.status().await;
            arr.push(serde_json::json!({
                "channel_id": st.channel_id,
                "display_name": st.display_name,
                "configured": !accounts.is_empty(),
                "accounts": accounts.iter().map(|a| serde_json::json!({
                    "account_id": a.account_id,
                    "display_name": a.display_name,
                    "updated_at": a.updated_at,
                })).collect::<Vec<_>>(),
                "capabilities": st.capabilities,
            }));
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "state_file": state.path(),
                "strict_account_isolation": strict,
                "channels": arr,
            }))?
        );
        return Ok(());
    }

    print!("{}", status_text(state, &channels).await);
    Ok(())
}

async fn status_text(state: &ImStateStore, channels: &[(&str, Box<dyn ImChannel>)]) -> String {
    let strict = state.read(|s| s.settings.strict_account_isolation).await;
    let mut text = format!(
        "{}: {}\n{}: {}\n",
        t("IM state file", "IM 状态文件"),
        state.path().display(),
        t("Strict multi-account isolation", "多账号严格会话隔离"),
        if strict { t("enabled", "开启") } else { t("disabled", "关闭") }
    );
    for (id, ch) in channels {
        let accounts = state.list_channel_accounts(id).await;
        if accounts.is_empty() {
            text.push_str(&format!("  {id}: {}\n", t("not configured", "未配置")));
            continue;
        }
        text.push_str(&format!("  {id} ({}): {} account(s)\n", ch.display_name(), accounts.len()));
        for acc in &accounts {
            text.push_str(&format!(
                "    - account_id={} user={}\n",
                acc.account_id,
                acc.display_name.as_deref().unwrap_or("-")
            ));
        }
    }
    text
}

fn builtin_channels(state: &Arc<ImStateStore>, media_dir: &Path) -> Result<Vec<(&'static str, Box<dyn ImChannel>)>> {
    Ok(vec![
        ("wechat", Box::new(WeChatChannel::new(state.clone(), media_dir.to_path_buf())?)),
        ("feishu", Box::new(FeishuChannel::feishu(state.clone())?.with_long_connection())),
        ("lark", Box::new(FeishuChannel::lark(state.clone())?.with_long_connection())),
        ("dingtalk", Box::new(DingTalkChannel::new(state.clone())?)),
        ("telegram", Box::new(TelegramChannel::new(state.clone())?)),
        ("slack", Box::new(SlackChannel::new(state.clone())?)),
        ("discord", Box::new(DiscordChannel::new(state.clone())?)),
        ("qq", Box::new(QqChannel::new(state.clone())?)),
        ("hula", Box::new(HulaChannel::new(state.clone())?)),
    ])
}

/// `/im [status|CHANNEL [manifest]]`: account status and the built-in
/// channels' setup guides. It only reads state; logging in stays a terminal
/// command, since QR codes and secrets do not belong in the conversation.
pub async fn slash(argument: &str, paths: &RuntimePaths) -> Result<String> {
    deepseek_code_im::i18n::set_language_source(deepseek_code_core::config::ui_language::is_chinese);
    let mut words = argument.split_whitespace();
    match words.next() {
        None | Some("status") => {
            let im_dir = resolve_im_dir(paths);
            let state = Arc::new(ImStateStore::open(im_dir.join("state.json"))?);
            let channels = builtin_channels(&state, &im_dir.join("media"))?;
            Ok(format!("{}\n{}", status_text(&state, &channels).await, crate::im_guide::overview()))
        }
        Some(name) => crate::im_guide::guide(&normalize_channel_id(name), words.next().unwrap_or("")).ok_or_else(|| {
            anyhow::anyhow!("Usage: /im [status|CHANNEL]; channels: {}", BUILTIN_CHANNELS.join(", "))
        }),
    }
}

async fn login_wechat(
    state: Arc<ImStateStore>,
    media_dir: PathBuf,
    alias: Option<String>,
) -> Result<()> {
    let wechat = WeChatChannel::new(state.clone(), media_dir)?;
    println!(
        "{}",
        t(
            "Requesting WeChat iLink login QR code...",
            "正在向微信 iLink 请求登录二维码…"
        )
    );
    let mut session = wechat.start_login().await?;

    while let Some(ev) = session.events.recv().await {
        match ev {
            AuthState::QrReady { qr_content, .. } => {
                println!(
                    "\n{}\n",
                    t(
                        "Scan this QR code with WeChat on your phone:",
                        "请使用手机微信扫描下方二维码："
                    )
                );
                if let Some(art) = render_qr_terminal(&qr_content) {
                    println!("{art}");
                } else {
                    println!("QR: {qr_content}");
                }
                println!(
                    "{}",
                    t(
                        "Waiting for scan... (press Ctrl+C to cancel)",
                        "等待扫码中…（按 Ctrl+C 取消）"
                    )
                );
            }
            AuthState::QrScanned => {
                println!(
                    "{}",
                    t(
                        "📱 Scanned! Please tap Confirm on your phone...",
                        "📱 已扫码，请在手机微信上点击确认登录…"
                    )
                );
            }
            AuthState::VerifyCodeRequired => {
                print!(
                    "{}",
                    t(
                        "🔐 Enter WeChat verification code: ",
                        "🔐 需要输入微信安全验证码："
                    )
                );
                io::stdout().flush()?;
                let mut line = String::new();
                io::stdin().read_line(&mut line)?;
                if let Some(ref tx) = session.verify_tx {
                    let _ = tx.send(line.trim().to_string()).await;
                }
            }
            AuthState::Connected {
                account_id,
                display_name,
            } => {
                let effective_name = if let Some(ref custom) = alias.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let key = ImStateStore::account_key("wechat", &account_id);
                    let _ = state
                        .update(|s| {
                            if let Some(rec) = s.accounts.get_mut(&key) {
                                rec.display_name = Some((*custom).to_string());
                            }
                        })
                        .await;
                    Some((*custom).to_string())
                } else {
                    display_name
                };
                if is_chinese() {
                    println!(
                        "✅ 微信登录成功！account_id={} user={}",
                        account_id,
                        effective_name.as_deref().unwrap_or("-")
                    );
                } else {
                    println!(
                        "✅ WeChat login succeeded! account_id={} user={}",
                        account_id,
                        effective_name.as_deref().unwrap_or("-")
                    );
                }
                return Ok(());
            }
            AuthState::Error { message } => {
                bail!("WeChat login failed: {message}");
            }
            AuthState::Disconnected { reason } => {
                bail!(
                    "WeChat login cancelled: {}",
                    reason.unwrap_or_else(|| "disconnected".into())
                );
            }
            _ => {}
        }
    }
    bail!("Login stream ended unexpectedly");
}

async fn login_qq(state: Arc<ImStateStore>, alias: Option<String>) -> Result<()> {
    let mut session = QqChannel::new(state.clone())?.start_login().await?;
    while let Some(event) = session.events.recv().await {
        match event {
            AuthState::QrReady { qr_content, .. } => {
                println!(
                    "\n{}\n",
                    t(
                        "Scan this QR code with mobile QQ to create and bind a QQ bot:",
                        "请使用手机 QQ 扫描下方二维码，创建并绑定 QQ 机器人："
                    )
                );
                if let Some(art) = render_qr_terminal(&qr_content) {
                    println!("{art}");
                }
                println!("{} {qr_content}", t("Or open this link in mobile QQ:", "也可以在手机 QQ 中打开此链接："));
                println!("{}", t("Waiting for scan... (press Ctrl+C to cancel)", "等待扫码中…（按 Ctrl+C 取消）"));
            }
            AuthState::Connected { account_id, .. } => {
                if let Some(custom) = alias.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let key = ImStateStore::account_key("qq", &account_id);
                    state
                        .update(|s| {
                            if let Some(rec) = s.accounts.get_mut(&key) {
                                rec.display_name = Some(custom.to_string());
                            }
                        })
                        .await?;
                }
                println!("{} account_id={account_id}", t("✅ QQ bot bound.", "✅ QQ 机器人绑定成功。"));
                return Ok(());
            }
            AuthState::Error { message } => bail!("QQ login failed: {message}"),
            _ => {}
        }
    }
    bail!("Login stream ended unexpectedly");
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct DaemonRecord {
    pid: u32,
    started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    data_dir: PathBuf,
}

fn daemon_record_path(im_dir: &Path) -> PathBuf {
    im_dir.join("daemon.json")
}

fn restart_continue_path(im_dir: &Path) -> PathBuf {
    im_dir.join("restart_continue.json")
}

fn write_restart_continue(im_dir: &Path, req: &ImRestartRequest) -> Result<()> {
    std::fs::create_dir_all(im_dir)?;
    let path = restart_continue_path(im_dir);
    let tmp = im_dir.join(format!("restart_continue.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(req)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn take_restart_continue(im_dir: &Path) -> Option<ImRestartRequest> {
    let path = restart_continue_path(im_dir);
    let raw = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    serde_json::from_str(&raw).ok()
}

fn read_daemon_record(im_dir: &Path) -> Option<DaemonRecord> {
    let raw = std::fs::read_to_string(daemon_record_path(im_dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_daemon_record(im_dir: &Path, record: &DaemonRecord) -> Result<()> {
    std::fs::create_dir_all(im_dir)?;
    let path = daemon_record_path(im_dir);
    let tmp = im_dir.join(format!("daemon.{}.tmp", record.pid));
    std::fs::write(&tmp, serde_json::to_vec_pretty(record)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

struct DaemonPidGuard {
    path: PathBuf,
    pid: u32,
}

impl Drop for DaemonPidGuard {
    fn drop(&mut self) {
        if let Ok(raw) = std::fs::read_to_string(&self.path) {
            if let Ok(rec) = serde_json::from_str::<DaemonRecord>(&raw) {
                if rec.pid == self.pid {
                    let _ = std::fs::remove_file(&self.path);
                }
            }
        }
    }
}

#[cfg(unix)]
fn is_pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(not(unix))]
fn is_pid_alive(pid: u32) -> bool {
    std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
}

#[cfg(unix)]
fn find_fallback_im_run_pids(self_pid: u32, data_dir: &Path) -> Vec<u32> {
    let Ok(output) = std::process::Command::new("ps")
        .args(["-ax", "-o", "pid=,command="])
        .output()
    else {
        return Vec::new();
    };
    let default_dir = deepseek_code_core::runtime::resolve_default_data_dir().ok();
    let is_default_dir = default_dir.as_deref() == Some(data_dir);
    let data_dir_str = data_dir.to_string_lossy();
    let mut pids = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let trimmed = line.trim();
        let Some((pid_str, cmd)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let Ok(pid) = pid_str.trim().parse::<u32>() else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        let tokens: Vec<&str> = cmd.split_whitespace().collect();
        let Some(first) = tokens.first() else {
            continue;
        };
        let exe_name = Path::new(first)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if !exe_name.starts_with("dcl") {
            continue;
        }
        let has_im_run = tokens.windows(2).any(|w| w[0] == "im" && w[1] == "run");
        if !has_im_run {
            continue;
        }
        let mentions_data_dir = cmd.contains(data_dir_str.as_ref());
        let has_explicit_data_dir = tokens.iter().any(|t| *t == "--data-dir" || t.starts_with("--data-dir="));
        if mentions_data_dir || (is_default_dir && !has_explicit_data_dir) {
            pids.push(pid);
        }
    }
    pids
}

#[cfg(not(unix))]
fn find_fallback_im_run_pids(_self_pid: u32, _data_dir: &Path) -> Vec<u32> {
    Vec::new()
}

#[cfg(not(unix))]
fn stop_request(im_dir: &Path, pid: u32) -> PathBuf {
    im_dir.join(format!("stop-{pid}"))
}

async fn stop_pid_gracefully(pid: u32, _im_dir: &Path) -> bool {
    if !is_pid_alive(pid) {
        return false;
    }
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    // A detached Windows daemon has no shared console for Ctrl+C. Give it the
    // same graceful exit path before resorting to taskkill.
    #[cfg(not(unix))]
    if std::fs::File::create_new(stop_request(_im_dir, pid)).is_err()
        && !stop_request(_im_dir, pid).is_file()
    {
        return false;
    }
    let grace = deepseek_code_im::calls::CHANNEL_STOP_WAIT + std::time::Duration::from_secs(10);
    let deadline = tokio::time::Instant::now() + grace;
    while tokio::time::Instant::now() < deadline {
        if !is_pid_alive(pid) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        for _ in 0..10 {
            if !is_pid_alive(pid) {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        !is_pid_alive(pid)
    }
    #[cfg(not(unix))]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        for _ in 0..20 {
            if !is_pid_alive(pid) {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        !is_pid_alive(pid)
    }
}

async fn restart_daemon(
    paths: &RuntimePaths,
    im_dir: &Path,
    state: Arc<ImStateStore>,
    media_dir: PathBuf,
    workspace: Option<PathBuf>,
    model_override: Option<String>,
    detach: bool,
) -> Result<()> {
    let self_pid = std::process::id();
    let prev = read_daemon_record(im_dir);
    let mut target_pids = Vec::new();
    if let Some(ref rec) = prev {
        if rec.pid != self_pid && is_pid_alive(rec.pid) {
            target_pids.push(rec.pid);
        }
    }
    for pid in find_fallback_im_run_pids(self_pid, &paths.data_dir) {
        if !target_pids.contains(&pid) {
            target_pids.push(pid);
        }
    }

    if target_pids.is_empty() {
        println!(
            "{}",
            t(
                "No running `dcl im run` process found; starting a new one...",
                "未发现正在运行的 `dcl im run` 进程，直接启动新实例…"
            )
        );
    } else {
        for pid in &target_pids {
            if is_chinese() {
                println!("🛑 正在停止旧的 `dcl im run` 进程 (PID {pid})…");
            } else {
                println!("🛑 Stopping existing `dcl im run` process (PID {pid})...");
            }
            if !stop_pid_gracefully(*pid, im_dir).await {
                bail!(
                    "{}",
                    if is_chinese() {
                        format!("无法停止旧的 `dcl im run` 进程 (PID {pid})")
                    } else {
                        format!("Failed to stop existing `dcl im run` process (PID {pid})")
                    }
                );
            }
        }
    }

    let _ = std::fs::remove_file(daemon_record_path(im_dir));

    let effective_workspace = workspace.or_else(|| prev.as_ref().and_then(|r| r.workspace.clone()));
    let effective_model = model_override.or_else(|| prev.as_ref().and_then(|r| r.model.clone()));

    if detach {
        std::fs::create_dir_all(im_dir)?;
        let log_path = im_dir.join("daemon.log");
        let log_file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)?;
        let err_file = log_file.try_clone()?;
        let exe = deepseek_code_core::executable::installed()?;
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("--data-dir").arg(&paths.data_dir);
        cmd.args(["im", "run"]);
        if let Some(ref ws) = effective_workspace {
            cmd.arg("--workspace").arg(ws);
        }
        if let Some(ref model) = effective_model {
            cmd.arg("--model").arg(model);
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(log_file))
            .stderr(std::process::Stdio::from(err_file));
        let child = cmd
            .spawn()
            .context(deepseek_code_core::executable::START_ERROR)?;
        let new_pid = child.id();
        if is_chinese() {
            println!(
                "🚀 已在后台启动新的 `dcl im run` 进程 (PID {new_pid})，日志：{}",
                log_path.display()
            );
        } else {
            println!(
                "🚀 Started new `dcl im run` daemon in background (PID {new_pid}), log: {}",
                log_path.display()
            );
        }
        return Ok(());
    }

    run_daemon(
        paths,
        im_dir,
        state,
        media_dir,
        effective_workspace,
        effective_model,
    )
    .await
}

async fn wait_for_shutdown_signal(_im_dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            res = tokio::signal::ctrl_c() => { res?; }
            _ = sigterm.recv() => {}
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let path = stop_request(_im_dir, std::process::id());
        tokio::select! {
            res = tokio::signal::ctrl_c() => res?,
            _ = async {
                while !path.is_file() {
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                }
                let _ = std::fs::remove_file(path);
            } => (),
        }
        Ok(())
    }
}

async fn daemon_workspace(state: &ImStateStore, workspace: Option<PathBuf>) -> Result<Option<PathBuf>> {
    let path = match workspace {
        Some(path) => path,
        None => match state.read(|s| s.settings.default_workspace.clone()).await {
            Some(saved) => saved,
            None => std::env::current_dir()?,
        },
    };
    let ws = path.canonicalize().with_context(|| format!("Invalid workspace: {}", path.display()))?;
    if !ws.is_dir() {
        bail!("Not a workspace directory: {}", ws.display());
    }
    state.update(|s| s.settings.default_workspace = Some(ws.clone())).await?;
    Ok(Some(ws))
}

fn im_engine(
    paths: &RuntimePaths,
    db: Arc<Stores>,
    providers: Arc<Mutex<ProviderManager>>,
    mcp: Arc<McpServerManager>,
) -> NativeEngine {
    let permissions = Arc::new(PermissionManager::new(Arc::new(AuditLogger::new(500))));
    // Each chat may choose its own mode with /permissions; Auto until then.
    permissions.set_mode(PermissionMode::Auto);
    permissions.keep_mode_per_conversation();
    permissions.set_plan_launch_permissions(true, false);
    runtime::create_engine(paths, db, providers, permissions, Arc::new(FileCache::new()))
        .with_mcp_registry(Arc::new(McpToolRegistry::new(mcp)))
}

async fn run_daemon(
    paths: &RuntimePaths,
    im_dir: &Path,
    state: Arc<ImStateStore>,
    media_dir: PathBuf,
    workspace: Option<PathBuf>,
    model_override: Option<String>,
) -> Result<()> {
    let Some(service) = ownership::try_service(im_dir).await? else {
        bail!("{}", t(
            "`dcl im run` is already running for this data directory. Use `dcl im restart` to replace it.",
            "此数据目录已有 `dcl im run` 在运行。如需替换，请使用 `dcl im restart`。"
        ));
    };
    let mut any_configured = false;
    for ch_id in BUILTIN_CHANNELS {
        if !state.list_channel_accounts(ch_id).await.is_empty() {
            any_configured = true;
            break;
        }
    }
    if !any_configured && state.list_channel_accounts("phone").await.is_empty() {
        println!(
            "{}",
            t(
                "No IM accounts configured yet — daemon will stay running and hot-load newly logged-in WeChat/Telegram/Slack/Discord/QQ/HuLa accounts.",
                "尚未配置任何 IM 账号，服务仍将启动并自动热加载后续登录的微信 / Telegram / Slack / Discord / QQ / HuLa 账号。"
            )
        );
    }

    let default_ws = daemon_workspace(&state, workspace).await?;

    let db = paths.open_database()?;
    let voice_language = deepseek_code_core::services::voice::local_language(&*db);
    let app_config = paths.read_config().unwrap_or_default();
    let providers = Arc::new(Mutex::new(configured_providers(paths, &app_config)));
    let mcp = Arc::new(McpServerManager::new(paths.data_dir.join("mcp-servers.json")));
    let engine = im_engine(paths, db.clone(), providers, mcp.clone());

    let default_model = resolve_cli_default_model(paths, &app_config, model_override.clone());
    // A call in progress still has to transcribe its last words.
    crate::worker_frontend::Shutdown::allow_extra(
        deepseek_code_im::calls::CHANNEL_STOP_WAIT + MCP_STOP_WAIT,
    );
    let daemon_record = DaemonRecord {
        pid: std::process::id(),
        started_at: Utc::now(),
        workspace: default_ws.clone(),
        model: model_override.clone(),
        data_dir: paths.data_dir.clone(),
    };
    #[cfg(not(unix))]
    let _ = std::fs::remove_file(stop_request(im_dir, daemon_record.pid));
    let _ = write_daemon_record(im_dir, &daemon_record);
    let pid_guard = DaemonPidGuard {
        path: daemon_record_path(im_dir),
        pid: daemon_record.pid,
    };
    let (restart_tx, restart_rx) = tokio::sync::oneshot::channel::<ImRestartRequest>();
    let port = Arc::new(CliAgentPort {
        paths: paths.clone(),
        db,
        engine: Arc::new(engine),
        app_config,
        default_model: default_model.clone(),
        pending_tools: Arc::new(Mutex::new(HashMap::new())),
        session_models: Arc::new(Mutex::new(HashMap::new())),
        restart_tx: Arc::new(Mutex::new(Some(restart_tx))),
        mcp_ready: Mutex::default(),
    });
    let agent: Arc<dyn AgentPort> = port.clone();

    let hub = Arc::new(ImHub::new(agent, state.clone(), paths.layout().im_data()));
    let services = speech_services(paths);
    let mut transcriber = deepseek_code_im::calls::LocalTranscriber::new(
        paths.layout().resources_dir("voice"),
        voice_language,
    );
    for (setting, service) in &services {
        transcriber = transcriber.with_service(*setting, service.clone());
    }
    hub.set_call_transcriber(Arc::new(transcriber));
    // One speech worker for the telephone and for calls in chat channels.
    let speech = deepseek_code_phone::speech::Local::new(paths.layout().resources_dir("voice"));
    let voices = services.iter().map(|(_, s)| s.clone()).collect();
    let voices = Arc::new(deepseek_code_phone::online::Voices::new(speech.clone(), voices));
    hub.set_call_voice(voices.clone());
    let speech = deepseek_code_phone::Chosen::new(speech, voices, services.into());
    hub.register_channel(Arc::new(WeChatChannel::new(state.clone(), media_dir.clone())?)).await;
    hub.register_channel(Arc::new(FeishuChannel::feishu(state.clone())?.with_long_connection())).await;
    hub.register_channel(Arc::new(FeishuChannel::lark(state.clone())?.with_long_connection())).await;
    hub.register_channel(Arc::new(DingTalkChannel::new(state.clone())?)).await;
    hub.register_channel(Arc::new(TelegramChannel::new(state.clone())?)).await;
    hub.register_channel(Arc::new(SlackChannel::new(state.clone())?)).await;
    hub.register_channel(Arc::new(DiscordChannel::new(state.clone())?)).await;
    hub.register_channel(Arc::new(QqChannel::new(state.clone())?)).await;
    hub.register_channel(Arc::new(HulaChannel::new(state.clone())?)).await;

    // Desktop or dc-server hands the accounts over once it sees this service.
    let mut told = false;
    let owner = loop {
        if let Some(owner) = ownership::try_own(im_dir, "dcl im run")? {
            break owner;
        }
        if !std::mem::replace(&mut told, true) {
            println!("{}", t(
                "Waiting for another DeepSeek Code program to hand over the IM accounts...",
                "正在等待另一个 DeepSeek Code 程序交出 IM 账号…"
            ));
        }
        tokio::select! {
            res = wait_for_shutdown_signal(im_dir) => {
                res?;
                return Ok(());
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => {}
        }
    };
    state.sync_accounts_from_disk().await?;

    let phones = deepseek_code_phone::daemon::Daemon::start(
        state.clone(), port.clone(), im_dir.to_owned(), Arc::new(speech),
    );

    // Start the MCP servers now, so the first question does not wait for them.
    let warm = default_ws.clone();
    tokio::spawn(async move { port.prepare_mcp(warm.as_deref()).await });

    let mut started = Vec::new();
    for &ch_id in BUILTIN_CHANNELS {
        if !state.list_channel_accounts(ch_id).await.is_empty() {
            if let Err(e) = hub.start_channel(ch_id).await {
                eprintln!("[IM] Failed to start {ch_id}: {e}");
            } else {
                started.push(ch_id);
            }
        }
    }
    // Keep the token and QR channels hot-reloading accounts logged in after startup.
    for ch_id in ["wechat", "telegram", "slack", "discord", "qq", "hula"] {
        if !started.contains(&ch_id) {
            let _ = hub.start_channel(ch_id).await;
        }
    }

    if is_chinese() {
        println!(
            "🚀 IM 监听已启动：已配置渠道 {:?}（模型：{}，工作区：{}）",
            started,
            default_model.1,
            default_ws
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(默认)".into())
        );
        println!("支持热加载新增的 WeChat / Telegram / Slack / Discord / QQ / HuLa 账号…（按 Ctrl+C 退出）");
    } else {
        println!(
            "🚀 IM daemon started: configured={:?} (model: {}, workspace: {})",
            started,
            default_model.1,
            default_ws
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(default)".into())
        );
        println!("Hot-reloading WeChat, Telegram, Slack, Discord, QQ & HuLa accounts... (press Ctrl+C to stop)");
    }

    if let Some(pending_restart) = take_restart_continue(im_dir) {
        let hub_c = hub.clone();
        tokio::spawn(async move {
            // Give channel pollers/sockets a brief moment to settle after startup.
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            if let Err(err) = hub_c.handle_post_restart(pending_restart).await {
                eprintln!("[IM] Post-restart continuation failed: {err}");
            }
        });
    }

    let pending_self_restart = tokio::select! {
        res = wait_for_shutdown_signal(im_dir) => {
            res?;
            None
        }
        res = restart_rx => res.ok(),
    };

    phones.shutdown().await;
    if let Some(req) = pending_self_restart {
        // Allow the "Restarting..." outbound message to flush before stopping channels.
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        if let Err(err) = write_restart_continue(im_dir, &req) {
            eprintln!("[IM] Failed to persist restart continuation state: {err}");
        }
        println!(
            "\n{}",
            t(
                "Restarting `dcl im run`...",
                "正在重启 `dcl im run`…"
            )
        );
        futures::future::join_all(BUILTIN_CHANNELS.iter().map(|id| hub.stop_channel(id))).await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        stop_mcp(&mcp).await;
        drop(pid_guard);
        // The new process needs both; on Unix it replaces this one.
        drop(owner);
        drop(service);
        return relaunch_im_run(paths, default_ws.as_deref(), model_override.as_deref());
    }

    println!(
        "\n{}",
        t(
            "Stopping IM channels gracefully...",
            "正在优雅停止 IM 监听…"
        )
    );
    futures::future::join_all(BUILTIN_CHANNELS.iter().map(|id| hub.stop_channel(id))).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    stop_mcp(&mcp).await;
    drop(pid_guard);
    drop(owner);
    drop(service);
    Ok(())
}

const MCP_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// On Unix a restart replaces this process, which would leave them running.
async fn stop_mcp(mcp: &McpServerManager) {
    match tokio::time::timeout(MCP_STOP_WAIT, mcp.shutdown_all()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => eprintln!("[IM] Failed to stop the MCP servers: {error:#}"),
        Err(_) => eprintln!("[IM] The MCP servers did not stop in time"),
    }
}

fn relaunch_im_run(
    paths: &RuntimePaths,
    workspace: Option<&Path>,
    model_override: Option<&str>,
) -> Result<()> {
    let exe = deepseek_code_core::executable::installed()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--data-dir").arg(&paths.data_dir);
    cmd.args(["im", "run"]);
    if let Some(ws) = workspace {
        cmd.arg("--workspace").arg(ws);
    }
    if let Some(model) = model_override {
        cmd.arg("--model").arg(model);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(deepseek_code_core::executable::start_error(cmd.exec()).into())
    }
    #[cfg(not(unix))]
    {
        cmd.spawn()
            .context(deepseek_code_core::executable::START_ERROR)?;
        Ok(())
    }
}

fn resolve_cli_default_model(
    paths: &RuntimePaths,
    cfg: &deepseek_code_core::config::AppConfig,
    override_model: Option<String>,
) -> (Option<String>, String) {
    if let Some(m) = override_model.filter(|s| !s.trim().is_empty()) {
        return (cfg.default_provider_id.clone(), m);
    }
    if let Some((provider, model)) = crate::config::default_model(paths) {
        return (Some(provider), model);
    }
    let preferred = cfg
        .default_provider_id
        .as_deref()
        .and_then(|id| cfg.providers.iter().find(|p| p.id == id))
        .or_else(|| cfg.providers.first());
    if let Some(p) = preferred {
        if let Some(m) = p.models.iter().find(|m| m.enabled).or_else(|| p.models.first()) {
            return (Some(p.id.clone()), m.id.clone());
        }
    }
    (None, "deepseek-chat".to_string())
}

fn effort_to_string(effort: deepseek_code_core::db::session_store::settings::Effort) -> String {
    serde_json::to_value(effort)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

struct CliAgentPort {
    paths: RuntimePaths,
    db: Arc<Stores>,
    engine: Arc<NativeEngine>,
    app_config: deepseek_code_core::config::AppConfig,
    default_model: (Option<String>, String),
    pending_tools: Arc<Mutex<HashMap<String, String>>>,
    session_models: Arc<Mutex<HashMap<String, ModelSelection>>>,
    restart_tx: Arc<Mutex<Option<tokio::sync::oneshot::Sender<ImRestartRequest>>>>,
    /// The server lists of the modes whose MCP servers were started, `None`
    /// before the configuration was read.
    mcp_ready: Mutex<Option<HashSet<String>>>,
}

impl CliAgentPort {
    fn default_model_key(&self) -> String {
        match &self.default_model.0 {
            Some(p) if !p.is_empty() && !self.default_model.1.contains("::") => {
                format!("{p}::{}", self.default_model.1)
            }
            _ => self.default_model.1.clone(),
        }
    }

    async fn new_session(
        &self,
        title: Option<&str>,
        workspace: Option<&Path>,
    ) -> ImResult<SessionSummary> {
        let summary = SessionSummary {
            session_id: uuid::Uuid::new_v4().to_string(),
            title: title
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("IM Session")
                .into(),
            workspace_path: workspace.map(Path::to_path_buf),
            updated_at: Utc::now(),
            archived: false,
        };
        let model_key = self.default_model_key();
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            use deepseek_code_core::db::session_store::{CreateOptions, ProjectSelection};
            db.create(
                &summary.session_id,
                CreateOptions {
                    title: Some(summary.title.clone()),
                    research: false,
                    workspace_mode: Some(WorkspaceMode::Code.as_str().into()),
                    project: summary.workspace_path.clone().map(ProjectSelection::Workspace),
                    ..CreateOptions::from_desktop_model(Some(&model_key))?
                },
            )?;
            Ok(summary)
        })
        .await
        .map_err(|e| ImError::Other(e.into()))?
        .map_err(ImError::Other)
    }

    /// Applies configuration changes and starts the MCP servers of the
    /// workspace's mode. Each mode's servers are tried once, so a broken
    /// server does not delay every question.
    async fn prepare_mcp(&self, workspace: Option<&Path>) {
        let Some(manager) = self.engine.mcp_manager() else {
            return;
        };
        let mut ready = self.mcp_ready.lock().await;
        if ready.is_none() {
            if let Err(error) = manager.initialize().await {
                eprintln!("[IM] Failed to read the MCP configuration: {error:#}");
                return;
            }
        } else if let Err(error) = manager.reconcile_config().await {
            eprintln!("[IM] Failed to apply the MCP configuration: {error:#}");
        }
        let data_dir = &self.paths.data_dir;
        let mode = deepseek_code_core::modes::active_mode_for_workspace(data_dir, workspace);
        if ready.get_or_insert_with(HashSet::new).insert(format!("{:?}", mode.mcp_servers)) {
            for (id, error) in chat_commands::start_mcp(&manager, data_dir, workspace).await {
                eprintln!("[IM] MCP server {id} did not start: {error}");
            }
        }
    }

    async fn resolve_session_selection(&self, session_id: &str) -> ModelSelection {
        if let Some(sel) = self.session_models.lock().await.get(session_id).cloned() {
            return sel;
        }
        let db = self.db.clone();
        let sid = session_id.to_string();
        let paths = self.paths.clone();
        let default_model = self.default_model.clone();
        tokio::task::spawn_blocking(move || {
            use deepseek_code_core::db::session_store::{settings, SessionAccess};
            let (mut provider_id, mut model_id) = crate::config::default_model(&paths)
                .map(|(p, m)| (Some(p), m))
                .unwrap_or(default_model);
            if let Ok(Some(meta)) = db.conversation_metadata(&sid) {
                if let Some(m) = meta.model.filter(|s| !s.trim().is_empty()) {
                    if let Some((p, id)) = m.split_once("::") {
                        if !p.is_empty() && !id.is_empty() {
                            provider_id = Some(p.to_string());
                            model_id = id.to_string();
                        }
                    } else {
                        model_id = m;
                    }
                }
            }
            let session_effort = db
                .select_session(&sid)
                .ok()
                .and_then(|s| s.preference(settings::PREFERENCES).ok().flatten())
                .and_then(|p| p.effort)
                .map(effort_to_string)
                .filter(|s| !s.is_empty());
            let global_effort = crate::config::default_effort(&paths)
                .ok()
                .flatten()
                .map(effort_to_string)
                .filter(|s| !s.is_empty());
            ModelSelection {
                provider_id,
                model_id,
                reasoning_effort: session_effort.or(global_effort),
            }
        })
        .await
        .unwrap_or_else(|_| ModelSelection {
            provider_id: self.default_model.0.clone(),
            model_id: self.default_model.1.clone(),
            reasoning_effort: None,
        })
    }
}

#[async_trait]
impl AgentPort for CliAgentPort {
    async fn create_call_session(
        &self,
        start: deepseek_code_im::agent_port::CallStart,
    ) -> ImResult<deepseek_code_im::agent_port::CallSession> {
        crate::phone::start(self.db.clone(), start, self.default_model_key()).await
    }

    async fn call_turn(
        &self,
        call: &deepseek_code_im::agent_port::CallSession,
        request: deepseek_code_im::agent_port::CallRequest,
    ) -> ImResult<BoxStream<'static, AgentTurnEvent>> {
        // Pin the current line, never change or follow a terminal's model binding.
        let (provider, model) = call.model.split_once("::").unwrap_or(("", &call.model));
        let provider = self
            .engine
            .resolved_provider(provider, model)
            .await
            .map_err(|e| {
                eprintln!("[phone] selected provider or model unavailable");
                ImError::Other(e)
            })?;
        // Read for every answer, so a changed mode applies during the call.
        let mode = deepseek_code_core::modes::phone_mode(&self.paths.data_dir, &request.project);
        Ok(crate::phone::turn(provider, request, call.notes.clone(), &mode))
    }

    async fn call_context(
        &self,
        session_id: &str,
        workspace: Option<&Path>,
    ) -> ImResult<deepseek_code_im::agent_port::CallContext> {
        let model = self.resolve_session_selection(session_id).await;
        let project = match workspace {
            Some(path) => path.to_owned(),
            None => std::env::current_dir()?,
        };
        Ok(deepseek_code_im::agent_port::CallContext {
            session: deepseek_code_im::agent_port::CallSession {
                session_id: session_id.to_owned(),
                model: match model.provider_id {
                    Some(provider) => format!("{provider}::{}", model.model_id),
                    None => model.model_id,
                },
                ..Default::default()
            },
            // Whoever may ask aloud may already read the project by writing to
            // the bot. Phone mode decides which of the two tools are offered.
            shared_project: crate::phone::readable(&project).then(|| project.clone()),
            project,
            web_search: true,
        })
    }

    async fn append_call_message(
        &self,
        call: &deepseek_code_im::agent_port::CallSession,
        message: deepseek_code_im::agent_port::CallMessage,
    ) -> ImResult<()> {
        let role = if message.assistant {
            "assistant"
        } else {
            "user"
        };
        crate::phone::append(self.db.clone(), call, role, message.text).await
    }

    async fn call_ended(
        &self,
        call: &deepseek_code_im::agent_port::CallSession,
        reason: &str,
        seconds: u64,
        history: Vec<deepseek_code_im::agent_port::CallMessage>,
    ) -> ImResult<()> {
        crate::phone::append(
            self.db.clone(),
            call,
            "system",
            format!("Call ended: {reason} ({seconds}s)"),
        )
        .await?;
        crate::phone::finish_notes(self.engine.clone(), call, history);
        Ok(())
    }

    async fn call_directory(&self, session_id: &str) -> ImResult<PathBuf> {
        let db = self.db.clone();
        let id = session_id.to_owned();
        tokio::task::spawn_blocking(move || db.open_session(&id).map(|s| s.call_directory()))
            .await
            .map_err(|e| ImError::Other(e.into()))?
            .map_err(ImError::Other)
    }

    async fn list_workspaces(&self) -> ImResult<Vec<WorkspaceInfo>> {
        let db = self.db.clone();
        let projects = tokio::task::spawn_blocking(move || db.projects())
            .await
            .map_err(|e| ImError::Other(e.into()))?
            .map_err(ImError::Other)?;
        Ok(projects
            .into_iter()
            .filter_map(|p| {
                let ws = p.workspace_path.filter(|s| !s.is_empty())?;
                Some(WorkspaceInfo {
                    id: p.id,
                    path: PathBuf::from(ws),
                    title: p.name,
                })
            })
            .collect())
    }

    async fn list_sessions(&self, workspace: Option<&Path>) -> ImResult<Vec<SessionSummary>> {
        let db = self.db.clone();
        let ws_filter = workspace.map(|p| p.to_path_buf());
        let rows = tokio::task::spawn_blocking(move || db.conversations())
            .await
            .map_err(|e| ImError::Other(e.into()))?
            .map_err(ImError::Other)?;

        let mut list = Vec::new();
        for row in rows {
            let ws_path = row
                .workspace_path
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            if let Some(ref filter) = ws_filter {
                if ws_path.as_deref() != Some(filter.as_path()) {
                    continue;
                }
            }
            let updated_at = DateTime::parse_from_rfc3339(&row.updated_at)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            list.push(SessionSummary {
                session_id: row.id,
                title: row.title.unwrap_or_else(|| "IM Session".to_string()),
                workspace_path: ws_path,
                updated_at,
                archived: false,
            });
        }
        Ok(list)
    }

    async fn create_session(
        &self,
        title: Option<&str>,
        workspace: Option<&Path>,
    ) -> ImResult<SessionSummary> {
        self.new_session(title, workspace).await
    }

    async fn session_exists(&self, session_id: &str) -> ImResult<bool> {
        let db = self.db.clone();
        let sid = session_id.to_string();
        let exists = tokio::task::spawn_blocking(move || db.conversation_metadata(&sid))
            .await
            .map_err(|e| ImError::Other(e.into()))?
            .map_err(ImError::Other)?
            .is_some();
        Ok(exists)
    }

    async fn list_models(&self, session_id: Option<&str>) -> ImResult<ModelCatalog> {
        let mut models = Vec::new();
        for p in &self.app_config.providers {
            if !p.enabled {
                continue;
            }
            for m in &p.models {
                if !m.enabled {
                    continue;
                }
                models.push(ModelInfo {
                    provider_id: p.id.clone(),
                    model_id: m.id.clone(),
                    display_name: format!("{}:{}", p.name, m.name),
                    supports_reasoning: false,
                    effort: None,
                });
            }
        }
        let current = match session_id {
            Some(sid) => Some(self.resolve_session_selection(sid).await),
            None => None,
        };
        Ok(ModelCatalog { current, models })
    }

    async fn select_model(
        &self,
        session_id: &str,
        selection: ModelSelection,
    ) -> ImResult<ModelSelection> {
        self.session_models
            .lock()
            .await
            .insert(session_id.to_string(), selection.clone());
        let db = self.db.clone();
        let paths = self.paths.clone();
        let sid = session_id.to_string();
        let sel = selection.clone();
        let _ = tokio::task::spawn_blocking(move || {
            use deepseek_code_core::db::session_store::{settings, SessionAccess};
            if let Ok(session) = db.select_session(&sid) {
                let mut prefs = session
                    .preference(settings::PREFERENCES)
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                prefs.effort = sel
                    .reasoning_effort
                    .as_deref()
                    .and_then(|e| serde_json::from_value(serde_json::Value::String(e.to_string())).ok());
                let _ = session.set_preference(settings::PREFERENCES, Some(&prefs));
            }
            let _ = crate::config::save_default_effort(&paths, sel.reasoning_effort.as_deref());
            if let Some(ref provider) = sel.provider_id {
                if !provider.is_empty() && !sel.model_id.is_empty() {
                    let _ = crate::config::save_default_model(&paths, provider, &sel.model_id);
                }
            }
        })
        .await;
        Ok(selection)
    }

    async fn prompt(
        &self,
        session_id: &str,
        input: PromptInput,
    ) -> ImResult<BoxStream<'static, AgentTurnEvent>> {
        self.prepare_mcp(input.workspace_path.as_deref()).await;
        let sel = self.resolve_session_selection(session_id).await;
        let (provider_id, model, effort) = (sel.provider_id, sel.model_id, sel.reasoning_effort);

        println!("[IM -> Agent] session={session_id} attachments={}", input.attachments.len());

        // Acquire execution lease + start tracked turn + persist user message so
        // `/resume` observes live tools in real time and displays real turn duration.
        let api_format = self
            .engine
            .resolve_provider(&model)
            .await
            .map(|p| p.provider.api_format)
            .unwrap_or(deepseek_code_core::native_engine::provider_manager::ApiFormat::OpenAI);
        let turn = chat_turns::admit_input(&self.db, session_id, &input, api_format)
            .await
            .map_err(ImError::Other)?;
        let Some(mut turn) = turn else {
            return Ok(Box::pin(futures::stream::empty()));
        };

        let messages = std::mem::take(&mut turn.messages);

        let session_origin = Some(match input.origin {
            Some(origin) => deepseek_code_core::prompt::SessionOrigin {
                surface: "im".to_string(),
                channel: Some(origin.channel_id),
                chat_type: Some(if origin.is_group { "group" } else { "direct" }.to_string()),
                account_id: (!origin.account_id.is_empty()).then_some(origin.account_id),
                sender_id: (!origin.sender_id.is_empty()).then_some(origin.sender_id),
                sender_name: origin.sender_name,
            },
            None => deepseek_code_core::prompt::SessionOrigin {
                surface: "im".to_string(),
                ..Default::default()
            },
        });

        let chat_req = ChatRequest {
            max_requests: None,
            response_schema: None,
            provider_id,
            effort,
            conversation_id: session_id.to_string(),
            context_boundary: turn.context_boundary.clone(),
            assistant_message_id: Some(turn.assistant_id.clone()),
            messages,
            model,
            system_prompt: None,
            standalone_frontend: false,
            max_tokens: None,
            workspace_path: input
                .workspace_path
                .map(|p| p.to_string_lossy().to_string()),
            temperature: None,
            top_p: None,
            reasoning_mode: None,
            session_origin,
        };

        // Pass `save_response = false` because we persist into the turn-linked `assistant_id`
        // row and record exact `elapsed_ms` via `finish_turn` (no duplicate assistant row).
        let engine_rx = self
            .engine
            .send_message_with_lease(chat_req, false, turn.lease.clone())
            .await
            .map_err(ImError::Other)?;

        Ok(chat_turns::stream(
            self.db.clone(),
            session_id.to_string(),
            turn,
            engine_rx,
            self.pending_tools.clone(),
            true,
        ))
    }

    async fn background_work(&self, session_id: &str) -> ImResult<BackgroundWork> {
        let (db, session) = (self.db.clone(), session_id.to_string());
        tokio::task::spawn_blocking(move || chat_turns::collect_background(&db, &session))
            .await
            .map_err(|e| ImError::Other(e.into()))?
            .map_err(ImError::Other)
    }

    async fn cancel(&self, session_id: &str) -> ImResult<()> {
        self.engine.cancel_turn(session_id).await;
        Ok(())
    }

    async fn compact(&self, session_id: &str) -> ImResult<String> {
        let sel = self.resolve_session_selection(session_id).await;
        let (provider_id_opt, model) = (sel.provider_id, sel.model_id);
        let provider_id = match provider_id_opt.filter(|s| !s.trim().is_empty()) {
            Some(id) => id,
            None => self
                .engine
                .resolve_provider(&model)
                .await
                .map(|r| r.provider.id)
                .ok_or_else(|| ImError::Protocol(format!("Cannot resolve provider for model `{model}`")))?,
        };
        let db_lease = self.db.clone();
        let sid_lease = session_id.to_string();
        let _lease = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let shard = db_lease.open_session(&sid_lease)?;
            shard.acquire_execution()
        })
        .await
        .map_err(|e| ImError::Other(e.into()))?
        .map_err(ImError::Other)?;

        let result = deepseek_code_core::services::compaction::compact(
            self.engine.as_ref(),
            self.db.as_ref(),
            session_id,
            &provider_id,
            &model,
            "",
        )
        .await
        .map_err(ImError::Other)?;

        let mut summary = format!("{} messages summarized", result.summarized_messages);
        if let (Some(before), Some(after)) = (result.context_tokens_before, result.context_tokens_after) {
            summary.push_str(&format!(" (~{before} -> ~{after} tokens)"));
        }
        Ok(summary)
    }

    async fn permission_mode(
        &self,
        session_id: &str,
        change: Option<&str>,
    ) -> ImResult<PermissionModeView> {
        let host = self.engine.permission_manager().clone();
        let (db, id) = (self.db.clone(), session_id.to_string());
        let change = change.map(str::to_owned);
        let (mode, bypass_available) = tokio::task::spawn_blocking(move || {
            chat_commands::permission_mode(db.as_ref(), &host, &id, change.as_deref())
        })
        .await
        .map_err(|e| ImError::Other(e.into()))?
        .map_err(ImError::Other)?;
        Ok(PermissionModeView { mode: mode.into(), bypass_available })
    }

    async fn settings_command(
        &self,
        workspace: Option<&Path>,
        command: &str,
        arg: &str,
    ) -> ImResult<String> {
        let mcp = self.engine.mcp_manager();
        self.prepare_mcp(workspace).await;
        chat_commands::run(&self.paths.data_dir, workspace, mcp.as_deref(), command, arg)
            .await
            .map_err(ImError::Other)
    }

    async fn respond_permission(
        &self,
        session_id: &str,
        request_id: &str,
        decision: PermissionDecision,
    ) -> ImResult<()> {
        let tool_use_id = self
            .pending_tools
            .lock()
            .await
            .remove(request_id)
            .unwrap_or_default();
        let behavior = match decision {
            PermissionDecision::AllowOnce | PermissionDecision::AllowSession => "allow",
            PermissionDecision::Deny | PermissionDecision::Cancel => "deny",
            PermissionDecision::Expired => deepseek_code_core::native_engine::tool_loop::APPROVAL_EXPIRED,
        };
        println!("[IM Approval]   session={session_id} answer={behavior}");
        self.engine
            .resume_scoped_answer(session_id, request_id, &tool_use_id, behavior.to_string(), true)
            .await
            .map_err(ImError::Other)?;
        Ok(())
    }

    async fn respond_question(
        &self,
        session_id: &str,
        request_id: &str,
        answer: QuestionAnswer,
    ) -> ImResult<()> {
        let tool_use_id = self
            .pending_tools
            .lock()
            .await
            .remove(request_id)
            .unwrap_or_default();
        let answer_text = answer
            .custom_text
            .unwrap_or_else(|| answer.selected.join(", "));
        self.engine
            .resume_scoped_answer(session_id, request_id, &tool_use_id, answer_text, false)
            .await
            .map_err(ImError::Other)?;
        Ok(())
    }

    async fn request_restart(&self, req: ImRestartRequest) -> ImResult<RestartSupport> {
        if let Some(tx) = self.restart_tx.lock().await.take() {
            let _ = tx.send(req);
        }
        Ok(RestartSupport::Scheduled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lets the fixture model call a tool that Auto leaves to its classifier.
    /// Returns whether the chat was asked, and denies.
    async fn asks(port: &CliAgentPort, session: &str) -> bool {
        use futures::StreamExt;
        let input = PromptInput {
            text: "list the resources".into(),
            attachments: vec![],
            mode: Default::default(),
            workspace_path: Some(port.paths.data_dir.parent().unwrap().join("work")),
            quote_text: None,
            origin: None,
        };
        let mut events = port.prompt(session, input).await.unwrap();
        let mut asked = false;
        while let Some(event) = events.next().await {
            match event {
                AgentTurnEvent::ApprovalRequested { request_id, .. } => {
                    asked = true;
                    port.respond_permission(session, &request_id, PermissionDecision::Deny).await.unwrap();
                }
                AgentTurnEvent::TurnCompleted { .. } => return asked,
                AgentTurnEvent::TurnFailed { error } => panic!("{error}"),
                _ => {}
            }
        }
        panic!("the turn did not finish");
    }

    #[tokio::test]
    async fn auto_asks_in_the_chat_and_each_session_keeps_its_permission_mode() {
        use axum::{routing::post, Json, Router};
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("work")).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let app = Router::new().fallback(post(|Json(body): Json<serde_json::Value>| async move {
            let messages = body["messages"].as_array().unwrap();
            let asked = messages.iter().rposition(|m| m["role"] == "user" && m["content"].to_string().contains("list the resources"));
            let answered = messages.iter().rposition(|m| m["role"] == "tool");
            let (delta, reason) = if asked < answered {
                (serde_json::json!({"content":"done"}), "stop")
            } else {
                let id = uuid::Uuid::new_v4().to_string();
                (serde_json::json!({"tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":"Workflow","arguments":"{}"}}]}), "tool_calls")
            };
            let chunk = serde_json::json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]});
            let end = serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}]});
            ([("content-type", "text/event-stream")], format!("data: {chunk}\n\ndata: {end}\n\ndata: [DONE]\n\n"))
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let port = fixture_port(root.path(), url);
        let work = root.path().join("work");
        let one = port.create_session(None, Some(&work)).await.unwrap().session_id;
        let two = port.create_session(None, Some(&work)).await.unwrap().session_id;

        // The turn must still wait while the chat accepts an answer.
        assert!(
            deepseek_code_core::native_engine::tool_loop::IM_ANSWER_WAIT.as_secs() as i64
                > deepseek_code_im::interactions::INTERACTION_TTL_SECS
        );

        // Auto without a classifier used to refuse this call unasked.
        assert!(asks(&port, &one).await);
        assert_eq!(port.permission_mode(&one, Some("dont-ask")).await.unwrap().mode, "dont-ask");
        assert!(!asks(&port, &one).await);

        // The other session is still in Auto.
        assert!(asks(&port, &two).await);
        assert_eq!(port.permission_mode(&two, Some("bypass")).await.unwrap().mode, "bypass");
        assert!(!asks(&port, &two).await);
        server.abort();
    }

    fn fixture_port(root: &Path, url: String) -> CliAgentPort {
        let provider = serde_json::from_value(serde_json::json!({
            "id":"fixture","name":"Fixture","base_url":url,"api_key":"fixture-only","api_format":"openai","enabled":true,
            "models":[{"id":"fixture","name":"Fixture","enabled":true,"input":["text","image"],"supports_web_search":false}],
        })).unwrap();
        let paths = RuntimePaths { data_dir: root.join("data") };
        let db = paths.open_database().unwrap();
        let providers = Arc::new(Mutex::new(ProviderManager::in_memory(
            vec![provider],
            paths.layout().config_file("providers.json"),
        )));
        let mcp_config = paths.data_dir.join("mcp-servers.json");
        std::fs::write(&mcp_config, r#"{"mcpServers":{}}"#).unwrap();
        deepseek_code_core::services::customization::save(
            &paths.data_dir,
            &serde_json::from_value(serde_json::json!({
                "tool_loading":{"Workflow":{"enabled":true,"on_demand":false}},
            })).unwrap(),
            &[],
        ).unwrap();
        let engine = im_engine(&paths, db.clone(), providers, Arc::new(McpServerManager::new(mcp_config)));
        CliAgentPort {
            paths: paths.clone(),
            db,
            engine: Arc::new(engine),
            app_config: Default::default(),
            default_model: (Some("fixture".into()), "fixture".into()),
            pending_tools: Default::default(),
            session_models: Default::default(),
            restart_tx: Default::default(),
            mcp_ready: Default::default(),
        }
    }

    #[tokio::test]
    async fn im_image_only_reaches_the_model_as_pixels_and_a_readable_path() {
        use axum::{routing::post, Json, Router};
        use deepseek_code_im::channel::{Attachment, AttachmentKind};
        use futures::StreamExt;
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = fixture_port(
            root.path(),
            format!("http://{}/v1", listener.local_addr().unwrap()),
        );
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let app = Router::new().fallback(post(move |Json(body): Json<serde_json::Value>| async move {
            tx.send(body).unwrap();
            ([("content-type", "text/event-stream")], concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"))
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let session = port
            .create_session(None, Some(&work))
            .await
            .unwrap()
            .session_id;
        let dir = port.paths.layout().im_attachments(&session);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.canonicalize().unwrap().join("photo.png");
        let data = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aY9sAAAAASUVORK5CYII=";
        use base64::Engine;
        std::fs::write(
            &path,
            base64::engine::general_purpose::STANDARD
                .decode(data)
                .unwrap(),
        )
        .unwrap();
        let input = PromptInput {
            text: String::new(),
            attachments: vec![Attachment {
                kind: AttachmentKind::Image,
                filename: "photo.png".into(),
                path,
                mime_type: None,
                transcript: None,
            }],
            mode: Default::default(),
            workspace_path: Some(work),
            quote_text: None,
            origin: None,
        };
        let mut events = port.prompt(&session, input).await.unwrap();
        while let Some(event) = events.next().await {
            if let AgentTurnEvent::TurnFailed { error } = event {
                panic!("{error}");
            }
        }
        let requests = std::iter::from_fn(|| rx.try_recv().ok()).collect::<Vec<_>>();
        assert!(requests
            .iter()
            .any(|body| body["messages"]
                .as_array()
                .is_some_and(|messages| messages.iter().any(|msg| {
                    let content = msg["content"].to_string();
                    msg["role"] == "user"
                        && content.contains("photo.png")
                        && content.contains("data:image/png;base64,")
                }))));
        server.abort();
    }

    #[test]
    fn minimal_effort_survives_im_selection() {
        use deepseek_code_core::db::session_store::settings::Effort;
        assert_eq!(effort_to_string(Effort::Minimal), "minimal");
    }

    #[tokio::test]
    async fn daemon_workspace_matches_the_persisted_default() {
        let dir = tempfile::tempdir().unwrap();
        let state = ImStateStore::open(dir.path().join("state.json")).unwrap();
        let explicit = dir.path().canonicalize().unwrap();
        daemon_workspace(&state, None).await.unwrap();
        assert_eq!(daemon_workspace(&state, Some(explicit.clone())).await.unwrap(), Some(explicit.clone()));
        assert_eq!(state.read(|s| s.settings.default_workspace.clone()).await, Some(explicit.clone()));
        assert!(daemon_workspace(&state, Some(explicit.join("state.json"))).await.is_err());
        assert_eq!(daemon_workspace(&state, None).await.unwrap(), Some(explicit));
    }

    #[test]
    fn daemon_pid_guard_only_removes_matching_pid() {
        let dir = tempfile::tempdir().unwrap();
        let rec1 = DaemonRecord {
            pid: 11111,
            started_at: Utc::now(),
            workspace: Some(PathBuf::from("/tmp/ws1")),
            model: Some("deepseek-chat".into()),
            data_dir: dir.path().to_path_buf(),
        };
        write_daemon_record(dir.path(), &rec1).unwrap();
        let guard1 = DaemonPidGuard {
            path: daemon_record_path(dir.path()),
            pid: 11111,
        };
        // Overwrite with a newer daemon PID before the old guard drops.
        let rec2 = DaemonRecord {
            pid: 22222,
            ..rec1.clone()
        };
        write_daemon_record(dir.path(), &rec2).unwrap();
        drop(guard1);
        let kept = read_daemon_record(dir.path()).expect("newer daemon.json should remain");
        assert_eq!(kept.pid, 22222);

        let guard2 = DaemonPidGuard {
            path: daemon_record_path(dir.path()),
            pid: 22222,
        };
        drop(guard2);
        assert!(read_daemon_record(dir.path()).is_none());
    }
}
