---
name: dc-im-larksuite-bot-docs
description: "创建 Lark/飞书自建机器人并接入 dcl im：启用 Bot、配置最小权限和 im.message.receive_v1 长连接事件、发布版本、保存账号，并让监听随系统启动。也用于排查 Lark/飞书机器人收不到消息或不回复。"
whenToUse: "用户要求新建 Lark/飞书机器人接入 dcl im、给 dcl im 添加 Lark/飞书账号、让 dcl im 开机自启，或排查机器人收不到消息、不回复时使用。"
user-invocable: true
---

# 创建 Lark/飞书机器人并接入 dcl im

国际 Lark 用控制台 `open.larksuite.com` 和渠道 `lark`；国内飞书用 `open.feishu.cn` 和渠道 `feishu`，其余步骤相同，命令和控制台里的渠道名要一致。机器人名称、工作区由用户指定。

顺序不能换：**建应用 → 保存账号 → 启动监听 → 配置长连接事件 → 发布**。监听没有运行时，控制台不让保存长连接方式。

## 1. 创建应用

在已登录的浏览器打开 `https://open.larksuite.com/app`，点 `Create Custom App`，填名称、说明并选图标，创建后记下 App ID（`cli_...`）。

- **机器人**：在 Features 里给 **Bot** 点 `Add`。
- **权限**：Permissions & Scopes → `Add permission scopes to app` → Tenant token scopes，只加这三项，加完确认状态都是 `Added`：
  - `im:message:send_as_bot`：发消息
  - `im:message.p2p_msg:readonly`：接收单聊
  - `im:message.group_at_msg:readonly`：接收群聊 @，只用单聊时可不加

用浏览器自动化时：完整的权限 ID 搜不到就搜 `p2p`、`group_at` 这样的片段；教程气泡盖住复选框时先点 `Got It`。页面会改版，以当前可见的标签为准。

## 2. 保存账号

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

## 3. 启动监听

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

## 4. 订阅事件并发布

1. Events & Callbacks → Event Configuration，选 `Receive events through persistent connection`，验证显示 `Connected` 后保存。没有连接时先看监听日志。
2. `Add Events` → 搜索 `im.message.receive_v1` → 勾选 Tenant Token-Based Subscription 下的 `Message received` → `Add`。确认 Events added 里有它，类型是 Tenant token。**列表为空时平台不会推送任何消息。**
3. `Create Version`，填版本号和说明，确认可用范围包含测试用户，不要擅自扩大。保存后 `Submit for release`。提交发布对外可见，用户没有明确要求时先问。
4. 等状态变成 `Released`。以后改了权限或事件，也要再发布一个版本才生效。

## 5. 验证

1. 给机器人单聊发 `/help`。收到命令列表，说明收发都通；这一步不经过模型。
2. 再发一个普通问题。机器人先回一句“思考中…”之类的短消息，处理完再发正式回答。

| 现象 | 先查 |
| --- | --- |
| `/help` 没有回复 | 监听是否在运行、长连接是否 `Connected`、事件列表、三项权限、版本是否已发布 |
| `/help` 有回复，普通问题没有 | `dcl im run` 使用的模型和日志里的报错；`/model` 可以换模型 |
| 群里没有回复 | 是否 @ 了机器人、是否加了 `group_at_msg` 权限 |
| 工具报 command not found | 服务文件里的 `PATH` |

向用户报告机器人名称、App ID、版本状态、服务状态和 `/help` 的结果；没有做过的验证要写明。凭据保存在数据目录的 `state/im/state.json`，不要展示或提交这个文件。
