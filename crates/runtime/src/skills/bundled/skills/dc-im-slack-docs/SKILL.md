---
name: dc-im-slack-docs
description: "通过 Slack 和 ImNotify 发送私信、话题回复和文件，使用应用清单配置 Socket Mode，排查文件权限与回执。"
whenToUse: "用户希望接入 Slack、通过 Slack 机器人通知本人或向指定会话发送附件、排查 Slack 登录或收发时使用。"
user-invocable: true
---

# Slack 接入与文件推送

## 已有账号：先核对收件人

1. 不必为主动发送重启监听。按需用 `ToolLoad({"names":["ImNotify"]})`，再调用 `ImNotify({"action":"list_targets","channel":"slack"})`。核对工作区和 `connected_accounts` 的 `account_id`（机器人用户 ID），再核对同一账号的 `recipients`。机器人备注不是收件人。
2. `chat_id` 是会话 ID：私信一般为 `D…`，频道为 `C…` 或 `G…`。不能把人的 `U…`、邮箱、显示名或频道名当作私信 ID。若无记录，在已限制访问的监听下，让本人从 Slack 的 Apps → 应用 → Messages 发 `@DeepSeek Code /help`，收到列表后重新核对。不能仅凭只有一个候选人就认定是本人。
3. 仅向授权的会话发送，先在本人私信验证文字。向指定话题发时，还要传同一账号、同一聊天中已知的 `thread_id`，值是父消息时间戳 `thread_ts` 原字符串。不可改投主频道。以下替换占位符，只执行所需调用：

   ```text
   ImNotify({"action":"send","channel":"slack","account_id":"机器人账号ID","chat_id":"已核实的私信ID","text":"构建完成。"})
   ImNotify({"action":"send","channel":"slack","account_id":"机器人账号ID","chat_id":"已核实的私信ID","file_path":"./report.zip","text":"测试报告"})
   ```

4. `file_path` 每次一个非空普通文件，相对路径从当前工作目录解析，本地上限 1 GB（1,000,000,000 字节）。图片、音视频和其他文件均作为 Slack 文件分享，不转码。`text` 可省略，有值时为同一次分享的 `initial_comment`。
5. `sent` 表示平台受理，不是已读。文字回执是消息时间戳；附件回执 `message_id` 是 `F…` 文件 ID，不能用作话题或编辑时间戳。检查收件端能否打开、下载。`ambiguous_target` 表示未发。超时或完成回执缺失先只读核对，不能重发、只补文字或公开文件链接。

## 接收附件

- `dcl im run` 可收私信（含 `file_share`）和频道 `app_mention` 中的单件或多件附件，说明可省略。话题中继续 @ 机器人沿用原会话。
- 先检查 `allowed_senders` 和频道提及，再下载，不跟随跳转。每批前 10 个，单件 20 MiB、合计 50 MiB 封顶。超限或失败会提示，说明保留且不执行斜线指令。
- 保存到 `<数据目录>/cache/tool-outputs/im-inbound`。图片按视觉/OCR 能力和输入预算处理；音频用模型原生能力或已配置的 `dcl voice-config` 转写服务，否则只提供路径。视频和其他文件提供路径，不保证识别。

## 新接入与权限

1. 先确认用户授权的工作区。运行 `dcl -p "/im slack manifest"`，在 `https://api.slack.com/apps?new_app=1` 选择 Paste a manifest，用 YAML 清单创建应用。核对 Socket Mode、Interactivity、`app_mention`、`message.im`。清单的 **Bot Token Scopes** 包含 `files:read`（接收）和 `files:write`（发送）。旧应用新增权限后须重新安装到该工作区并重新授权，不替换无关配置。
2. 机器人令牌 `xoxb-` 用于 Web API。应用级令牌 `xapp-` 在 Basic Information → App-Level Tokens 创建，需 `connections:write`。不能互换。不要截图、输出或记录令牌、WebSocket 地址、上传签名地址和状态文件。加载 `dc-vault`，前台 Brush 执行 `dc-vault list slack --json`，核对字段再引用。没有 Vault 权限时等待用户从空闲终端发消息，不索要明文。
3. 监听会热加载。测试用独立数据目录，并在监听前把 `settings.allowed_senders.slack` 限制为本人用户 ID 的字符串数组。空数组不限制；影响该目录内全部 Slack 账号。下面为前台 Brush 示例，替换目录及实际凭据引用：

   ```bash
   DCL_IM_SLACK_TOKEN=vault://slack/bot_token DCL_IM_SLACK_APP_TOKEN=vault://slack/app_token dcl --data-dir "/path/to/private-data" im login slack
   dcl --data-dir "/path/to/private-data" im --json
   dcl --data-dir "/path/to/private-data" im run
   ```

4. 登录依次验证 `auth.test` 和 `apps.connections.open`，不等于有文件权限。使用同一数据目录；已有监听不要重复启动。Slack 会拦截行首 `/`，在私信选中实际机器人提及后加 `/help`。没有授权不要邀请机器人入群或测试频道。
5. `missing_scope` 检查对应的文件权限和重新授权；`not_in_channel`、`channel_not_found` 检查工作区、成员身份与 ID；连接失败核对应用级令牌。获授权后用 `dcl im disconnect slack --account "账号ID"` 在对应目录断开，省略账号会移除所有 Slack 账号。
