---
name: dc-im-dingtalk-docs
description: "用 ImNotify 通过钉钉企业内部机器人发送单聊通知、图片、语音、视频或文件，核对员工与群目标。配置应用权限和可见范围，区分固定群 Webhook。"
whenToUse: "用户要求用钉钉（DingTalk）机器人推送消息、上传附件，或接入、验证、排查 dcl im 的钉钉渠道时使用。"
user-invocable: true
---

# 钉钉机器人接入与推送

## 已接入：先核对账号和收件人

主动推送不需要启动监听。不要为了发消息新建应用、重复登录或重启服务。以下 `ImNotify` 示例是工具调用；若尚未加载，先调用 `ToolLoad({"names":["ImNotify"]})`。

1. 调用 `ImNotify({"action":"list_targets","channel":"dingtalk"})`。在 `connected_accounts` 核对渠道、备注、精确的 `account_id` 和 `fixed_group_webhook`。备注是机器人名，不是收件人。如果旧版缺少该标记，先确认账号类型和版本能力，不能把未知账号当作可选人的应用机器人。
2. `fixed_group_webhook: false` 才使用下面的应用示例。`recipients` 不是企业通讯录，列表为空不代表账号失效。单聊需要同一组织的员工 `userId`（也叫 `staffId`），可由已核对的通讯录或本人单聊事件的 `senderStaffId` 确认。不是手机号、昵称、CorpId、AgentId、应用 ID 或单聊 conversationId。不能确定时先请用户确认，不向候选人试发。
3. 核对具体文件和接收范围，替换占位符后按需选一次调用。单聊可用原始员工 ID 或 `user:` 前缀。只有明确要求发到已核实的群且机器人已加入该群，才用 `group:<openConversationId>`。不要传 `thread_id`，不要在失败后改投群。

   ```text
   ImNotify({"action":"send","channel":"dingtalk","account_id":"应用的ClientID","chat_id":"user:员工userId","text":"构建完成。"})
   ImNotify({"action":"send","channel":"dingtalk","account_id":"应用的ClientID","chat_id":"user:员工userId","file_path":"./report.zip"})
   ```

4. 核对回执中的渠道、账号、会话、`status` 与 `message_id`。`sent` 表示平台受理，应用消息的 `processQueryKey` 不是已读证明。`ambiguous_target` 表示未发送。员工无效、受限或被过滤时应检查用户 ID、可用范围或限流。超时或结果不明时先核对收件端，不能盲目重发。

**固定群 Webhook**：`fixed_group_webhook: true` 时，只能向已保存 URL 绑定的群发 Markdown。先独立核实群，明确传精确 `account_id` 和非空的群名标记 `chat_id`。标记不能改投其他群；不接受 `user:`、`group:` 或附件。`webhook:` 开头的回执 ID 是本地标记。用户要发给个人时绝不能使用这种账号。

## 附件与收件端验收

- `file_path` 每次一个非空本地文件，相对路径按当前工作目录解析。上限 20 MiB，语音 2 MiB。PNG、JPEG、GIF、BMP 按图片，Ogg Opus（`.ogg` / `.opus`）和 AMR 按语音，MP4 按带通用封面的视频发送。语音、视频必须能读出时长。不自动转码；其他扩展名按普通文件尝试上传，平台仍可能拒绝。
- 仅发附件时省略 `text`。同时传入会先发附件，再单独发说明；回执对应附件。若报告 `attachment(s) already sent`，先核实缺少哪条，只补缺失的部分。文字正常但上传失败时检查 `qyapi_base`、文件格式和大小，别重置密钥。
- 新接入先向本人单聊发送一次无敏感信息的测试文字。确认收件人后再测 PNG、Ogg Opus、MP4 及 ZIP，分别检查图片加载、语音和视频播放、ZIP 下载与解压。单聊验收不代表已验证群发或入站。

## 新接入：企业内部应用

1. 在 `https://open-dev.dingtalk.com/` 核对组织和登录人。先查已有应用。经授权需要新建时走「应用开发 → 企业内部应用 → 钉钉应用 → 创建应用」，名称只用汉字、英文字母和数字，不含空格。旧「机器人」入口会提示迁移。
2. 在「添加应用能力」添加机器人，开启「机器人配置」。可复用应用名称和图标，填写简介、描述，上传无敏感信息的消息预览图。选 Stream 模式可免填公网回调。机器人页的「发布」只保存能力，还需发布应用版本。
3. 在「权限管理」核对企业内机器人发消息权限 `qyapi_robot_sendmsg` 和上传媒体所需的基本权限 `qyapi_base`。已有权限不重复开通，不为推送额外申请通讯录读取权限。
4. 「版本管理与发布 → 创建新版本」核对待发布内容含机器人。本人测试选「仅我可见」，保存后核对范围和创建人再确认发布。不能满足授权范围就停在发布前。发布后从历史列表打开所发版本，等创建人和版本描述加载完成，确认「已上线」及实际可见范围。不要把下一版草稿或加载中的默认选项当作已生效配置。
5. 在「凭证与基础信息」核对 Client ID（原 AppKey）及 Client Secret（原 AppSecret），在机器人页单独核对 RobotCode。加载 `dc-vault`，在前台 Brush 运行 `dc-vault list dingtalk --json`，只用匹配的引用。缺密钥时请用户在 `/vault` 添加，不索要明文、不读剪贴板、不展示 IM 状态文件。示例中两个 ID 都需换成真实标识：

   ```bash
   DCL_IM_DINGTALK_APP_SECRET=vault://dingtalk/app_secret dcl im login dingtalk --app-id 应用的ClientID --robot-code 机器人的RobotCode --name "研发钉钉"
   ```

6. 用 `dcl im --json` 或 `list_targets` 确认保存的账号。登录不在线验密，以真实单聊验收为准。`dcl im run` 不建立钉钉 Stream 入站连接；平台选择 Stream 不代表 CLI 能接收 `/help`。不要为主动推送暴露公网端口。

仅在用户要求时用 `dcl im disconnect dingtalk --account "账号ID"` 断开指定账号；省略 `--account` 会移除所有钉钉账号。
