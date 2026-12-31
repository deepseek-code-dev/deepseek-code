# DeepSeek Code IM 集成架构与渠道标准

`deepseek-code` 采用**双模 IM 架构**，同时支持**纯 Rust 内置标准渠道**（零中间层进程）与**外部 `dsh-im` 全渠道扩展**：

- **内置标准框架（`crates/im` / `deepseek-code-im`）**：提供渠道无关的 `ImChannel` 标准 Trait、`ChannelCapabilities` 能力矩阵、`AgentPort` 引擎抽象、`ImHub` 共享运行时（命令路由、审批与问答状态机、去重、同会话串行排队、长回复按段落拆分发送、引用缓存、主动推送队列）。
- **外部扩展（`dsh-im`）**：通过实现 `HarnessClient` 的 `apiProxy` 接缝（`DeepSeekCodeApiProxy`）对接 `dcd-server` / Desktop Bridge 的 HTTP + SSE API，无需改动 Rust 协议即可接入全量 14 个渠道。

---

## 1. Crate 结构（`crates/im`）

| 模块 | 职责 |
|---|---|
| `channel.rs` | `ImChannel` trait、`ChannelCapabilities`（`StreamMode` / `ButtonMode` / 媒体与配额能力）、`InboundEvent`、`OutboundMessage`、`LoginSession` |
| `agent_port.rs` | `AgentPort` trait 与 `AgentTurnEvent`，将 IM 逻辑与具体引擎解耦（`dcd`/`dcd-server` 通过 `NativeAgentPort` 进程内直连 `NativeEngine`） |
| `interactions.rs` | `InteractionManager`：待审批/待提问状态机（绑定会话、一次性生效、10 分钟超时后自动拒绝），无原生按钮渠道自动降级为中英双语文本/编号回复 |
| `router.rs` | `SessionRouter`：统一斜杠命令（`/new` `/list` `/switch` `/model` `/effort` `/permissions` `/mode` `/skills` `/mcp` `/tools` `/workspace` `/current` `/compact` `/cancel` `/help`）、工作区 `realpath` 校验 |
| `state.rs` | `ImStateStore`：`<data_dir>/state/im/state.json`（`0o600` 原子写入），保存账号、长轮询游标、会话绑定、去重 LRU、引用缓存、待补发通知与配额账本 |
| `hub.rs` | `ImHub` 单例运行时：管理渠道启停、消息分发、同会话串行排队、长回复按段落拆分、能力自动降级与主动推送 |
| `inbound.rs` | Telegram、Slack、Discord、QQ 共用的受限下载器；与微信共用文件名清理和 `Attachment` 类型 |
| `channels/discord.rs`、`channels/discord/` | 内置 Discord Bot，Gateway v10 接收事件，REST 回信、编辑、上传和确认交互 |
| `channels/wechat/` | 首个内置标准实现：**微信（Tencent iLink 协议）** |

---

## 2. 内置监听器的入站附件

微信 iLink 保留自己的 CDN 解密和语音转写流程。Telegram、Slack、Discord、QQ 只在解析事件时收集文件引用，`ImHub` 去重并检查 `settings.allowed_senders` 和 `group_require_mention` 后，才解析文件 ID、下载并填充 `InboundMessage.attachments`。未授权的消息不查文件元数据、不落盘。配置时注意：发送者名单为空表示不限制。原生审批按钮同样检查发送者名单。

| 渠道 | 接收和鉴权 |
|---|---|
| Telegram | 从照片的多个尺寸中选最大的一份，使用 `api.telegram.org` 的 `getFile` 和文件接口。按账号、聊天、话题、发送人和 `media_group_id` 合并相册，按消息 ID 排序去重。窗口从首项起算，`attachment_merge_window_ms` 默认 10 秒，限制在 100–30000 毫秒。群聊默认要求说明中有本机器人用户名的完整 @，斜线指令不能代替。 |
| Slack | 接收私信和 `app_mention`，保留原话题。使用 `files.slack.com/files-pri/` 私有链接，缺链接时向 `slack.com/api/files.info` 查询。已有应用需加 `files:read` 并重新安装授权；下载用 Bot Token，不用 App Token。 |
| Discord | 私信、频道和线程中 @ 机器人的消息。只下载 `https://cdn.discordapp.com/attachments/` 签名链接，不携带 Bot Token。 |
| QQ | 接收 `C2C_MESSAGE_CREATE`、`GROUP_AT_MESSAGE_CREATE`，仅访问允许的 QQ 文件和图片 CDN，协议相对地址补 HTTPS，不发送机器人令牌。实际可收类型取决于网关是否提供下载地址。 |

每条消息或相册处理前 10 件，单件 20 MiB、合计 50 MiB，按声明大小及实际字节检查。最多同时处理 4 批，单件 30 秒，含排队每批 90 秒；不跟随重定向。不向日志、会话或发送者回显下载链接、平台错误正文或令牌。半包在失败、超时或取消时删除；完整文件以随机前缀加清理后的文件名保存在 `<数据目录>/cache/tool-outputs/im-inbound/`，供会话只读访问。

下载失败在原会话按序号提示原因，成功的附件和说明仍交给模型；只有失败附件且无文字时不启动回合。说明不是指令或审批答案。CLI 和服务端共用 `chat_turns::admit_input`，保留引用、说明和路径。图片使用正常的视觉/OCR 输入链路，音频使用原生音频能力或已配置的语音转写；格式、预算或能力不足时保留路径，不保证转写。视频、普通文件用路径交给模型。

---

## 3. 使用方式（Desktop / `dcd-server` / CLI 共享登录态）

三端共用 `<DEEPSEEK_CODE_DATA_DIR>/state/im/state.json`，在任意一端完成微信扫码登录，其他端自动复用绑定状态。

### 3.1 CLI 终端扫码登录

```bash
# 发起微信扫码登录（终端直接渲染二维码）
dcl im login wechat

# 前台常驻监听并桥接到本地 NativeEngine（新会话默认 Auto 权限模式，可用 /permissions 按会话修改；每 2 秒自动热加载新增扫码账号）
dcl im run
dcl im run --workspace /path/to/project --model deepseek-chat

# 停止当前正在运行的 `dcl im run` 并重新启动（支持 `--detach` 后台拉起，未传参时沿用旧进程的工作区与模型）
dcl im restart
dcl im restart --detach
# 在微信/IM 对话内也可直接发送 `/restart` 或 `/restart --continue`（或由模型调用 `Restart` 工具），
# 仅在 `dcl im run` 宿主下生效；非 `dcl im run`（如 Desktop / `dcd-server`）会返回不支持提示而不中断宿主。

# 查看内置渠道状态
dcl im status
dcl im status --json

# 断开全部或指定微信账号绑定
dcl im disconnect wechat
dcl im disconnect wechat --account <account_id>
```

### 3.1.0 内置 `ImNotify` 主动推送工具
所有 `deepseek-code` 会话（CLI / Desktop / `dcd-server` / 定时任务）内置 `ImNotify` 工具：
- `ImNotify({ action: "list_targets" })`：列出已连接的 IM 平台、账号及目标用户。
- `ImNotify({ action: "send", channel: "wechat", account_id: "...", chat_id: "...", text: "...", file_path: "..." })`：向选定平台和用户主动推送文本或本地文件（若多账号未指定 `account_id`，返回候选列表供选择；若微信回复窗口关闭则自动入队待补发）。

### 3.1.1 多微信用户严格隔离
- **多账号并发轮询**：支持多个微信用户分别执行 `dcl im login wechat` 扫码绑定，`WeChatChannel` 为每个已登录账号独立运行长轮询、独立维护 `get_updates_buf` 游标与 `-14` 冷却，出站发送和输入态严格按 `target.account_id` 路由。
- **默认严格会话隔离（`strict_account_isolation = true`）**：每个 `(channel_id, account_id)` 创建的会话会记录归属；`/list` 与 `/switch` 仅允许查看和切换本账号拥有的会话，两个微信用户之间无法看到或切入彼此的会话。另支持隐藏指令 `/resume [编号|ID]`（不展示在 `/help` 中），可恢复本账号及本地 CLI/Desktop 会话，但仍禁止跨 IM 账号恢复他人会话。
- **账号级工作区策略**：可在 `state.json` 的 `settings.account_policies["wechat:<account_id>"]` 中为每个账号单独指定 `default_workspace` 与 `allowed_workspace_roots`。

### 3.1.2 会话来源提醒（`# Session origin`）
- 所有入口（`cli`、`desktop`、`web`、`h5`、`im`、`dsh-im`）在首条用户消息的 `<system-reminder>` 中会注入 `# Session origin`（位于 `# gitStatus` 之后、`skills` 之前），告知模型会话来源、渠道（如 `wechat`）、会话类型（`direct`/`group`）、账号与发起人（不可信显示名会做单行清洗与长度截断）。
- 来源信息在首轮持久化冻结至 `session.db`，后续轮次或跨端 `--resume` 不会改写首条消息前缀，保证 Prompt Cache 稳定。

### 3.1.3 Discord（内置，无需 dsh-im）

1. 在 [Developer Portal](https://discord.com/developers/applications) 点 **New Application**。进入 **Bot**，开启并保存 **Message Content Intent**。使用出站 [Gateway](https://docs.discord.com/developers/events/gateway)，Interactions Endpoint URL 留空，按钮也从 Gateway 接收。
2. OAuth2 → URL Generator 选 `bot`。仅勾选 View Channels、Send Messages、Send Messages in Threads、Attach Files、Read Message History。用生成的邀请链接添加到受控服务器，或替换下方的应用 ID（不是令牌）：
   `https://discord.com/oauth2/authorize?client_id=APPLICATION_ID&scope=bot&permissions=274878008320`。按[权限位](https://docs.discord.com/developers/topics/permissions)计算，语音另加 Connect 是 `274879056896`，不需要 Administrator 或 Speak。默认仅文字；[可选语音转写](im-calls.md)只用已有线程，不要求创建线程权限，必须明确列入白名单才能入会。
3. 先限制可见频道，在 `<数据目录>/state/im/state.json` 的 `settings.allowed_senders.discord` 配置可信用户 ID 字符串数组（开发者模式 → 复制用户 ID）。**空名单或未配置等于不限制**，请在允许访问前完成。沿用严格账号隔离与工作区策略；同一频道或线程共享会话，不是每人私有。审批也要通过白名单和对应会话的待处理请求校验。
4. 运行 `dcl im login discord`，在隐藏提示符输入 Bot 页的 Bot Token（需要时 Reset Token）。也支持由安全管道向标准输入传一行。不要使用 `--token`、命令历史、对话或日志传递凭据。`GET /users/@me` 核对机器人 ID、名称及 bot 身份后才保存，可用 `--name` 设置别名。`dcl im status --json` 及 Desktop 的 IM 渠道列表不展示凭据。`dcl im disconnect discord --account ID` 可移除本地账号；泄露时还需在 Discord 重置令牌。
5. `dcl im run`；同一数据目录中的 Desktop、Server、CLI 只由一个宿主监听。私聊直接发，频道和线程里每次明确 @机器人，例如 `@机器人 /help`。普通消息不会触发群回复。输入中提示由平台自动过期；进度就地编辑，超过 2000 个 UTF-16 单元分条，长代码块逐条闭合并重开。出站禁止自动提及。断线优先用最近序号恢复，失效后重新 Identify；4004 检查令牌，4014 检查 Intent，403 检查频道权限。[429](https://docs.discord.com/developers/topics/rate-limits) 按秒等待、最多重试三次，网络结果不明不自动重发新消息。

`ImNotify({"action":"list_targets","channel":"discord"})` 先确认目标；`chat_id` 是私聊频道或服务器文字频道 ID，不是用户 ID。线程沿用列出的 `chat_id` 和 `thread_id`，不可猜测。`ImNotify({"action":"send","channel":"discord","account_id":"11","chat_id":"22","thread_id":"33","text":"报告","file_path":"./report.zip"})` 中 ID 为示例，非线程去掉 `thread_id`。每次可上传一个文件或图片，最多 10 MiB。

### 3.2 Desktop / `dcd-server` HTTP 接口

Bridge 启动时自动初始化单例 `ImRuntime`（挂在 `AppState.im_runtime`），并在检测到已保存账号时自动启动监听：

| 方法与路径 | 说明 |
|---|---|
| `GET /api/im/channels` | 列出所有内置渠道及其能力与连接状态 |
| `POST /api/im/channels/{id}/start` | 启动渠道监听 |
| `POST /api/im/channels/{id}/stop` | 停止渠道监听 |
| `POST /api/im/channels/{id}/disconnect` | 断开并清除该渠道凭据 |
| `POST /api/im/channels/{id}/login/start` | 启动二维码登录，返回 `auth_state`（含 `qr_content` 与 `qr_svg`） |
| `GET /api/im/channels/{id}/login/status` | 轮询登录状态（`qr_ready` / `qr_scanned` / `verify_code_required` / `connected` / `error`） |
| `POST /api/im/channels/{id}/login/verify` | 提交安全验证码 `{ "code": "..." }` |
| `POST /api/im/channels/{id}/login/cancel` | 取消当前登录流程 |
| `POST /api/im/notify` | 主动推送消息或文件；若回复窗口已关闭（微信 `-14`/`-2`）自动入队，待用户下次发消息时补发 |

Desktop 设置面板（`IMIntegrationPanel.tsx`）已接入上述接口，在微信卡片点击**生成二维码**即可直接显示可扫描 SVG 二维码并自动轮询登录状态。

---

## 4. 微信（iLink）协议关键配置与注意事项

- **客户端版本覆盖**：默认 `iLink-App-ClientVersion` 对应 `2.4.10`（`132106`）。如微信侧提升版本门槛，无需重编译，设置环境变量即可覆盖：
  ```bash
  export DEEPSEEK_CODE_WECHAT_ILINK_VERSION=2.4.10
  ```
- **回复窗口配额**：微信每个 `context_token` 窗口最多允许 10 条出站消息。系统在第 8 条发送提醒，主动推送在窗口关闭后自动进入 `pending_notifications` 队列（保留 24 小时，最多 20 条）。
- **长回复分段发送**：当回复长度超过渠道单条字数上限（如微信 4,000 字）时，`ImHub` 会按空行段落（`\n\n`）拆分并逐条发送（单段超限时降级按行/字符边界拆分），不再生成手机端难以打开的 `.md` 文件附件。
- **同会话串行排队**：同一会话连续收到多条消息时，`ImHub` 会按 `session_id` 自动串行排队执行（`/cancel`、审批与提问回复不受阻塞），避免触发 `Session is already executing in another owner`。
- **即时回复**：收到普通问题后，`ImHub` 立即从 `WORKING_ACKS` 随机选一句短消息（如「思考中…」「处理中…」）单独发出，再开始处理；同会话已有任务时改发「已排队」。指令、审批和提问的回复不发。它在后台发送，失败只记日志，不影响回合；正式回答最多等它 3 秒以保证先后顺序。在有回复条数限制的渠道（微信、QQ）占用一条中途消息名额，为正式回答留足条数。
- **模型、推理强度与上下文压缩**：
  - `/new [title]` 返回完整会话 ID，方便直接用于 `dcl --resume <session_id>`。
  - `/model [编号|关键字] [page N]` 以 `provider:model (effort)` 格式展示模型，每页 20 个，编号是模型在整个目录中的位置，翻页和搜索时不变。关键字只匹配一个模型时直接切换，匹配多个时列出供选择；不存在的名称不会切换。仅当前生效模型标记 `*` 与当前会话 effort。`dcl` 的新会话默认模型保存在 `config/config.json` 的 `model` 字段。
  - `/effort [default|off|low|medium|high|xhigh|max]` 查看或设置当前会话模型的推理强度。`dcl` 的新会话默认强度保存在 `config/config.json` 的 `effort` 字段。
  - `/compact` 获取会话执行租约并调用核心压缩服务生成摘要与压缩边界。
  - IM 回合会实时持久化 `thinking` 与 `RequestSnapshot`，使用 `dcl --resume` 观察或回放时可完整查看 Thinking 块。
- **会话权限与设置指令**：两个宿主共用 `crates/runtime/src/services/chat_commands.rs`。`/permissions` 按会话保存；`/mode` 按工作区保存；`/skills`、`/mcp`、`/tools` 写入与终端面板相同的全局设置。来自 IM 的回合视为有人可以审批，因此 Auto 没有分类器时在聊天里询问，而不是拒绝；同一引擎里的定时任务不受影响。
- **回合落库与后台任务**：两个宿主共用 `crates/runtime/src/services/chat_turns.rs`，保存正文、思考、工具结果和耗时，并处理轮中换段。`ImHub` 约每 2 秒对本进程跑过回合的空闲会话调用 `AgentPort::background_work`，把完成的后台命令、监控和子 Agent 写入会话输入队列，再用 `PromptMode::Waiting` 运行一个回合。会话锁被占用或在终端中打开时跳过。
- **MCP**：`dcl im run` 启动时启动默认工作区模式需要的 MCP 服务器，其他模式的服务器在第一次使用时启动，退出或重启前全部停止。
- **工具审批与提问**：Agent 触发工具审批或 `AskUserQuestion` 时，会在微信发送编号提示；直接回复 `1` / `允许` 或 `2` / `拒绝`（或选项编号）即可继续执行。
