---
name: dc-im-telegram-docs
description: "用 ImNotify 通过 Telegram Bot 发送文字、图片、动图、语音、音频、视频或文件，核对私聊与话题；通过 BotFather 接入和排查 dcl im 长轮询。"
whenToUse: "用户要求用 Telegram（TG）机器人通知本人、向指定聊天上传附件，或创建、接入、验证和排查 DeepSeek Code Telegram 渠道时使用。"
user-invocable: true
---

# Telegram 机器人接入和推送

## 已有机器人：先核对目标

1. 主动推送不要求运行监听。若工具尚未加载，先 `ToolLoad({"names":["ImNotify"]})`。调用 `ImNotify({"action":"list_targets","channel":"telegram"})`，在 `connected_accounts` 中核对机器人账号。Telegram Desktop 登录的是人，不等于 `dcl im` 已接入机器人。
2. `account_id` 是机器人账号 ID，`chat_id` 是收件会话 ID，二者不能互换。`display_name` 是机器人备注，不是收件人。私聊不能用手机号、联系人的用户名或机器人链接代替 `chat_id`。保持 ID 为字符串，保留群 ID 的负号。
3. 在同一账号的 `recipients` 中核对目标。若尚无记录，先让本人打开正确的机器人、点 Start 并在监听运行时发 `/help`，收到回复后再列出目标。`reply_only: true` 也可以明确指定。不能仅凭只有一条记录就判断是本人；不确定时先确认，不试发给候选人。
4. 只向授权的目标发。私聊默认省略 `thread_id`；只有用户指定话题时才传同一账号和聊天下已知的正整数 `thread_id`。未知话题不能改投主聊天，私聊失败不能改发群。下面是工具调用，替换占位符后只执行所需的一条：

   ```text
   ImNotify({"action":"send","channel":"telegram","account_id":"机器人账号ID","chat_id":"已核实的私聊ID","text":"构建完成。"})
   ImNotify({"action":"send","channel":"telegram","account_id":"机器人账号ID","chat_id":"已核实的私聊ID","file_path":"./report.zip","text":"测试报告"})
   ```

5. 核对返回的账号、聊天、话题和 `message_id`。`sent` 表示平台受理，不是已读；`ambiguous_target` 表示未发送。网络中断、超时、非 JSON 或缺少消息 ID 时结果不明，先查收件端，不自动重发。

## 接收附件

- `dcl im run` 可收单件或多件，私聊说明可省略。同一发送者在同一会话中的同一相册合并处理，默认等 10 秒。群内默认须在说明中提及正确的 `@<bot_username>`，只回复机器人或写斜线指令不会触发下载。
- 先检查 `allowed_senders` 和群聊提及，再下载，不跟随跳转。每批前 10 个，大小不限（Telegram 只允许机器人下载 20 MB 以内的文件），磁盘空间不足时拒收。拒收或失败会提示，说明保留且不执行斜线指令。
- 保存到 `<数据目录>/data/im/<会话 ID>/attachments`。图片按视觉/OCR 能力和输入预算处理；音频用模型原生能力或已配置的 `dcl voice-config` 转写服务，否则只提供路径。视频和其他文件提供路径，不保证识别。

## 发送附件

- 每次一个非空本地普通文件，`file_path` 相对当前工作目录，最大 50 MiB。附带的 `text` 是同一条消息的说明，最多 1024 个字符，可以省略。过长时先缩短；不要在附件失败后只发说明冒充成功。
- PNG、JPEG 不超过 10 MiB 发照片，超过按文档；GIF 发动画，MP4 发视频，MP3、M4A 发音频，有可读时长的 Ogg Opus（`.ogg`、`.opus`）发语音。其余按文档，不自动转码。照片还受 Telegram 尺寸和比例限制。
- 新接入只在核实的本人私聊验收。先发文字并确认收件人，再按需验证图片、动图、语音时长与播放、音频、视频和文件下载；分别记录平台回执与收件端结果。不要从单聊推断群或话题已经验证。

## 新接入：BotFather 与监听

1. 仅在用户授权时建号。打开 Telegram 官方认证的 `@BotFather`（`https://t.me/BotFather`），先用 `/mybots` 核对已有机器人。需要新建才发送 `/newbot`，依次填写显示名和 5–32 位用户名（英文字母、数字、下划线，以 `bot` 结尾，不含 `@`）。只在明确提示已占用时换名。界面变化或工具中断先只读核实最后一步和公开链接，不重复提交。
2. 不截图、输出、记录或索要令牌明文，不展示含令牌的 API 地址。加载 `dc-vault`，在前台 Brush 执行 `dc-vault list telegram --json`。核对字段归属再使用；需要保存新凭据时严格按该技能操作，没有安全导入路径时由用户在 `/vault` 本地添加。自动续接没有权限时等用户在空闲终端直接发消息。
3. **接入前**核实哪个进程会自动加载账号。测试使用独立数据目录，在监听接收消息前把 `settings.allowed_senders.telegram` 限制为已核实的本人数字 ID（字符串数组）。空数组不限制；同一数据目录内该设置对所有 Telegram 机器人生效。不要覆盖其他账号的设置或为了测试重启共享监听。
4. 下面是前台 Brush 示例。替换目录和不带 `@` 的机器人用户名，核对 Vault 字段名。CLI 将凭据另存到该数据目录的 `state/im/state.json`；不要回显或提交。`login` 不在线验密。

   ```bash
   DCL_IM_TELEGRAM_TOKEN=vault://telegram/bot_token dcl --data-dir "/path/to/private-data" im login telegram --robot-code example_bot --name "个人助手"
   dcl --data-dir "/path/to/private-data" im --json
   ```

5. 只在需要接收入站且没有其他轮询者时运行 `dcl --data-dir "/path/to/private-data" im run`。已有监听约每两秒检查账号变更。同一令牌只能有一个 `getUpdates` 消费者，不能同时使用 Webhook。私聊发 `/help` 收到命令列表才算收发正常。工具会话也要使用对应数据目录。
6. 401 核对令牌归属和有效性；403 核对会话及机器人权限；409 查重复轮询或已有 Webhook，不擅自删除；429 遵守 `retry_after`。仅在获授权后用 `dcl im disconnect telegram --account "账号ID"` 在对应数据目录断开指定机器人，省略账号会移除全部 Telegram 账号。
