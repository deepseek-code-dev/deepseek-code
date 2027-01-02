---
name: dc-im-discord-docs
description: 配置 dcl im 内置 Discord 机器人、Gateway 与最小权限，核对私聊、频道、线程和审批，用 ImNotify 发送 Discord 消息、图片和文件。
---

## 接入与准入

1. `/im discord` 查看步骤。在 https://discord.com/developers/applications 建应用，在 Bot 打开 Message Content Intent 并保存。走 Gateway，不填 Interactions Endpoint URL，不用 dsh-im。
2. OAuth2 URL Generator 选 bot，仅授予 View Channels、Send Messages、Send Messages in Threads、Attach Files、Read Message History（274878008320），用生成的链接邀请。语音仅另加 Connect 和 Speak（合计 274881154048），不要 Administrator 或创建线程权限。
3. 登录前先运行 `dcl im allow discord <用户 ID>`，只放行可信用户的数字 ID（`--remove` 移除，不带 ID 查看），空名单不限制；限制机器人可见频道。群内回答和审批对该频道或线程可见。不要把显示名当 ID。
4. 在用户自己的终端运行 `dcl im login discord`，由用户在隐藏提示下输入 Bot Token。不要在对话、参数、脚本或日志中放令牌，不读出 state.json。登录核对机器人名称后保存。用 `dcl im status --json` 看账号；`dcl im run` 和 Desktop 共用账号，同一时间只由一个宿主监听。
5. 私聊直接发，在频道或线程中明确 @机器人，例如 `@机器人 /help`。Gateway 4014 检查 Intent，4004/HTTP 401 重新登录，403 检查频道权限和线程状态。按钮不工作检查 Interactions Endpoint URL。429 会有限重试；发送结果不确定时先核对，不能盲目重发。

语音仅在启用 `discord-voice` 的构建可用（默认关闭）。使用本机 TinyASR；缺模型时由用户运行 `dcl voice-config local --model tinyasr`。征得参与者同意后，明确列入白名单的本人先进入语音频道，在同服务器已有文字线程发送 `@机器人 join`，公开公告后才录音。转写文字在该线程可见。安装了本机语音（`dcl phone setup`）时，名单内用户可以点名出声提问，例如“助手，刚才定了什么？”，机器人只对这类问题出声回答；`dcl im voice --off` 关闭，`--name 名字` 换称呼。否则机器人静音。发送 `@机器人 leave` 停止；无人、60 分钟或 512 MiB 也会停止。空名单不允许入会。不得代发入会命令或上传录音。

## 主动推送

先执行 `ImNotify({"action":"list_targets","channel":"discord"})`。确认用户授权的账号、目标和文件。`chat_id` 是私聊频道或服务器文字频道 ID，不是用户 ID；线程要原样带上返回的父 `chat_id` 和 `thread_id`。找不到时让目标先私聊或在线程中 @机器人，不猜 ID。示例中的 ID 要替换，非线程去掉 `thread_id`：

`ImNotify({"action":"send","channel":"discord","account_id":"11","chat_id":"22","thread_id":"33","text":"报告","file_path":"./report.zip"})`

纯文字去掉 `file_path`。一次上传一张图片或一个文件，最多 10 MiB。接收每条最多 10 件、大小不限，磁盘空间不足时拒收；先准入再下载。不要分享签名下载链接。
