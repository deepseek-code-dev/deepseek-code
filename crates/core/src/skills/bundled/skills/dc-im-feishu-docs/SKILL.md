---
name: dc-im-feishu-docs
description: "用 ImNotify 通过国内飞书机器人发送文字、文件、图片、语音或视频。接入飞书企业自建应用、配置长连接、核实单聊收发，排查权限和目标缺失。"
whenToUse: "用户要求用国内飞书（feishu）机器人给本人、指定会话或话题发送通知和附件，或接入、验证、排查 dcl im 的飞书渠道时使用。国际版 Lark 另用 dc-im-larksuite-docs。"
user-invocable: true
---

# 国内飞书机器人接入与推送

国内飞书用 `open.feishu.cn` 和 `feishu`。国际版 Lark 用 `open.larksuite.com` 和 `lark`，改用 `Skill({"skill":"dc-im-larksuite-docs"})`。两边的应用凭据和会话 ID 不能混用。

## 已有机器人：用 ImNotify 主动推送

只推送时先查目标，不要新建应用、重复登录或重启。以下是工具调用，不是终端命令。若工具尚未加载，先调用 `ToolLoad({"names":["ImNotify"]})`。

1. 调用 `ImNotify({"action":"list_targets","channel":"feishu"})`。从 `connected_accounts` 核对机器人的 `display_name` 和 `account_id`（App ID），再从 `recipients` 找同渠道、同账号的 `chat_id`。旧版可能返回其他渠道，逐项核对。
2. 机器人备注不是收件人。不要仅凭列表里只有一个 ID 就认定是本人。无法区分时，先记录目标列表，在用户指定的单聊中给机器人新发 `/help`，确认收到新命令列表，再核对新增会话。如果仍有歧义，先请用户确认，不要试发。`reply_only: true` 表示只记录过机器人回复，不代表已建立模型会话；发送时必须明确 `chat_id`。旧版可能要有普通对话后才列出会话。
3. 核实收件范围和文件，替换占位符，按需选一种调用。话题还需传同一账号和会话列出的 `thread_id`，不要自动改投群主会话。

   ```text
   ImNotify({"action":"send","channel":"feishu","account_id":"cli_xxx","chat_id":"oc_xxx","text":"构建完成。"})
   ImNotify({"action":"send","channel":"feishu","account_id":"cli_xxx","chat_id":"oc_xxx","file_path":"./report.txt","text":"报告见附件。"})
   ```

4. 核对渠道、账号、会话、`status` 和 `message_id`。`sent` 是平台接收，不是已读。`ambiguous_target` 表示尚未发送，明确目标再试。超时或结果不明时先查收件端，不要盲目重发。

### 附件与验收

- 每次传一个非空本地文件，最大 30 MiB。相对路径从工作目录解析。只发附件就省略 `text`；同时传入时，先发附件，再单独发说明，回执对应附件。若明确提示附件已发、说明失败，只补发文字。
- JPEG、PNG、WebP、GIF、TIFF、BMP、ICO 不超过 10 MiB 时作为图片发送。`.opus` 发语音，`.mp4` 发带通用封面的视频。其余文件（包括 MP3 和更大的图片）按文件发送，不转码。
- 用无敏感信息的小 TXT 实测，核对下载内容和说明顺序。图片要能加载，语音要能播放，视频要有封面并能播完。语音显示 `0:00` 不一定是空文件：检查源文件时长和上传端是否提交毫秒 `duration`。支持时长的版本从 Ogg Opus 或 MP4 头读取，无法识别时仍会上传原件。
- 文字能发但上传报 `99991672`，先看错误列出的租户权限，按下文检查发送应用的资源权限，不要重新登录或改云盘权限。

## 接入或排查 dcl im

1. 在 `https://open.feishu.cn/app` 核对组织和目标企业自建应用。已有应用先检查 **Bot**、权限、事件和发布状态。需要新建时选 **Create Custom App**，添加 **Bot**。不要修改无关应用。
2. 在 **Permissions & Scopes → Tenant token scopes** 开通单聊接收 `im:message.p2p_msg:readonly`、机器人发送 `im:message:send_as_bot`。仅在需要群 @ 时再加 `im:message.group_at_msg:readonly`。发附件优先用 `im:resource:upload`；若只有 `im:resource`，核对 **Upload file** 和 **Upload image**，先取得用户对附带读取权限的同意。添加后刷新，若为 **Added** 且显示 **The current changes have been published**，无需额外发版。
3. 先用 `dcl im --json` 查看 `feishu` 账号。未配置时从 **Credentials & Basic Info** 核对 App ID，加载 `dc-vault`，在前台 Brush 查询 `dc-vault list feishu --json`。没有匹配凭据时，若控制台用普通 `span` 显示 App Secret，不能用 `browserUse.saveToVault()` 直接导入；请用户在 `/vault` 添加，不要读剪贴板、截图、索要明文或重置密钥。用实际 Vault 引用和 App ID 登录：

   ```bash
   DCL_IM_FEISHU_APP_SECRET=vault://feishu/app_secret dcl im login feishu --app-id cli_xxx --name "研发飞书"
   ```

   `10014` 先检查 App ID 和 App Secret 是否属于同一个国内飞书应用。确认登录成功后核对账号，不展示含凭据的 `state/im/state.json`。
4. 同一数据目录只启动一个监听。没有监听时，指定用户的工作目录运行 `dcl im run --workspace /path/to/project`。新增飞书账号或更换凭据后要重启原监听，不能依赖微信的热加载机制。若由 Linux 用户服务管理，先确认没有在途任务，再用 `systemctl --user restart dcl-im.service` 和 `systemctl --user is-active dcl-im.service`，不要另起进程。
5. **Events & Callbacks** 选择长连接，订阅租户事件 `im.message.receive_v1`。先运行监听再保存长连接方式。若需发布，确认用户已授权、可用范围包含测试账号且没有扩大范围，再提交并等待 **Released**。
6. 在国内飞书客户端或 `https://www.feishu.cn/next/messenger` 中搜索应用，核对 **BOT** 和单聊标题。新发 `/help` 并确认新回复包含 `/new`、`/list`、`/workspace`，不要把历史消息当成结果。这个测试不调用模型。若没有回复，检查监听、长连接、事件及应用范围；若仅普通问题失败，再排查模型。主动推送成功不能代替入站验证。

只在用户要求时执行 `dcl im disconnect feishu --account "账号ID"`。省略 `--account` 会移除所有国内飞书账号。
