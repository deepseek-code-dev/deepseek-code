---
name: dc-im-larksuite-docs
description: "用 ImNotify 通过国际版 Lark 机器人推送文本、图片、音视频和文件，核对发送账号、单聊、群聊或话题及发送结果。也用于创建机器人、接入 dcl im、配置长连接和开机自启、排查收不到消息或不回复。"
whenToUse: "用户要求通过国际版 Lark 机器人给本人、指定用户或群聊发通知或附件，查询 ImNotify 推送目标，或配置、排查 dcl im 的 Lark 账号和监听时使用。"
user-invocable: true
---

# 国际版 Lark 消息推送与机器人接入

国际 Lark 用控制台 `open.larksuite.com` 和渠道 `lark`。国内飞书用 `open.feishu.cn` 和渠道 `feishu`，请改用 `Skill({"skill":"dc-im-feishu-docs"})`。机器人名称、工作区由用户指定。

## 用 ImNotify 主动推送消息

已有机器人时直接查目标，不用新建应用、重新登录或重启监听。以下是工具调用，不是终端命令。

1. 如果工具尚未加载，调用 `ToolLoad({"names":["ImNotify"]})`。再调用 `ImNotify({"action":"list_targets","channel":"lark"})`。已知账号时可再传 `account_id` 缩小范围。`reply_only: true` 表示仅有回复记录（例如 `/help`），不能省略 `chat_id`。
2. 在 `connected_accounts` 中用 `display_name` 找到用户指定的**发送机器人**，记下 `account_id`。在 `recipients` 中匹配同一 `channel` 和 `account_id`，再核对目标 `chat_id`。机器人名称不是收件人姓名，只有一个会话也不能据此认定是本人单聊。
3. 只向用户指定且已核实的会话发送。把下面的占位符换成查到的值，正文换成用户要发的内容。显式传渠道、机器人账号和会话 ID；要发到已有话题，再传同一会话返回的 `thread_id`，不要改投群主会话。

   ```text
   ImNotify({"action":"send","channel":"lark","account_id":"cli_xxx","chat_id":"oc_xxx","text":"任务已完成。"})
   ```

4. 核对返回的 `channel`、`account_id`、`chat_id` 和 `status`。`sent` 表示平台已接受，可用 `message_id` 和 `sent_at` 核对，不代表已读。`ambiguous_target` 表示需要明确渠道、账号或会话；`queued` 只是排队。超时或结果不明时先查证，不要重复发送。

**怎样确认本人单聊？** 若列表只有 ID，且本机 Lark CLI 已获本人授权，先用 `lark-cli auth status --json --verify` 核对登录身份，再用 `lark-cli im +chat-list --as user --types p2p --sort active_time --page-size 50 --format json` 查询单聊。只筛选 `.data.chats[]` 中目标 `chat_id`，确认 `chat_mode` 为 `p2p`、对端名称是指定机器人且会话正常。不要展示其他会话或读取聊天正文。找不到目标时，可请用户先在目标会话给机器人发一条消息，再查 `list_targets`；仍有歧义就请用户确认，不靠试发猜收件人。

### 发送本地文件

除发送消息权限外，机器人还需 `im:resource:upload`（已有 `im:resource` 也可）。发送前核对文件和接收范围；每次传一个非空本地文件，优先用绝对路径，不能传下载链接。

文字能发但上传报 `99991672`，且错误列出上述资源权限时，在**发送机器人的应用**中检查 **Tenant token scopes**。若搜 `im:resource:upload` 无结果，改搜 `im:resource`，确认对应 **Upload file** 和 **Upload image**，不是云盘权限。若只有 `im:resource`，它还授予读取能力，先取得用户同意。

添加后刷新权限页。若权限为 `Added` 且显示 `The current changes have been published`，直接用小文件验证，不必创建空版本。若仍有待发布变更，保持原有可用范围，按下文发布并等到 `Released` 再测试。

```text
ImNotify({"action":"send","channel":"lark","account_id":"cli_xxx","chat_id":"oc_xxx","file_path":"/path/to/report.pdf","text":"这是本次报告。"})
```

- JPEG、PNG、WebP、GIF、TIFF、BMP、ICO 在 10 MB 以内发图片，较大图片作为文件。`.opus` 发语音，`.mp4` 发带内置通用封面的视频；MP3、文档、压缩包等按文件发送，不自动转码。单文件最大 30 MB。
- 只发文件时省略 `text`。同时传时，先发附件，再单独发说明，成功回执的 `message_id` 对应附件。若明确提示附件已发送而说明失败，只补发说明。旧版可能只发文字，要核实附件本身，不能只看文字回执。

**验证收件**：请收件人确认能打开附件。若本机 Lark CLI 已获收件人授权，可用 `lark-cli im +messages-mget --as user --message-ids om_xxx --no-reactions --format json` 只回读这条测试消息，核对 `msg_type`（`file`、`image`、`audio` 或 `media`）。视频应有文件和封面两个资源。若单条视频查询报 `2200`，先用同一会话的短时间范围核对目标消息 ID；若返回 `nonsupport`，检查发送端是否同时提交了 `file_key` 和 `image_key`，不要直接重发。

## 新建机器人并接入 dcl im

顺序不能换：**建应用 → 保存账号 → 启动监听 → 配置长连接事件 → 发布**。监听没有运行时，控制台不让保存长连接方式。

### 1. 创建应用

在已登录的浏览器打开 `https://open.larksuite.com/app`，点 `Create Custom App`，填名称、说明并选图标，创建后记下 App ID（`cli_...`）。

- **机器人**：在 Features 里给 **Bot** 点 `Add`。
- **权限**：Permissions & Scopes → `Add permission scopes to app` → Tenant token scopes，按需添加并确认状态为 `Added`：
  - `im:message:send_as_bot`：发消息
  - `im:resource:upload`：发图片或文件时添加，仅发文字不需要
  - `im:message.p2p_msg:readonly`：接收单聊
  - `im:message.group_at_msg:readonly`：接收群聊 @，只用单聊时可不加

用浏览器自动化时：完整的权限 ID 搜不到就搜 `p2p`、`group_at` 这样的片段；教程气泡盖住复选框时先点 `Got It`。页面会改版，以当前可见的标签为准。

### 2. 保存账号

App Secret 在 Credentials & Basic Info。不要让它出现在聊天、日志、截图、临时文件或命令行参数里。用环境变量 `DCL_IM_LARK_APP_SECRET`（飞书是 `DCL_IM_FEISHU_APP_SECRET`）交给登录命令，不用 `--app-secret`（参数会显示在 `ps` 里）。

1. 加载 `dc-vault` 技能，在已打开的控制台页面用 `browserUse.saveToVault()` 把密钥存进 Vault。页面只给复制按钮、没有可见的值时，或者 Vault 已锁定时，请用户自己在 `/vault` 里添加或解锁，不要绕过去读剪贴板。
2. 在前台 Brush 中登录。登录要写 dcl 数据目录，沙箱内会报只读，需要设 `dangerouslyDisableSandbox: true`：

   ```bash
   DCL_IM_LARK_APP_SECRET=vault://NAME/FIELD dcl im login lark --app-id cli_xxx --name "机器人显示名"
   ```

没有 Vault 时，请用户在自己的终端执行，输入不会回显：

```bash
read -rs DCL_IM_LARK_APP_SECRET && export DCL_IM_LARK_APP_SECRET && dcl im login lark --app-id cli_xxx; unset DCL_IM_LARK_APP_SECRET
```

登录会向平台验证凭据，成功后才保存。`10014: app secret invalid` 表示密钥不对，或 Lark 和飞书选反了。`dcl im --json` 中该渠道的 `accounts` 有这个 App ID，只说明已保存，不说明已连接。

### 3. 启动监听

临时使用：`dcl im run --workspace /path/to/project`，保持终端打开。同一份数据目录只运行一个监听进程，先用 `pgrep -af "dcl im run"` 检查。

要在 Linux 上随系统启动，用 systemd 用户服务。已有 `~/.config/systemd/user/dcl-im.service` 时直接用它；没有就创建：

```ini
[Unit]
Description=DeepSeek Code IM bridge

[Service]
WorkingDirectory=/path/to/project
Environment=PATH=%h/.local/bin:/usr/local/bin:/usr/bin:/bin
ExecStart=/usr/local/bin/dcl im run
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
```

- `ExecStart` 填 `command -v dcl` 的绝对路径。
- 服务不读取 `~/.bashrc`。机器人要用的 node、yt-dlp 等如果装在别处，把目录加进 `PATH`，否则会报 command not found。
- 只有用了非默认数据目录，才加 `Environment=DEEPSEEK_CODE_DATA_DIR=...`。

```bash
systemctl --user daemon-reload
systemctl --user enable --now dcl-im.service
loginctl show-user "$USER" -p Linger    # 不是 yes 时，请用户执行 loginctl enable-linger
journalctl --user -u dcl-im.service -n 20 --no-pager
```

从 dcl 的 Bash 执行时，写服务文件和 `systemctl --user` 都要在沙箱外。报 `Failed to connect to bus` 就先执行 `export XDG_RUNTIME_DIR=/run/user/$(id -u) DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$(id -u)/bus`。

macOS 用 launchd，Windows 用任务计划程序，运行的同样是 `dcl im run`。

新增 Lark/飞书账号或更换密钥后要重启监听：`systemctl --user restart dcl-im.service`。重启会中断正在处理的回复，先确认没有任务在跑。

### 4. 订阅事件并发布

1. Events & Callbacks → Event Configuration，选 `Receive events through persistent connection`，验证显示 `Connected` 后保存。没有连接时先看监听日志。
2. `Add Events` → 搜索 `im.message.receive_v1` → 勾选 Tenant Token-Based Subscription 下的 `Message received` → `Add`。确认 Events added 里有它，类型是 Tenant token。**列表为空时平台不会推送任何消息。**
3. `Create Version`，填版本号和说明，确认可用范围包含测试用户，不要擅自扩大。保存后 `Submit for release`。提交发布对外可见，用户没有明确要求时先问。
4. 等状态变成 `Released`。以后修改权限或事件时，先看控制台是否提示有待发布的变更；部分免审批权限可以直接生效。

### 5. 验证

1. 给机器人单聊发 `/help`。收到命令列表，说明收发都通；这一步不经过模型。
2. 再发一个普通问题。机器人先回一句“思考中…”之类的短消息，处理完再发正式回答。

| 现象 | 先查 |
| --- | --- |
| `/help` 没有回复 | 监听是否在运行、长连接是否 `Connected`、事件列表、收发权限、版本是否已发布 |
| `/help` 有回复，普通问题没有 | `dcl im run` 使用的模型和日志里的报错；`/model` 可以换模型 |
| 群里没有回复 | 是否 @ 了机器人、是否加了 `group_at_msg` 权限 |
| 工具报 command not found | 服务文件里的 `PATH` |

向用户报告机器人名称、App ID、版本状态、服务状态和 `/help` 的结果；没有做过的验证要写明。凭据保存在数据目录的 `state/im/state.json`，不要展示或提交这个文件。
