---
name: dc-im-qq-docs
description: "通过 QQ 机器人和 ImNotify 推送私聊或群聊消息与附件，扫码或用 AppID 接入，核对 OpenID、回复额度和待发队列。"
whenToUse: "用户要求接入 QQ 机器人、通过 QQ 发消息或文件、排查 QQ 登录、附件或通知未到达时使用。"
user-invocable: true
---

# QQ 机器人接入与推送

## 已有账号：确认目标后发送

1. 按需调用 `ToolLoad({"names":["ImNotify"]})`，再用 `ImNotify({"action":"list_targets","channel":"qq"})`。核对 `connected_accounts` 的 `account_id`（机器人 AppID）及同一账号的 `recipients`。不要用备注、普通 QQ 号、群号或其他机器人的 OpenID 猜测收件人。
2. 私聊用 `user:<openid>`，群聊用 `group:<group_openid>`，不传 `thread_id`。只有扫码绑定且记录了绑定人 OpenID 的账号才有默认私聊目标，优先显式指定。列表为空时先让本人在受限监听下私聊机器人发 `/help`，收到指令列表后重新核对。只有一个候选也不能证明是本人。未授权不要拉群或发群消息。
3. 主动推送无需重启监听。以下仅为示例，替换占位符，每次只执行用户要求的调用：

   ```text
   ImNotify({"action":"send","channel":"qq","account_id":"机器人AppID","chat_id":"user:已核实的OpenID","text":"构建完成。"})
   ImNotify({"action":"send","channel":"qq","account_id":"机器人AppID","chat_id":"user:已核实的OpenID","file_path":"./report.zip","text":"测试报告"})
   ```

4. 每次一个非空本地普通文件，相对路径以当前工作目录为准。上限 200 MiB。图片和音频各至多 20 MiB，MP4 至多 30 MiB，超过分类上限或其他格式按普通文件发送。不转码。超过 3 MiB 自动分片。`text` 可省略；有说明时先发文件，拿到消息回执后另发一条文字。额度紧张时只发文件。
5. `sent` 代表平台受理，文件的 `message_id` 对应附件消息，不是已读回执。核对本人收件端是否可打开。若提示 `file already sent`，只核对说明，不要重发文件。超时或回执缺失先只读核对，不自动重试。
6. `queued` 是待发，不能报告为已送达或重新提交。保持原路径、文件内容和监听可用。回复窗口为 60 分钟，每条私聊 4 条、每条群 @ 5 条；同一聊天的新私信或群 @ 会触发补发。待发记录最多保留 24 小时，整个数据目录最多 20 条。附件丢失不会改为只发说明。`ambiguous_target` 表示未发，需核实账号或聊天。

## 接收附件

- `dcl im run` 可收私聊（`C2C`）和群 @（`GROUP_AT`）中的单件或多件附件，说明可省略。仅下载 QQ 网关实际提供可用官方 CDN 地址的附件。
- 先检查 `allowed_senders` 和群聊提及，再下载，不跟随跳转。每批前 10 个，单件 20 MiB、合计 50 MiB 封顶。超限或失败会提示，说明保留且不执行斜线指令。
- 保存到 `<数据目录>/cache/tool-outputs/im-inbound`。图片按视觉/OCR 能力和输入预算处理；音频用模型原生能力或已配置的 `dcl voice-config` 转写服务，否则只提供路径。视频和其他文件提供路径，不保证识别。

## 新接入

1. 先检查 `dcl im --json`，不要重复创建账号。测试使用独立私有数据目录，下面命令中的目录须保持一致。新建机器人用 `dcl --data-dir "/path/to/private-data" im login qq`，让本人用手机 QQ 扫终端二维码并确认。不要转发二维码或绑定链接。
2. 已有 [QQ 开放平台](https://q.qq.com) 机器人时，改用 AppID 和 AppSecret。加载 `dc-vault`，在前台 Brush 运行 `dc-vault list qq --json`，核对实际字段后替换下列示例引用。无 Vault 权限时等待用户在空闲终端发消息，不索要或展示明文。不要打印状态文件、令牌和分片签名地址。

   ```bash
   DCL_IM_QQ_APP_SECRET=vault://qq/app_secret dcl --data-dir "/path/to/private-data" im login qq --app-id APPID
   dcl --data-dir "/path/to/private-data" im --json
   ```

3. 登录成功只表示换取令牌成功。监听前将 `settings.allowed_senders.qq` 限制为已核实的本人发送者 OpenID 字符串数组（不含 `user:`）；空数组不限制，设置对同目录全部 QQ 账号生效。未知本人身份时先核实，不启动开放监听。使用同目录的 `dcl --data-dir "/path/to/private-data" im run`，不要重复启动。私聊发送 `/help` 验证网关，再验证推送和附件。
4. 上传失败检查文件、大小、格式和平台权限；消息被拒检查目标及额度。不要将上传完成当作消息已发，不要公开文件链接代替发送。经授权后用 `dcl im disconnect qq --account "机器人AppID"` 在对应目录断开；省略账号会移除所有 QQ 账号。
