# dcl 人工检查

自动测试覆盖不了的检查：真实终端里的显示和按键、真实平台、真机和真实服务。先跑 [回归测试](cli-regression-tests.md) 的脚本，再按下面的“按改动范围选择场景”选出要做的几节。只改内部逻辑、不影响界面时可以不做，但汇报时要说明。

测试已经覆盖的内容不写在这里，直接看测试本身。2026-12-24 以前的完整清单在 Git 历史里：`git show 929e8417:docs/cli-regression-tests.md`。

## SIP 电话（仅回环）

1. 使用独立数据目录、仅监听 `127.0.0.1` 的 SIP 对端和本地流式假模型。按 [Phone calls](phone-calls.md) 设置语音资源和两条虚构线路；不要使用用户录音、真实运营商或正式 IM 服务。检查隐藏密码输入、重复号码拒绝、未允许外呼时拒绝、终端拒绝和非终端 `--yes`。仅配置电话启动 `dcl im run`，让一条线路 TLS 握手失败，另一条仍可注册、通话。
2. 在 `--yolo` 下设置 `--no-share-project` 并关闭会话文件记忆，检查假模型收到的电话请求：无工具、无其他项目资料和 `.env` 哨兵；仅显式启用的 `PHONE.md` 快照可见。用合成的中英文语音分别经 PCMU、PCMA 对话多轮。记录每轮最后一个有声包到判停、最终文本、首 token、首音频包的延迟，扣除模型等待时间，报告中位和最慢值；把对端收到的 RTP 解码为 WAV 再识别，核对告知和答复。
3. 从终端确认一次外呼，检查接通后先说 AI 和转写、录音告知，再说目的；`--no-recording` 不留 WAV。测试沉默和时长上限的结束语、挂断与停止守护进程。用 `dcl --resume ID` 继续，检查双方消息、工程、结束原因和通话时长，未播完的话不能当作完整答复。检查连续电话复用语音进程，空闲几分钟后释放。
4. 打开会话文件记忆，在 Linux 另建带 `--allow-caller 5550102 --model fixture::mock --effort low` 的线路。核对默认可读，改用 `--accept-anyone` 后默认关闭，显式加 `--share-project` 才开启并警告。在 `--yolo` 下至多有 `Project` 和 `Notes`，模型收到的内容标为不可信，工具后续请求慢时只说一次“请稍等”。检查指定模型与默认模型不同，流中思考内容和错误正文不进语音和会话。
5. 播报期间将对端收到的 G.711 降低约 25 dB 后延迟回送，加短噪声、咳嗽状脉冲和合成的“嗯”或“uh-huh”。检查不会永久打断答复；持续说新问题可打断。计时区分模型请求到可播首 token、用户说完到首音频包、用户说完到首个非静音包。
6. 一条线路不指定媒体网段，另一条重复指定 `--media-network 192.0.2.0/24 --media-network 10.1.2.3/32`，另起进程 `phone list` 核对仅后者显示额外网段。确认不能添加 `127.0.0.2/32`。让本地对端在来电和外呼应答的 SDP 中指定 `127.0.0.2`，核对守护进程日志和两次通话的结束原因均有 `media address not allowed; see --media-network`。
7. 同一号码用合成语音打两次。首次写入笔记，挂断后核对一次无工具更新和会话记忆索引。重启守护进程并换线路模型，`--resume` 首次会话发含哨兵的终端请求，阻塞回复期间再次来电。核对新模型收到上次带日期的对话和笔记、不含哨兵。释放终端后检查下一请求先有完整终端答复，再有第二次电话，录音分目录。恢复会话，在 `/memory` 选 `Telephone notes`，核对最新笔记标记为不可信。伪造主叫号码可访问前一次对话和已共享的项目文件，不得接入真实线路。

## 本地中英文语音

1. 临时数据目录运行 `dcl voice-config local`，首次下载 TinyASR 的四个文件（约 75 MB）到 `resources/voice`。逐个验证压缩包和展开文件的大小与 SHA-256，全部通过后才替换配置。`--model whisper` 切换到约 190 MB 的 Whisper Small，再次只改语言应保留旧引擎。离线配置复用已验证文件。下载中 Ctrl+C、磁盘不足或损坏时应保留旧配置；下次可重试。构建需 CMake、C++ 和 libclang。
2. 断网、无 API 凭据分别用 `dcl voice --file en.wav` 与 `dcl voice --file zh.wav` 转写中英文 16 位 PCM WAV。默认自动判断，不翻译。用 `dcl voice-config local --language zh` 或 `--language en` 固定语言，`--language auto` 恢复。损坏模型、静音、非 WAV 必须报错，不能回退至网络。
3. `dcl voice --push-to-talk` 按回车开始和结束录音，Ctrl+C 取消；`--continuous` 连续输入。默认只打印文字，另加 `--send` 才发送转写文本。`dcl voice-config URL --model MODEL --credential ENV_NAME` 可切回远程。
4. 在首帧有延迟的输入设备上，`Recording` 出现后立即按 Ctrl+C：退出码为 0，不出现 `Microphone returned no audio`，也不转写或发送。再次启动可正常录音。按 Enter 确认空录音仍应报错。
5. 不用麦克风的实测见[本地 ASR](local-asr.md)。以 `--model tinyasr --language auto` 识别有停顿的中英拼接文件，检查语言顺序；再识别带英文词的中文句子，记录真实拼写。对长 WAV 在 `Transcribing…` 后按 Ctrl+C，不应输出迟到的文本；立即转写另一文件应可用。

## 怎样在真实终端里测

在伪终端里启动 `dcl`，发送按键，再看屏幕内容。Linux 和 macOS 用 `tmux`，Windows 用 ConPTY；`dc-docs` 技能的 `scripts/drive_dcl.py` 可以完成输入、按键和截屏。先 `cargo build --locked -p deepseek-code-cli`。

- 每轮用新的数据目录和本地模拟服务。正常退出、断言失败和超时，都要结束自己启动的 `dcl`。
- 等待的文字不能同时出现在自己输入的提示词里，否则会立刻匹配。
- 不要用 `pkill -f "某段文字"`，它会连当前 shell 一起结束。结束进程组时写 `kill -9 -- -123456`；少了 `--`，Debian 上会结束当前用户的全部进程。
- `--resume` 时如果 worker 还活着，不能带 `--permission-mode`，这是有意的限制。
- 宽度为 0 的终端：`script -qec "stty rows 0 cols 0 && dcl" /dev/null`，输入 `/status`，报告应按 80 列换行。

## 按改动范围选择场景

- `crates/vault`、`vault_panel.rs`、`tools/vault.rs` 和 `native_engine/tool_loop/vault.rs`：H4a
- `terminal/input_text.rs`、`terminal/editor.rs`、`terminal/editor/`、`terminal/live.rs`、`terminal/live/` 的按键处理：A、A3、A4、B、E1、E2、E3
- `terminal/live.rs`、`terminal/live/`、`terminal/scrollback.rs`、`terminal/change_view.rs`、`terminal/tool_view.rs` 的显示：B、C、E1
- `repl.rs`：C4、D1、D2、D6、D7、D8–D10（恢复提示、完成耗时与运行中状态），以及 L（手动 `/compact` 的完成输出、提交前取消与 `post-commit-manual` 的提交后取消）
- `session_commands.rs`：L（自动压缩完成输出与次数）；模型请求压缩（`services/compaction_requests.rs`、`prepare_turn` 开头的取用）另见“模型请求压缩（CompactContext）”
- `worker_frontend.rs`、`background_commands.rs`：B、D、E3、E4、F；任务状态瞬时读失败另需手工场景：长回合运行中把该 job 的 `state.json` 改名约 200ms，回合必须继续，`stderr.log` 出现 `Task state observation deferred` 与 `recovered`；连续失败超过 5 次或 2 秒时，视图以 `Could not read the task state` 结束而 worker 继续运行（`read_job` 的 5×10ms 重试覆盖单次读，前端 `StateRetry` 覆盖更长的外部干扰）。
- `crates/cli/tests/worker_sessions/conpty_worker.rs`、`crates/cli/tests/fixtures/conpty-console.ps1`：见“Windows ConPTY”中的并发启动与进程树清理场景。Linux 仅检查此测试目标可以编译。
- `memory.rs`、`display_commands.rs`、`crates/runtime/src/memory`：G
- `services/customization.rs`、`prompt/`、`native_engine/tool_loop.rs` 与 `native_engine/tool_loop/`：H，以及 SDK 测试
- `tools/python.rs`、`services/python_settings.rs`、`prompt/` 的 Python 环境行、`native_engine/model_tool_output.rs` 的 Python 渲染：P（Python 工具），以及 H（工具加载、权限与自定义）
- `tools/node.rs`、内联 Node 提醒、Node 的模型输出、压缩与终端展示：P1（Node 工具），以及 H（工具加载、权限与自定义）
- `tools/context_search.rs`、`db/context_search_repo.rs`、`db/context_search_index.rs` 与 ContextSearch 的工具注册：H、L 和下文“压缩后检索当前会话（ContextSearch）”。
- `crates/runtime/src/skills/discovery.rs`、`crates/runtime/src/native_engine/engine_core.rs` 的技能列表、`crates/runtime/src/native_engine/skill_tool.rs`：N
- `crates/runtime/src/skills/mod.rs` 的 bundled 安装、`bundled.rs`、`bundled_resources.rs`、`bundled_manifest.rs`、`skill_creator.rs`、`skills/bundled/`：O（发现与整树发布见 N、O、O3）
- `crates/runtime/src/skills/bundled.rs` 的 task-template 注册或 `skills/bundled/task-template.md`：O2
- `tools/cron_jobs.rs`、`tools/wakeup.rs`、`main.rs` 的空闲循环：I
- `terminal/picker.rs`：F，以及 `/resume`、`/rewind`、`/mcp` 等使用选择列表的命令
- 欢迎区生命周期、输入框与运行帧交接、`/plan` 提示：J，以及 B、C、E1、E3
- `session.rs`、`session/`：B、D（含 D8–D10）、E；SDK 输入路径另见“第十一轮：SDK 回合内引导”；
- `args.rs`、`restart.rs`、`remote_host.rs` 及 `main.rs` 的进程交接，`batch_commands.rs`、`workflow_runner.rs`、`native_engine/script_workflow.rs`、`tools/external_agents.rs` 和 Worker 的模型快照改动：I4。涉及 `session.rs`、`persistent_worker.rs` 时，同时运行 Worker 生命周期与本地协调回归。
- `tools/monitor.rs`、`tools/monitor_completion.rs`、`tools/mod.rs` 的 Monitor 生命周期、终态写入重试、schema 与分发：I7（含本地脚本和真实终端中的模型通知）
- `tools/background_shell.rs` 的会话停止扫描、`tools/tasks.rs` 的 Monitor 字段保护与 `native_engine/tests/delegation_task_cleanup_tests.rs`：I7 的子代理清理用例和“子代理结束时停止其后台 shell 任务”。
- `tools/external_agents.rs`：P
- `crates/cli/src/signals.rs`、`crates/cli/src/main.rs` 的信号处理：Q，以及 B（运行中排队与撤回）、E3（`Esc` 中断当前一轮）
- `crates/cli/src/session.rs`、`worker_frontend.rs`、`sdk.rs`、`compaction.rs` 的取消分支：Q，以及 L 的取消场景和 SDK 测试
- `tools/apply_patch*.rs`、`tools/mod.rs` 的 ApplyPatch 注册与分发、`services/checkpoints.rs` 的补丁记录、`native_engine/model_tool_output.rs`：ApplyPatch 一节的三条命令，并在真实终端确认多文件补丁的改动摘要和 `unrestored` 提示
- `native_engine/{command_output_summary,bash_test_summary,model_tool_output}.rs`、`tools/{bash_process,background_shell}.rs` 的捕获与分页、`config/command_output.rs` 和 CLI 的摘要设置：执行下面“长命令输出摘要”的模型请求、设置和捕获回归。
- `runtime.rs`、`db/message_repo.rs`（发给模型的历史）：D2、E5，以及 SDK 测试
- `services/input_queue.rs`：B、E4，以及“第十一轮：SDK 回合内引导”的全部自动用例
- `sdk.rs`（SDK stream-json 输入与回合控制）：E6、SDK 全套，以及“第十一轮：SDK 回合内引导”
- Provider、模型请求：E1、E6、M（OpenCode Go 的预设、URL 纠正、失败提示与会话头）
- `scripts/sync-opencode-catalog.mjs`、`src/data/providerCatalog.json`：M，以及 `npm run test:run -- modelCapabilities`
- `native_engine/stream_retry.rs`、`native_engine/utf8_stream.rs`、`native_engine/model_http.rs`、`native_engine/request_options.rs`、`native_engine/request_trace.rs`、`performance/`：K（含空闲超时与缓冲总超时的区别），以及 E1
- `native_engine/tool_loop/{openai,anthropic}.rs` 的错误与请求快照路径：K、H
- `native_engine/generation.rs`、`services/compaction.rs`、`services/compaction/`：L，以及 E5
- `native_engine/tool_call_ids.rs`（发给模型的请求体）：E1、E6；确认只改写超长调用 ID，未提供 `tool_calls`、`content` 等字段的消息不会被补成 `null`
- `skills/discovery.rs`、`native_engine/skill_tool.rs`、`native_engine/engine_core.rs` 的技能发现与模型列表、`cli/skill_commands.rs`：N
- `services/resource_monitor.rs`、`native_engine/{engine_core,tool_loop}.rs` 的资源告警注入、`crates/cli/src/session.rs` 的监控启动与工作区同步：I43

## `/handoff` 跨会话交接

1. 在临时的受信任本地项目、独立数据目录和可控模型下，先发一条任务，再执行 `/handoff 重点说明未验证的改动`。检查根目录 `handoff.md` 的时间、会话、分支、提交、任务正文、Git 状态和未清空的待办事项。第二次生成应参考原文，不追加整篇历史，不改 `.gitignore` 或暂存区。让模型延迟返回，按 Esc，确认原文件不变、仍能输入。
2. 重新启动一个新会话，确认自动显示摘要，`/handoff show` 显示全文。启动及查看不发模型请求。第一条普通消息的请求只携带一次标为历史资料的交接内容；文档中的命令不会被执行。`/clear` 后也应显示摘要。
3. 在外部修改交接文件，恢复原会话：提示变化但不替换已有上下文；`/handoff load` 后下一条消息才带新版。换一个 HEAD 应提示核查过时信息。测试不存在、非 UTF-8、超过 32 KiB 和符号链接的文件，确认终端仍能启动，异常文件不被覆盖。

## 工具请求异常、跨项目操作与耗时

- `python3 crates/runtime/src/skills/bundled/skills/dc-docs/scripts/test_inspect_dcl.py -v`：用本地 SQLite 和请求记录检查执行耗时与空闲间隔、未计时中断、嵌套工具、显式 `cwd`、各类工具失败以及 WebSocket 增量与全量发送原因。`--last-turn`、`--turn`、`--since` 须同时限定请求、工具、消息和耗时，不匹配时报错而不是显示整个会话。
- 同一脚本还要区分 Bash 启动结果与 `data/session-tasks` 中的任务终态，按启动回合筛选，任务库缺失显示 `unknown`，不把后台耗时重复加进工具耗时。用 `contents` 格式的请求检查 `--show-tools` 和 `--prefix-diff` 识别系统指令、工具声明与实际消息差异，不输出思考正文或签名。
- 交互终端检查 Bash 长输出、短 Read、失败工具：耗时位于折叠行数之前，无折叠时仍可见；恢复缺少计时的历史记录不显示虚假耗时。另在 Bash 模式检查前台 `dc-read` 后可 `dc-edit`，普通 shell 写入和独立 TodoWrite 不改变。

### 普通 Bash 改动的文件

- 手工：在仓库里让模型用一次 Bash 执行 `sed -i` 加测试，结果末尾出现 `Changed files: …`，展开可见差异；命令失败时也要出现。iOS 与 Android 没有自动化覆盖，发布前在真机上确认同一场景。

## Read 与 Bash 的模型输出

用 `rg -n 'def target' lib -A 6 | head -40; python3 -c 'print(42)'` 实测，点击 `+N lines` 展开，核对同一组路径只显示一次，命中行保留 `:`，上下文行保留 `-` 和缩进，末尾仍有 `42`。

## 飞书 / Lark 登录和长连接收发

- 真实租户另验：启用长连接，订阅 `im.message.receive_v1` 并发布应用。运行 `dcl im run` 后，先单聊发送 `/help`（不依赖模型），再发送普通消息；不要把保存账号或仅启动进程当作收发通过。

### `/project` 和 Bash 精简版

打开 `/project`，确认顶部分隔线下紧接 `[Overview]` 标签栏，不重复显示项目标题；`Missing` 与快捷键提示之间恰好空一行。

Windows Terminal / ConPTY 另验。按 `A` 后空值报错仍可输入，粘贴 `目录` 后光标前进四列，取消返回列表再次隐藏，Esc 或 Ctrl+C 退出后恢复。

### 收藏回复与 Agent 任务中心

用隔离数据目录和本地模拟提供商启动真实终端。还没有回复时输入 `/favorite`，确认不创建文件；让模型返回含代码块的 Markdown，再让标题请求返回与会话标题不同的短语。输入 `/favorite`，对照 `saved to …` 提示逐字核对 `knowledge/favorites/<标题>.md` 的路径和回复正文。再次返回同一标题时，检查两个文件都在且第一个没有被覆盖；重启后收藏仍在原处。

同一数据目录准备两个项目、一个主会话及其直接启动的子代理。分别打开 `/agents` 和 `dcl agents`，核对 `Tasks / Type / Status / Updated`、项目分组、筛选计数及所选任务的详情。切换 Tab、Shift+Tab、上下键及 `g`，用 Esc 退出。打开 `/subagents`，重复检查列、计数与详情：只有该会话的直属子代理，不包含主会话、其他会话的子代理或同项目的无关任务。再从没有子代理的会话确认空列表。

在项目分组视图里，主会话和子代理应比工程名缩进两格；按 `g` 平铺后，任务行不再缩进，`Type`、`Status` 和 `Updated` 列不移动。从任务行按 `←` 收起当前工程，再点击另一个工程名。两个工程都收起后，任务总数不能改变；`Tab` 切换筛选再返回、`g` 切到平铺再返回，都应保留折叠状态。在工程名上按 Enter 只展开或收起，不能恢复被隐藏的会话；按 `→` 展开后才可选中具体任务。`dcl agents` 重定向到文件时仍应列出所有任务。

任务中心在命令菜单中只有 `/agents` 一个入口，没有单数别名。在 `/agents` 选中另一个项目的空闲子代理。空格必须只预览，Esc 返回同一行；再按 Enter 必须恢复其历史，不自动发起模型请求。发送唯一的后续消息，检查请求带入子代理历史，且消息只写入目标会话。用 `/subagents` 和独立 `dcl agents` 重复恢复；在另一个终端占用目标，再按 Enter 应只读，退出观察后原任务仍能完成。

### 长会话恢复只输出尾部、历史视图底部提示

用独立数据目录和本地模拟提供商（每次回复十余行、可设逐行延迟）在临时工作区里用 `-p --resume` 积累 15 轮以上，再在 120×32 的真实终端中 `dcl --resume ID`。检查：

1. 恢复时写到终端的回复行只覆盖最近约两屏（终端高度 × 2），从某一轮开头的分隔空行开始，最上方有一行灰色 `↑ PageUp or scroll up for earlier messages`；短会话不出现这行。窗口布局切换触发的重绘同样只输出尾部，`/history` 仍输出全部。
2. 按 `PageUp` 或向上滚轮进入历史视图，样式与主屏一致，能一直翻到会话第一轮；未停在底部时最后一行居中显示 `Jump to bottom (Ctrl+End) ↓`，`Ctrl+End` 回到底部。
3. 让模拟回复逐行延迟，提交新提示后在回复期间按 `PageUp`：新的消息到达时提示变为 `1 new message (Ctrl+End) ↓` 或 `N new messages`；该轮结束时视图停在原位置、提示仍在，而不是跳回底部；`Ctrl+End` 后看到新回复的末行和页脚。

### 慢终端、Page Up 和退出后的输入队列

- 手工补测 SSH、macOS、Windows Terminal / ConPTY（Windows 使用控制台 API，不等 ANSI 光标回复）：长回复结束后立刻 Page Up、移动鼠标并滚轮滚动，回到底部，调整窗口大小并继续提问。切换历史、面板和运行视图时连续输入不得丢字。分别正常退出、触发可控 I/O 错误、发送可捕获终止信号、用测试版本触发 panic 展开。确认先关闭鼠标和括号粘贴，清空待处理输入后恢复控制台模式，shell 不出现鼠标报告、位置回复或多余按键，输入、回显、粘贴正常。强杀或终端已断开时不保证能写出复位序列。
- 分别在空闲、运行中历史视图和 `Ctrl+O` 查看器连续按 `PageUp`，翻到顶后马上按 `PageDown`，检查只重绘缓冲按键的最终位置，反向翻页立即生效。

### `/model` 短名和全名同一行

1. 用本地模拟提供商配置有短名、没有独立短名和中文短名的模型。打开 `/model`，确认每个模型只占一行，例如 `GLM-5.2  opencode-go:glm-5.2(xhigh)`。有短名时全名列按显示宽度对齐，没有独立短名时只显示全名。缩窄窗口，先缩减列间空白，放不下两列时优先显示全名。
2. 在内联终端分别按短名和提供商 ID 搜索，选择第二项，按 `→` 再按 `←`。每次调档后标题、搜索框、搜索词、选中项和底部提示都应仍然可见，不能只剩模型行。`Enter` 切换后重新打开，`✔` 应跟在当前模型全名后；`Esc` 不保存临时选择。

### Telegram 回复格式

1. `cargo test --locked -j 1 -p deepseek-code-im --lib channels::telegram::` 使用本地模拟端点。检查首次发送、原地编辑和附件说明遇到 HTTP 400 `can't parse entities` 仅去掉实体重试一次，保留话题、消息 ID、按钮或附件；其他错误不重发。
2. 真机须另行授权。本人私聊要求分批输出标题、粗体、斜体、删除线、行内代码、带语言的多行代码、链接、引用、列表和表格；核对未闭合代码块期间仍可更新，最终标题加粗、表格等宽，普通 `a_b < x & y > 2 * 3` 原样显示。触发审批并检查按钮；用 ImNotify 检查同样的文字和图片说明。
3. 用含 emoji 的长回复跨越默认分段点，检查首条原地更新、后续分段各一次，能放入单条的代码块整体换段，超长代码续段仍为代码。按解析后 UTF-16 计，正文最多 4096、说明最多 1024，说明超限应在上传前报错。

### Discord 内置文字渠道（真机另行授权）

自动测试只用临时目录、回环 HTTP / WebSocket 和假凭据。真机验收由账号持有人在隔离服务器和独立数据目录执行，按 [Discord 接入](im-integration.md#313-discord内置无需-dsh-im) 配置最小权限及本人白名单。不要上传真实令牌或完整状态文件作为证据。

离线验证入口（按顺序运行，最后一项只在有足够内存的远端执行）：

- `cargo test --locked --offline -p deepseek-code-im --lib -- discord --test-threads=1`：身份校验、持久化和脱敏，收发、分段、编辑、输入状态、附件、审批、拒绝准入、429、恢复和取消。用例在 `crates/im/src/channels/discord/tests.rs` 和 `crates/im/src/hub/inbound_tests.rs`。
- `cargo test --locked --offline -p deepseek-code-cli --test tools_cli -- im_login::discord_login_rejects im_login::im_slash_command --test-threads=1`：拒绝参数传密及空输入，`/im` 和 `/im discord` 引导。
- `node_modules/.bin/vitest run src/components/IMIntegrationPanel.test.tsx --maxWorkers=1`：模拟 Bridge 返回 Discord，核对面板登录提示。
- 远端：`cargo test --locked -p deepseek-code-runtime --lib -- discord_lists_only_known_targets fresh_bundle_lists_one_skill_creator bundled_defaults_enable_the_always_available_toolkit --test-threads=1`：ImNotify 线程归属、脱敏、技能发现和默认状态。核对三个用例名称，不以编译成功代替。

真机步骤：

1. 查看 `/im discord`，在终端执行 `dcl im login discord`；确认输入不回显，名称正确。检查 `dcl im status --json` 与 Desktop 渠道列表只有账号名和 ID，没有令牌。错误令牌不得替换已保存账号。
2. `dcl im run` 后私聊、频道 @、两个已有线程分别 @，确认答复不串线。普通频道消息、其他机器人、非白名单用户及其按钮操作不得触发回合、审批或下载。
3. 请求长回答，检查输入状态、原位编辑、含 emoji 的长代码块和续发。用无害操作触发审批，分别点允许、拒绝；重复点击不重复执行。发 `@机器人 /cancel` 中止一轮。
4. 双向发无敏感信息的图片和文档。`ImNotify` 先列目标，再分别向已核实的私信、频道和线程发送，核对实际收件位置。超限、拒收不报成功。
5. 在测试网络中短暂中断再恢复，确认同一会话继续、消息不重复。用模拟服务测 429，不要向真实服务刷请求。退出测试进程，移除测试账号及临时数据。

### Discord 语音与本地转写（真机另行授权）

离线自动检查和编译前提见 [IM 通话](im-calls.md#discord-构建与接入)。以下步骤只在参与者知情同意后进行，使用无敏感内容，勿提供令牌、完整状态文件、原始音频或其他人的转写作为测试报告。

1. 新建专用 Discord 测试服务器，建一个文字频道、一条已有公开线程和一个普通语音频道，限定为测试成员可见。所有人应能看到父频道的公告和线程文字。准备带 `discord-voice` 的测试版 `dcl`，设置独立的 `DEEPSEEK_CODE_DATA_DIR`；不要使用生产机器人或并行启动其他 IM 宿主。
2. 在 [Developer Portal](https://discord.com/developers/applications) 新建应用和 Bot。启用并保存 **Message Content Intent**，Interactions Endpoint URL 留空。语音版自动请求普通 `GUILD_VOICE_STATES`，不需特权成员或在线状态 Intent。
3. OAuth2 → URL Generator 选 `bot`，只选 View Channels、Send Messages、Send Messages in Threads、Attach Files、Read Message History、Connect、Speak（合计 `274881154048`）。不选 Administrator 或创建线程权限。用生成的链接邀请到测试服务器，检查频道覆盖权限。
4. 登录前，在同一测试数据目录运行 `dcl im allow discord <用户ID>`（替换为测试用户本人的 Discord 数字 ID），再用 `dcl im allow discord` 确认名单只含获准的测试用户。空名单对文字不限制，但不能发起通话。由使用者执行 `dcl voice-config local --model tinyasr --language auto` 准备本地模型。运行 `dcl im login discord`，只在隐藏输入框粘贴 Bot Token，核对机器人名称，再运行 `dcl im run`。也可先在已设名单但无模型的独立目录试一次，确认提示配置命令、不下载、不入会。
5. 白名单用户进入语音频道。先试私信、未 @、非白名单、父频道直接请求和没有真人加入的场景，均不得录音。仅在已有线程发送 `@机器人 join` 后加入发起人所在语音频道。确认机器人没有发声，父频道公开提示「正在录音和转写」和停止方法。另测允许线程发消息但禁止父频道公告：应退出，不产生通话文件。
6. 公告后两人先轮流、再同时说不同的中英文短句，停顿后换人，测试中途加入、离开和网络短断恢复。核对逐人文字、临时稿合并、定稿不重发。由白名单用户在同线程 `@机器人 刚才说了什么？`，核对引用；其他线程不附带记录。文字问答会使用已配置的模型，若需完全本地处理请用本地模型。检查真实 DAVE 解码是否有声音；若持续讲话无解码，记录父频道诊断和时间，不把已入会视为解码通过。
7. 分次测试 `@机器人 leave`、所有真人离开、机器人被移出或移到别处、结束测试进程、短时长和小容量限制。只在监听前改测试状态的 `settings.call_limits`，例如分别设 `seconds: 20`、`bytes: 65536`。核对结束原因、不跟随、不自动重入；恢复默认每通 3600 秒、所有轨和记录合计 536870912 字节。
8. 出声问答：先执行 `dcl phone setup`，入会公告应说明怎样提问。白名单用户说“助手，刚才说了什么？”和 “Hey assistant, what did we say?”，核对出声回答、线程里的「AI 助手」一行和同时继续的转写。未点名的问题、非白名单用户点名提问、「我们的助手……」这类提及都不得触发。回答中直接开口说别的话，应在约半秒内停下并回答新的话；另一人说话不打断。发送 `@机器人 start_chat` 后不叫名字提问，应回答，另一名白名单用户不叫名字则不回答；`stop_chat` 后恢复点名。只说英文的人发出 “huh”“did you” 等短句，不得写成中文。去掉机器人的 Speak 权限后再问，父频道应提示检查权限。`dcl im voice --off` 后重新入会，机器人应静音。用 `dcl im voice --voice serena --speed 1.3 --model 平台::模型` 改声音、语速和模型，重新入会后应生效；问需要联网的问题，应立即听到“请稍等。”。再用 `dcl im voice --voice stella --speed 1 --recognition deepseek` 重复一遍（使用付费服务）：公告应说明语音会发给 DeepSeek，短促的 “yes”“okay” 不得写成中文；断网时应改用本机识别和声音；没有 DeepSeek 密钥时命令应拒绝。
9. 停止后在测试数据目录的 `data/sessions/<storage_key>/calls/<通话编号>/` 检查 `track-*.wav`（16 kHz 单声道）和 `transcript.jsonl`（参与者映射、起止时间、定稿、缺口和结束原因；`participant` 为 `assistant` 的音轨是机器人送出的声音，`spoken_answer` 行里 `gaps_ms` 应为 0）。检查 Unix 目录 0700、文件 0600，Windows ACL 仅当前用户可访问。删除该通话子目录即可清除本地通话文件；另行清理 Discord 消息、问答历史、测试账号和服务器。

### Telegram、Slack、QQ 入站附件

自动检查只用临时数据目录和回环模拟端点，不启动真实监听。发布后真机检查须另行授权，将 `allowed_senders` 限制为本人，在本人私聊用无敏感信息的小样本。Slack 旧应用先添加 `files:read` 并重新安装授权。

1. 每个渠道分别发无说明的图片、带说明的语音或音频、短视频、文本文件和多件附件。用图片中的随机标记验证视觉输入，不能只根据文件名猜测；用 `Read` 核对视频和文件路径可读。验证原生音频、已配置转写和两者都不可用的情况，不得把路径当成转写结果。
2. Telegram 发一个含不同图片和说明的相册，默认等待约 10 秒后仅进入一轮、顺序正确；Slack 在私信话题发多文件，回复仍在原话题；QQ 核对网关提供的 CDN 地址可用时能收到文件。用同名文件确认内容互不覆盖。
3. **只用模拟事件**：未授权发送者、未 @ 的群消息、相似机器人名、重复事件不触发文件请求。用相同相册 ID 的不同人、群、话题确认不混合。Slack 模拟权限不足，QQ 模拟非官方地址，Telegram 模拟失效 ID。确认用户收到明确原因，日志和回复不含凭据或签名地址。
4. **只用模拟端点**：测试第 11 件、单件 20 MiB 以上、累计超过 50 MiB、跳转、拒绝、过期、断流和超时；检查没有残留半包或越界文件。混合成功、失败和 `/help` 说明时，成功文件与说明仍进同一回合，不执行指令或审批；无文字且全失败时只提示，不请求模型。

### IM 会话的权限与设置指令

自动测试覆盖指令解析、按会话保存权限和审批往返；真实渠道上需人工确认。用测试机器人启动 `dcl im run`，在没有配置 Auto 分类器时：

1. 让模型用 `ImNotify` 给当前聊天发一条消息：聊天里出现审批提示，回复 `1` 后送达，回复 `2` 后模型收到拒绝。
2. 审批等待时发送 `/permissions dont-ask`、`/cancel`：指令立即执行，不会提示“请回复 1/2/3”。
3. 在两个聊天里分别设置不同的 `/permissions`，重启监听后各自保持。
4. `/mcp` 显示已配置的服务器已连接，模型能调用其中的工具；停止监听后没有残留的 MCP 进程。
5. `/skills`、`/tools` 翻页、搜索和设置后，终端的对应面板显示相同状态。
6. 让模型用 `Bash` 的 `run_in_background` 运行 `sleep 20; echo finished` 后结束回合：约 20 秒后聊天里主动出现结果和模型的回答。同一会话在终端打开时，结果只在终端出现。微信、QQ 只发模型的回答。
7. 用 `inspect_dcl.py session` 查看这个会话，工具耗时不是 0。

### `/effort` 跨启动记忆

用独立数据目录和本地模拟提供商启动 `dcl`。输入 `/effort high` 后退出，不带参数重开新会话：`/effort` 和状态栏都应显示 `high`，主请求也应携带该档位。另起 `dcl --effort low` 只覆盖本次；下一次普通启动仍为 `high`。用快捷键或 `/model` 调整强度后，新会话应沿用确认的档位。执行 `/effort default` 后再新开会话，应回到模型默认；恢复之前设为 `high` 的会话应仍是 `high`。

### `/config` 助手名称与实际系统提示词

在独立数据目录启动 CLI，使用本地模拟提供商检查请求，而不是根据模型回答的名字判断。首次请求的内置提示词以 `You are deepseek code,` 开头；打开 `/config`，输入完整键 `assistant_name`，应只剩 **Assistant name**。选中后输入 `星河 助手`，下一轮应以 `You are 星河 助手,` 开头。追加提示词时保留该名称和追加文本；完整替换时只使用用户提供的提示词，不额外添加身份段。用 `/config assistant_name` 查看，`/config assistant_name clear` 清除，再打开面板应显示默认名；其他设置保留。

### I56：父轮次转入后台后的子代理树

- 在真实终端用本地模拟模型一次返回两个 `Agent` 调用（同类型，描述分别为 A、B），分别阻塞两个子请求。两个后台调用、或先后台后前台时，应同时看到 A、B；依次放行后应只剩 B、再无子行。混合模式下另起一轮，在两个请求均阻塞时按 Ctrl+B 返回输入框，重复检查这三个状态。
- 两个前台调用即便在同一模型响应中也会串行执行：先仅有 A，放行 A 后仅有 B。再测一次在 A 运行时按 Ctrl+B，返回输入框后仍应依次看到 A、B，而不是空树。用实际抵达模拟端点的请求核对屏幕，不把两个调用声明当作并发执行。

### 文件锁的平台一致性

2. 在 Android 真机运行同一锁测试，并用首次创建的会话发消息。真实存在的竞争者仍被拒绝，正常会话可以开始问答。

### A. 输入框换行

1. 空闲时输入文字，按 `Ctrl+J`，再输入文字：显示两行，没有发送。
2. 空闲时按 `Shift+Enter`、`Alt+Enter`、行尾 `\` 加 `Enter`：都换行。
3. 模型运行中重复以上操作：换行且不发送，输入框真正分行显示，内容很长时最多显示 8 行并随光标滚动。
4. 多行内容中按 `↑`/`↓` 在行间移动光标；到第一行或最后一行时才回到历史记录。
5. 普通 `Enter` 仍然发送，斜杠菜单打开时 `Enter` 仍然选择菜单项。
6. Windows 上 `Shift+Enter` 依赖输入读取方式：ConPTY 按 Win32 输入记录发送带 `SHIFT` 的回车，而 `ENABLE_VIRTUAL_TERMINAL_INPUT` 会把它重新编码成普通回车，直接发送。`crates/cli/src/terminal/paste_input.rs` 的 Windows 读取器保持记录模式，不要改回 VT 输入；改动后要在真实 ConPTY 里复测本条和多行粘贴。

### A2. 多行粘贴

1. 用 `Shift+Insert` 或终端自己的粘贴快捷键，把一份多行文本（例如 30 行、约 800 字）粘贴到输入框：输入框显示折叠摘要，没有发送任何内容。
2. 再按一次 `Enter`：整段文本作为一条消息发出，内容与原文一致，包括空行、中文和换行位置。
3. 同一段文本分别按“一次性写入”和“分块写入、块间有停顿”各测一次，结果相同。
4. 模型运行中重复第 1 步：文本进入草稿，同样不发送。
5. Windows 说明：ConPTY 把粘贴中的换行（U+000A）报成 `VK_RETURN` 加 `CONTROL` 状态，读成按键就是 Ctrl+Enter。`crates/cli/src/terminal/paste_input.rs` 把这种记录还原成粘贴文本；真实按下的 Enter 带 `\r`，不受影响。改动后要在真实 ConPTY 里复测本条和场景 A 第 6 条。

6. 手工再测连续粘贴、运行中草稿、重启和 fork 后用 Read 分段读取；

9. 手工复查 `--yolo` 下默认仍为取消、Esc 退出、`/messages list` 输出 ID、`/messages delete ID` 仍需确认。

### A3. 提交提示词时输入框交接无抖动

1. 36×100 真实 PTY/ConPTY 首轮打开时，Tip 位于输入框上方而不是 footer 下方，并以 `  ⎿  Tip:` 开头（空闲和运行中相同）；底部的上边框、输入行、下边框、footer 固定占据最后 4 行（`rows - 4 .. rows`）。
2. 首轮按 `Enter` 提交后（模型响应门控延迟期间），不擦除底部输入框，不产生一行下移；工作态状态行直接出现在输入框上方，且带有初始模型标签。
3. 首轮流式回复完成并交棒回空闲态、以及第二轮提交并在请求门控期按 `Esc` 取消期间，底部输入框边框与 footer 始终停留在同一组屏幕行，且请求期 `Esc` 可正常中断并返回空闲态。
4. 满屏状态下提交与接管不会把旧输入框/旧 footer 滚进 transcript。
5. 网络很差、终端又不支持同步输出（DEC 2026，例如 Xshell、FinalShell、macOS Terminal）时，SSH 会把一帧拆成多个包，终端会显示半写的帧。因此空闲输入框和运行中的帧都不能先擦除再重画。Live 只滚动输入区上方的历史，不得先滚动整屏再把输入框画回。`terminal::live` 与 `terminal::input::editor` 中名称含 `without_blanking` / `never_blank` / `keeps_the_box_on_screen` 的用例把输出逐字节送入 vt100，每个字节后都检查输入框和状态栏仍在底部。真实进程验收：用慢速 mock（响应头延迟 3 秒，块间隔 0.4 秒）跑三轮，strace 记录 dcl 的全部写入，再用 pyte 逐字节回放并忽略 `?2026h/l`，输入框或状态栏缺失的写入应为 0。2026-12-10 Linux 结果为 0（修复前回合开始、回合结束、空闲接管与空闲重绘都有缺失）；脚本在开发目录 `runs/live-flicker/`（`slow_mock.py`、`record.py`、`dcl-strace.sh`、`replay.py --no-sync`）。macOS 与 Windows ConPTY 未运行。
6. 在 tmux 中用本地 mock 连续调用 6 次 Read，首次响应前输入唯一草稿，不按回车。
7. 在 Page Up 查看历史时修改草稿，让模型在此时结束回合。检查空闲态保留阅读位置，Ctrl+End 返回后能看到最后的回复和修改后的草稿。

**普通可写回合的 Todos**：运行中先用 `TodoWrite` 写入一项进行中和一项待办，再把两项都标为完成。不按键时，计数标题和 `[~]` / `[ ]` / `[x]` 编号行须紧挨活动进度行上方；`Ctrl+T` 可临时收起运行中的预览。只要有一项未完成，清单就保留已完成项。最后一项完成后，无需再写 `[]`：活动行和本回合结束页脚上方均不再显示清单，`TodoRead` 返回空数组。`--resume` 后清单仍为空，历史 `Update Todos` 调用保留原记录。恢复旧版保存的全完成清单也应得到相同结果：旧页脚不显示清单，`TodoRead` 返回空数组，不需要重新写入。

**前台 Brush 更新 Todos**（进程内和沙箱子进程）：原生 `TodoWrite` 建立清单后，用 Bash 执行 `dc-todo-write --completed A --in-progress B`，活动行与本轮页脚应保留两项。下一轮执行 `true && dc-todo-write --completed A --completed B`，确认活动行与本轮页脚均不再显示清单。`--resume` 后第一轮仍显示当时的两项，第二轮不再显示。另验写入后执行 `false` 仍反映已提交的写入，而只打印 `No todos.` 或写入参数无效不能清空未完成项。

### A3a. 菜单和列表切换时不清屏

人工检查（慢速 SSH 终端最明显）：

1. `/permissions`、`/hooks`、`/mcp`、`/model`、`/messages`、`/rewind` 中切换标签、进入下一级、返回：画面直接变成下一个，不闪出对话内容，也没有空白停顿。退出后对话和输入框位置不变。
2. 在 `/permissions` 输入一条无效规则：错误显示在对话区，菜单随后继续可用。
3. `/config` 打开模型、搜索、Shell 等子选择器再返回，外层面板完整。
4. `/rewind` 恢复对话、切换会话、改 `/config color-scheme` 后，屏幕一次换成新内容；`/rewind` 不清除终端里更早的滚动历史。

### A4. 斜杠补全菜单输入不闪烁、不残留

1. 对话历史（含已提交提示词的白色 `────` 分隔线）紧邻空闲输入框上方时，输入 `/` 弹出 5 行命令补全菜单，再继续输入 `c`、`o`、`x` 与退格：
   - 保持 5 行菜单期间，普通编辑/导航按键不先清空菜单再重画，中间帧不得闪出菜单底层的 `────` 分隔线或空白（普通视图与 `Alt+M` 紧凑视图均为单帧合成）；
   - 匹配行数收缩（如输入 `/cox` 变为 1 行 `/context`、`/coxz` 变为 `No commands match`）时，仅恢复露出的背景行，仍被菜单覆盖的行原地更新且隐藏光标；
   - 按单次 `Esc` 可直接关闭菜单或 `No commands match` 提示（保留草稿），提交 `Enter`、输入框增高触发滚屏或缩放/鼠标操作前菜单干净清除，历史与滚动缓冲中不残留任何菜单行；

### B. 运行中排队和撤回

让模型运行一个较长的命令（如 `sleep 40`），在此期间操作：

1. 输入消息按 `Tab`：显示在工作区下方，输入框提示 `Press up to edit queued messages`。
2. 再输入消息按 `Enter`：两条都显示，运行中的工具行也还在。
3. 排三条消息：三条都显示，工具行也还在。
4. 输入框为空时按 `↑`：所有未读消息按发送顺序回到输入框，排队区清空。
5. 清空输入框后等这一轮结束：撤回的消息没有发给模型（数据库 `messages` 表里没有对应的用户消息）。
6. 不撤回时：`Enter` 的消息在下一个工具结果后交给模型，`Tab` 的消息在这一轮结束后作为下一条发送。
7. 输入框有内容时按 `↑`：仍然是历史记录，不撤回。
8. 后台任务通知不会被 `↑` 取到输入框。

### C. 点击展开和合并

在独立数据目录中打开 `/config` 的 Config 页。**Color scheme** 和 **Tool display** 初始均为 `default`。输入名称筛选条目，检查说明和两个可选值，按 Enter 或空格循环切换。也可以执行 `/config color-scheme default|e-ink` 和 `/config tool-display default|compact`。分别设置后检查 `<data>/config/settings.json` 的顶层 `colorScheme`、`toolDisplay`，保留另一项和已有设置。在打开一个 Read 的情况下切换配色，再来回切换布局。核对文件末行仍可见，另一条同名 Read 仍关闭。重启后用 `--resume` 再次检查。

| Color scheme | Tool display | 应看到的结果 |
|---|---|---|
| default | default | 对照 `0df5fabd` 检查 Todo 的清单、Edit 的 diff 预览，以及 Read 等工具最多四行的结果预览。成功发送和收到的代理消息均按第 9 项显示完整正文。 |
| e-ink | default | 预览和消息布局相同。在 dark 和 dark-daltonized 主题下，Todo、Edit 标题和后台输出中的近白文字使用终端前景色。逐一核对六个主题的文字颜色；diff 的普通内容不铺底色。 |
| default | compact | 保留主题前景色，使用下面的单行工具标题、点击展开和消息格式。 |
| e-ink | compact | 同时启用上述白底配色和单行布局。 |

1. 编辑文件后，修改行显示 `● #N Updated 路径 (+x -y) (click to expand)`，默认只有一行。
   用 ApplyPatch 新增、移动和删除文件。检查 Added、Moved、Deleted 的路径及计数和 Updated 一样跟随终端默认前景色，展开与收起时均不强制白色，动词和 diff 的增删配色不变。
2. 点击后显示完整 diff，末尾有 `(click to collapse)`；再点击回到折叠状态。
   在 `Color scheme = e-ink` 下展开已完成的 ApplyPatch，检查未改动行的正文（包括代码关键字、数字和窄屏折行）跟随终端默认前景色；行号、增删标记和替换字符保留原配色。切回 `default`，同一段上下文恢复主题配色。
3. 点击显示完整多行命令和输出，收起后恢复一行。点击展开到末行（含空行），再次点击收起。
4. `--resume` 后，修改行的显示和点击效果与上面相同。
5. 思考内容 `Thought ... (click to expand)` 和较长的用户消息也能展开、收起。
6. 在工具返回前按 `Ctrl+O` 并保持详细记录打开。详细记录保留打开时的 `○`，调整宽度或按 `[` 打印时仍使用这份记录。

8. 用 TodoRead 读取三个状态的清单，在默认预览、点击展开和历史中核对 `[ ]`、`[~]`、`[x]` 和任务文字，而不是 JSON；用多行脚本分别运行 Python、Bash 和 PowerShell，点击折叠标题应先看到含空行和缩进的完整命令，再看到输出；

9. 两种工具布局中，成功发送的消息都显示 `● #N SendMessage(收件人,queued)`，收到的通知显示 `● Message from Agent (发件人) · queued`，两者在 `⎿` 后保留全文。没有发件人名称时显示会话 ID。在 compact 布局下，普通工具默认一行；Read 显示 `(click to preview)`，缩窄窗口时长路径按终端列宽缩成 `...)` 并保留提示。点击预览应读到最后一行，再次点击恢复原样。

10. 两种布局中的 `McpInstall` 默认都只显示一行，例如 `McpInstall(mobile-mcp, Mobile MCP, stdio)`。点击标题，先看到本次实际传入的完整 JSON（`env` 和 `headers` 保留键名，值隐藏），再看到安装结果或错误。再次点击收起；用 `--resume` 打开同一记录后重复检查。

在同一 Linux PTY 中验证详细记录的以下边界。用本地模型夹具将第二次响应暂停，分别在回合进行中和结束后按 `Ctrl+O`。

- 先用 `TodoWrite` 保存一份清单，再提交六项待办，分别让第六项缺少 `status`、状态无效或正文全为空格。错误应指出 `todos[5].status` 或 `todos[5].content`，区分状态缺失和无效。每次失败后用 `TodoRead` 确认原清单未变。
- 再拒绝一次有效的 `TodoWrite` 调用。点击和详细记录都显示各自的失败或审批决定。成功 Read 的文件中间即使有完整的拒绝提示语，仍能查看其前后两行。
- 让 Bash 输出两行，在结束前展开一次。重启 `--resume` 后，点击和详细记录显示当前任务状态、命令及输出。查看不消费完成通知；超时转后台前捕获的文本仍可见。
- 让两个已命名的会话互发多行消息。收件人的空闲详细记录、模型消费前后重启的记录，都只显示一份带原名称、状态和正文的消息。另用 `--print --verbose --output-format stream-json` 对照原有原生和 SDK 回执字段。
- 两次打开详细记录都只应看到每个工具一次。窄屏换行后命令与 diff 尾部可达，Edit 保留增删配色。子代理的 Agent execution 面板直接显示 Read 正文。展开 405 行的已批准计划，检查最后一行。

### C2. 紧凑工具组与复制不跳动

1. 用 `runs/ux/drive.py` 和开发目录 `.venv/bin/python` 在独立数据目录驱动真实 PTY。分别直连和独立 tmux 运行 `/rename control`、`/copy-session-id`，保存 Enter 前后原始字节与快照。复制反馈在原输入框状态行；没有擦除到屏幕末尾、切换输入模式或重画边框。OSC 52 只传剪贴板数据，不能包含来自文本的光标/清屏控制。tmux 的 `show-buffer` 必须为会话 ID。运行中复制仍需保留当前工具和输入区。
2. 本地模型 fixture 运行 Bash、Glob、失败 Read，Alt+M 摘要应显示 shell/read/patterns 和失败数。点摘要展开，点组顶部 `click to collapse` 收起；组内工具仍可独立切换短结果/完整结果。Alt+M 关闭再打开恢复摘要；普通视图和 Ctrl+O 不受影响。恢复会话后重复同一检查。
4. 本地 mock 返回未知名称的 `ToolLoad` 调用（例如 12 个 `✈️`），确认结果记为失败。恢复会话，在 64 列打开紧凑模式并调整到 32 列。CLI 应继续运行，摘要按终端列宽保留完整字素和右括号。在 `terminal::tool_view`、`terminal::scrollback`、`terminal::progress` 中回归 CJK、变体选择符、ZWJ emoji 和组合字符，包括极窄列宽。

### C3. 拖动选择与右击复制（SSH/tmux）

1. 在提示符、模型输出和 `Ctrl+O` 记录里按住左键拖动：出现反色选择，松开后高亮保留，输入框上方内容区右下角显示 `按 c 复制`（英文界面为 `Press c to copy`）；在保留的选择上右击或按 `c`，所选文本进入剪贴板，高亮消失，同一位置显示 `已复制 N 个字符`（英文为 `Copied N characters`），且 `c` 不会插入草稿。提示约 2 秒后自动消失，按任意键也会立即消失；底部状态栏保持默认。提示行不得出现反色或其他背景色。没有选区时再次右击不复制、不报错，按 `c` 正常输入。
2. 复制失败的路径在内容区显示 `复制失败`，选择同样取消；滚轮、左键点击展开、单双击状态行复制保持原行为。
3. 本地桌面终端：右击后粘贴应得到原文，包含中文和换行；本地会话仍优先使用系统剪贴板。
4. 在 tmux 中运行（含 SSH 远程主机）：tmux 需已开启 `set -g mouse on`，应用才能收到鼠标事件；拖动选择后右击，`tmux show-buffer` 应为所选文本，屏幕上不再保留反色高亮，内容区右下角显示 `已复制 N 个字符`。外层终端支持 OSC 52 时，`load-buffer -w` 也应把同一文本送到本地剪贴板。即使远端存在 `pbcopy`/`xclip`，也不能只写远端剪贴板。
5. 运行中的反馈还要单独验证：模型流式输出时拖动选择并右击，内容区右下角提示出现且流式输出继续；等待约 2 秒确认提示自动消失。分别用 `LC_ALL=zh_CN.UTF-8` 和 `en_US.UTF-8`（或 `config.json` 的 `language`）启动，确认中英文提示都正确，且提示行没有背景色。`Ctrl+O` 全页记录和文件差异页仍在各自页脚显示 `Copied N characters to clipboard`。
6. 自动回归（分别执行）：

7. 平台说明：Windows ConPTY 的右击由 crossterm 鼠标事件驱动；macOS/Linux 的 SSH+tmux 需要真实终端复验，不能用本机单测替代。

### D. 中途关闭后恢复

这些场景都要在关闭后立刻恢复一次，因为被杀的前端留下的占用记录要几秒后才过期。

1. **只关前端，worker 还活着**：`--resume` 显示任务仍在运行和任务 ID；`/continue` 立刻接回同一个任务，命令不重新执行，结束后输出结果。
2. **前端和 worker 都被杀**：`--resume` 提示已恢复中断状态；`/continue` 开始新请求。模型收到的结果说明工具没有执行完，不能把它当成成功。原来的任务记录变为 `failed`，原请求不重放。
3. **带 `--permission-mode` 恢复已崩溃的会话**：不再报告 `active background work`。
3a. **只有 supervisor 被杀**：worker 主进程约 5 秒内自行退出，之后可以恢复。supervisor 在启动 host 之前就把自己的 PID 写进 worker 记录，并通过内部环境变量把同一个 PID 交给 host，因此即使记录在 host 第一个 tick 之前就损坏，host 仍能识别“owner 已退出”并自行退出；它不会因为记录不可读而永久占用会话。host 读到该变量后立即从自己的环境里移除，不传给子进程。
4. **worker 长时间无响应但进程还在**：`/continue` 不接回，提示用 `/tasks show ID` 查看，并给出任务 ID。
5. **会话被占用时发送普通消息**：报错包含任务 ID 和 `/continue`，消息没有提交。已完成但仍在收尾的回合不算占用：发布完成早于 host 释放准入，所以紧跟完成之后的提交会等待真正的释放事件再准入；超过宽限仍未释放时按“未提交”返回 busy，不排队、不重叠。真正运行的回合（含空闲子代理唤醒）立即拒绝。
- **重启后继续**：在空闲可写会话运行 `/restart --continue`，或让本地 mock 调用 `Restart({"auto_continue":true})` 后正常结束本轮。替换进程应恢复相同会话，不按键便按 `/continue` 继续一次。随后执行无参数 `/restart`，应停在输入框；`Restart({})` 也应等待输入。
- **macOS 同路径更新**：在隔离 data-dir 和 PTY 中，用正式旧版副本向本地 mock 提交一轮，再把同版本号的不同构建原子替换到副本路径。分别由旧端发起 `/restart` 和 `Restart`。在 mock 收到下一轮时用 `lsof` 将连接来源端口对应到 engine PID，核对 engine 和 supervisor 的加载 inode 都属于新文件；旧代已停止，会话 ID 和首轮历史保留。同一新构建再复制替换一次，重启应保留原 PID。另测普通 `--resume` 不换代；有活动请求或后台 shell 时不切换、不自动续跑，原工作仍能完成。
- **重启交接显示**：让 mock 留下一项进行中的 Todo，再传 `auto_continue: true` 和 `reason` 调用 `Restart`。运行时和恢复后，标题括号内都应显示实参，无参时没有括号。检查恢复后的最后一段答复：正文保留，与 `● Restart complete; continuing this session.` 之间恰好空一行，没有上一轮 Todos、耗时或等待输入提示。续做回合仍能读到该 Todo；另行 `--resume` 时仍显示正常页脚和等待提示。
6. **没有活动任务**：显示 `Session restored; waiting for input`，`/continue` 正常继续，通知只在继续后才唤醒模型。等待期间用 `dcl sessions send <ID>` 新发的消息会立即开始执行；恢复前就在队列里的输入仍等 `/continue`。
7. 恢复后的历史里，没有结果的工具调用显示 `No result recorded`。

#### D8. 直连无头回合的实时观察

`--print` 和 `--output-format json` 直接执行时，回合以执行租约标为“运行中”，并按秒发布已生成的公开文本和工具行（每个回合只有消息行和工具行，不写逐 token 文件）。恢复时必须按租约和 `execution_turns` 判断真实状态，不能只查 worker 任务；部分回答不能显示成已完成的 `Previous turn`。

1. **原进程运行中恢复**：显示 `A turn is still running in another process since …; this terminal only observes its published progress and closing it does not stop that turn.`，随后以与普通会话相同的富文本工具块显示已发布工具（`● #N`、工作区相对路径、默认的结果预览或 compact 设置下的单行标题和 Read 的 `(click to preview)`、点击后的结果和编辑 diff、复制绑定、`Alt+M` 紧凑分组），助手文本经 Markdown 渲染（首行 `●`、续行悬挂缩进）。不得出现 `Previous turn … duration unavailable`，也不得出现旧的 `● Tool  hint` + `✓ Tool · ok` 两行或重复重放。观察只读：不取得执行租约，不提交输入，不回答审批，不执行工具。
2. **观察期间的新进度**：只有观察开始之后发布的内容才算增量。助手文本按完整行经 Markdown 流提交；没有换行且超过约 200 字符的文本先显示一段并以 `…` 结尾，不能无限缓冲。仍在执行的工具（如 `○ #2 Bash(...)`）显示在内容区、`● Read-only` 上方，不附在 `⏳ Running in another process` 后；打开的 `Ctrl+O` 详细记录也使用空心圆。并行调用各自完成后，空心圆消失，主视图只保留一份对应编号的实心圆结果块；回合结束或中断时仍未完成的工具按历史规则提交 `No result recorded`。
3. **每段独立游标**：一个回合因恢复或压缩包含多个 assistant 段时，每段各自记住已显示位置；重复轮询不重放任何一段。`--resume`/`/resume` 已由 `show_resumed` 渲染的文本和已完成工具通过 `ResumedView` 移交给观察器，后续工具继续按会话中真实的 `#N` 编号，不重复显示。切换到别的会话（`/resume`）会清空状态，空闲会话不显示上一会话的完成信息。
4. **占用期间输入 `/continue`**：只提示继续观察（`Progress appears here as it is published`），不提交新回合。
5. **观察中退出终端**：输入 `/exit` 或按 `Ctrl+C`/EOF 只离开只读视图，提示 `Leaving read-only view; the session continues running in another worker.`，原进程继续运行；不得调用 `quit_worker`，不得 cancel 托管 job、停止 shell 或 shutdown worker，也不得向共享 async hook 目录写 `cancel` 文件。服务端请求数、工具执行次数和数据库中的行都不变。只读占用时 prompt 保持正常样式，状态由输入框上方的常驻只读行表达，不再使用 `… ` 或错误的 `Esc exits`。
6. **原进程正常结束**：仍打开的观察端先显示结束前写入的最后文本和工具结果，再显示 `Observed turn finished · Worked for …`，并清除常驻只读状态；结束后的恢复显示 `Worked for … · done` 和 `Session restored; waiting for input…`。观察本身不打开自动唤醒：排队中的任务通知保持未消费，也不额外请求模型，只有显式输入才继续。观察期间有新工具完成或回合结束时刷新 `Ctrl+O` 记录，保证能看到完整内容。
7. **原进程被杀**：已打开的观察端在宽限期后把 `running` 回合结算为中断，显示 `interrupted · duration unknown`，随后保持空闲、不重放、不自动重新请求。重新打开会话也会结算并提示 “the previous turn was interrupted before it completed and its request was not replayed”。只有显式 `/continue` 或新消息才发出一次新请求。
9. 空闲恢复仍是第 6 条的 `Session restored; waiting for input`，不触发模型。
10. **恢复后从 IM 发下一问**：先恢复到等待输入，再从 IM 提问；观察端应先显示用户原文，再显示本轮的工具和回答。分别覆盖观察端在问题写入之前、之后探测到租约的情况。连续两轮发送相同文字，每轮各显示一次；在运行中恢复时，历史已显示的问题不应再打印。

自动回归：

```bash
python3 dev-support/deepseek-code/super-agent-20261110/harness-fix/h1_pty_acceptance.py <本次构建产物> \
  --out <新的空目录>
```

脚本写入独立的 `results.json`，覆盖上述 1–5 条与正常结束、被杀两类结束方式：观察在附件之后才产生的文本标记、同一观察端跨过完成和被杀的显示、无重复行、排队通知保持不变、退出终端不影响 owner、无换行长文本可见。计数的前提是只统计该回合的请求；仅为会话标题或输入建议发出的请求不属于回合，脚本按请求体把标题请求单独分类，并关闭输入建议。

#### D9. 占用时的只读观察与自动唤醒门禁

另一个进程持有执行租约时，恢复的 REPL 必须保持只读，并且所有会自动开回合的入口都必须先检查占用。

1. **后台任务占用**：`/resume` 显示 `✻ Task … is executing this session since …`，普通消息提示未提交；输入框上方常驻 `● Read-only · occupied by Task … (partial features: observe, /status, /tasks, /resume, /clear, /exit; prompts disabled)`；`/continue` 接回任务，`/tasks attach ID` 打开完整视图，`Esc` 退出完整视图。一次性横幅明确说明被另一个 worker 占用、普通提示词和启动回合的命令已禁用，并以 `/exit` 或 `Ctrl+C` 离开只读视图（不再声称 `Esc exits`）。
2. **直接执行占用**：显示 `A turn is still running in another process since …`，继续以富文本显示已发布文本和工具行，并常驻 `● Read-only · occupied by another worker (partial features: …)`；不得出现原始的 `lock acquisition failed`。观察端 `/exit`、`Ctrl+C`、EOF 或信号退出只关闭本地资源，不打断 owner。
3. **自动入口**：占用期间 task notification、`/loop`、cron、hook wake、remote deferred prompt 都不得创建新 turn；通知留在队列中，占用结束后也不自动提交，直到用户显式输入或 `/continue`。`dispatch_input` 自身也必须再次检查，不能消费队列项。
4. **恢复输入**：owner 结束后显示 `The other turn finished; input is enabled`，常驻只读状态和 banner 都不再出现；之后输入的消息可以提交。
5. **goal proposal 失主**：另一个 frontend 接管 goal proposal 时，任务 view 不退出、不 detach；日志记录一次，重新 acquire 一次，失败则提示 `Goal proposal status unavailable; task output continues.`，文本和工具行继续。心跳每 2 秒续租一次（租约仍为 5 秒），两次续租之间的空闲轮询只读；数据库短暂竞争只记 debug，不写任务日志；持续 5 秒以上才在任务日志记一次 `still deferred after 5000 ms`（附错误），恢复时再记一次 `recovered after N ms`。
6. **切换会话清理**：`/resume`、`/branch`、`/clear` 后，Remote Control 断开并提示，旧 `/loop`、草稿、`NEXT_DRAFT` 和排队提示被丢弃；新会话不会收到旧 remote 注册的消息或权限。
7. **`/resume` 运行标识**：另一个进程执行期间，在第三个终端打开 `/resume`，运行中的会话标题以 `[running] ` 开头，详情第一项是完整 session ID（`{id} · {ago} · {branch} · {size}[ · {path}]`）。在 Picker 搜索框输入 `running` 或 session ID 前缀都能命中该行。非 TTY 的 JSON 列表为每个会话保留原有字段并增加 `"running": bool`。
8. **工具内恢复另一会话的待办**：用 `dcl sessions send` 给 B 排入一条输入，再从 A 的默认 Bash 工具运行 `dcl -C <B 的目录> --resume <B>`，不提供新提示词。B 空闲时执行原队列项；再运行同一命令应提示无待办，不再发模型请求。B 正忙时应报告占用，让原执行者继续，待办不变。不要用真实用户会话做这个测试。

自动回归：

2026-11-26 已在 macOS 用 tmux + 本地 mock SSE 跑通：owner 为 `dcl --resume ID --print`，observer 在 40×140 tmux 面板中 `dcl --resume ID`；脚本和日志见 `dev-support/deepseek-code/session-occupancy-20261126/`（`dcl_occupancy_tmux.py`、`pty-run.log`）。

**只读 Todos**：让 owner 成功执行 `TodoWrite` 后保持运行，另一终端用 `dcl --resume ID` 观察。不按键即应在常驻 `● Read-only` 正上方看到 `Todos (N completed, N in progress, N to do)` 和 `[x]` / `[~]` / `[ ]` 编号行；短窗口可裁减行数，但计数仍涵盖全部条目。保持同一输入框等待下一次写入：更新立即反映在面板上，清空时不显示空标题。用 `Ctrl+T` 收起后，再次写入或只读状态文字变化都不应自动展开；再按一次应看到最新列表。owner 结束后恢复普通输入框和它原来的 `Ctrl+T` 偏好。历史中的 `#N Update Todos` 仍保留当次调用的内容。

#### D10. 已删除目录的只读恢复

保存的工程目录或绑定的会话 worktree 被删除后，历史仍在 `global.db` 与 `data/sessions/<id>/session.db`。交互式 REPL 必须能只读打开，严格执行路径仍必须失败。

1. **严格路径不变**：`dcl --print --resume <id> …`、`--input-format stream-json`、`--fork-session`、`--init-only`、SDK、worker、Desktop 和 `--continue` 仍返回缺失目录错误（工程目录为 `Folder must be an existing absolute directory` / `Project folder is unavailable`，绑定 worktree 为 `Conversation worktree is unavailable; restore it before continuing`）。不得把这些入口降级为只读。
2. **交互式 `dcl --resume <id>`**：不改变启动 cwd，不写目标会话库，不设置权限模式，不运行 SessionStart/Setup hooks，不注册协调行；显示 banner、完整历史与 `✻ Read-only mode: directory no longer exists (<path>).`。普通提示、多行提示、skill 提示、remote 提示、`!命令` 与 `# 记忆` 都提示未提交；`Shift+Tab` 与 effort 键提示只读；`/history`、`/export`、`/copy`、`/context`、`/cost`、`/status`、`/sessions`、`/tasks list|show|sessions|records`、主题/颜色/输出样式的无参数查看、`/help`、`/exit` 可用；`/clear`、`/branch`、`/compact`、`/model`、`/effort`、`/permissions`、`/rename`、`/config`、`/tasks cancel|answer|stop-session|attach` 等起始回合或修改会话/工作区的命令被拒绝。
3. **切换**：在有效会话中输入 `/resume <缺失会话>` 进入只读；缺失目录不得显示为可写。`/resume` 选择器按 `Ctrl+A` 显示所有项目时，缺失目录的详情行带 ` · [missing]`。再次 `/resume <有效会话>` 恢复可写、权限模式和宿主 lifecycle hooks。把原主目录移回原位并保留项目身份后，`/resume <原会话>` 也恢复可写；同名新建的空目录不能继承信任。
4. **保存的 provider/model 已从 `config.json` 删除**：仍以 observation-only 的显示绑定打开，状态行和 `/status` 显示保存的 provider/model 与 `read-only (directory missing)`，`/status` 不探测 worker、工具或语言服务器，状态行外部脚本不执行。
5. **数据安全**：只读打开前后目标会话的 `updated_at`、`message_count` 与权限模式行不变；`turn()`、`clear()`、`branch_saved()`、`set_permission_mode()`、`cycle_permission_mode()` 均被门禁拒绝；`sync_workspace()` 无操作。信任、归档、非 Code、现有目录 canonical 路径变化等错误仍与严格 resume 一致，缺失目录不是信任绕过。

自动回归：

`inspection_tests` 覆盖缺失工程目录、缺失绑定 worktree、未信任、现有目录路径漂移、归档会话/工程、非 Code 会话与 projectless 私有目录；`missing_workspace_tests` 覆盖有效→缺失→有效、重建目录、缺失 provider、状态/模型标签、命令白名单与只读 footer；`resume_tests` 覆盖 `[missing]` 标记。macOS 默认 soft fd limit（256）会让 core 全量测试出现 `Too many open files`，先 `ulimit -n 8192`；该全量套件另有与本次改动无关的并行 cwd/超时失败，单独重跑通过。真实交互需要隔离数据目录与 PTY：先创建一个有历史的会话并删除其目录，再在另一目录运行 `dcl --resume <id>` 或 `/resume <id>`，确认只读 banner、历史、拒绝输入、`/history`/`/status`、`/resume <有效>` 恢复；在 `--resume` 选择器中按 `Ctrl+A` 选择带 `[missing]` 的条目。Windows ConPTY、Desktop WebView 和真实 provider 未在本轮验证。

#### 内联终端：关闭面板后原屏恢复（Windows Terminal / ConPTY 另验）

1. 用隔离数据目录在内联模式启动 `dcl`，打开鼠标捕获，启动一个长时间运行的后台 shell。让本轮先结束，等 `done … · 1 shell still running` 和空闲状态栏稳定。分别用不足一屏和超过两屏的对话，记录整个可见窗口（包括空行、顶部提示、输入框两条边框及状态栏）。
2. 输入 `/tasks`，依次测试列表 `Esc`、`Enter` 看 Shell details 后 `←` 返回再 `Esc`、详情直接 `Esc`。关闭后**先不要点击、拖选、滚动或按键**：逐行对照原屏，正文、完成行、输入框和状态栏必须同时可见，不得有白块、`❯ /tasks`、多余边框或空行。重复十次，检查可见窗口和原生回滚区。再用空输入 `↓` 和连续两次 `←` 打开；用 `Ctrl+S` 暂存草稿后打开，确认草稿可恢复。
3. 在面板里缩窄、降低窗口再退出，检查正文重排、完成行、输入框、状态栏和点击位置；再放大复验。让任务在详情打开时自然完成，退出后只更新计数并正常处理一次通知。另在模型仍在响应时打开、关闭面板，确认活动行和后续输出继续显示。
5. 运行中显示未完成的 Todos，核对最后一项与 `✽ …` 活动行间只空一行；折叠或清空不增加间隔。缩小高度时先舍弃空行，不先丢任务。核对工具点击、翻页和底部光标，分别检查前台、重新连接和只读观察视图。没有活动行的空闲清单和已完成的回合记录间距不变。

#### 后台任务行为

有两个后台命令时输入 `/tasks`：

1. 显示 `Background`、`2 active shells`，每个任务一行（`● 命令  running`），最新的在前。标题最多占 50 列，超出部分显示 `…`，宽终端上状态仍紧跟标题。任务与 `Earlier in this session (N)` 之间空一行，底部提示为 `↑/↓ to select · Enter to view · x to stop · Esc to close`。
2. `↑`/`↓` 选择，`Enter` 看详情，详情里 `←` 回到列表并保持选中项。
3. 列表和详情里按 `x` 停止：任务立即从列表消失；停止最后一个后列表自动关闭，不再输出其他内容。
4. 没有任务时输出 `No background tasks.`。`/tasks completed`、`/tasks show ID`、`/tasks attach ID` 文本命令照常可用。
5. 真实终端另需捕获正文，确认字符属性为默认前景色、默认背景色。

7. 在空闲列表刷新时保持任务库的排他事务，确认方向键移动选中项、Esc 清除面板后再回滚。让托管 shell 的 stdout 和 stderr 都超过 64 KiB，在 1 MiB 以内检查 `/tasks show ID` 和 `/tasks logs ID` 均保留两个流的首尾标记。在 28×40、15×40 的真实终端检查长命令详情的完整标题、相邻两页脚本和底部按键；在紧凑视图也检查首末物理行。对已完成的 shell 和 monitor 用 `TaskUpdate` 改名，重新打开详情后耗时须保持一致。

#### 已有会话的唤醒与独立 dcl 委派

在同一个隔离数据目录、同一临时项目中启动两个真实终端，使用本地模拟模型，不操作实际会话。

1. 保持接收端空闲。发送端通过 `ToolLoad` 加载 `ListSessions`，核对 `SessionSend` 一并出现。按 ID 前缀定位接收端，发送有稳定 `request_id` 和 `notify_when_idle:true` 的文本。接收端不按键就开始一轮，发送端只收一条对应回合的状态通知。再次用同一请求发送不应触发第二轮。
2. 让接收端停在审批提示，向它投递 `next-turn`。确认弹窗未被回答、当前调用未获授权。人工处理原审批后，确认新任务在下一轮执行。关闭接收端后检查普通投递被拒绝；显式排队不会自行启动进程。
3. 在另一轮加载 `Agent` 和 `DeepSeekCode`。在线会话的 `session_id` 应被拒绝，`backend:dcl` 的独立后台任务应显示在 `/tasks` 中。正常完成时通知发送方；用 `TaskStop` 终止后确认任务状态变为 `cancelled`，没有活动目标时不应因此再请求模型。使用 `use_session_provider:true` 时在本地模拟端确认模型一致；不使用真实凭据。

#### dcl watch 外部事件唤醒

仅用隔离数据目录、临时会话、本地模拟模型和测试邮箱，按 [dcl watch](cli-watch.md) 配置。不要连接实际业务邮箱或向外部发送消息。

1. 启动 `watch run`，等第一次成功轮询建立基线。向测试邮箱放入一封匹配发件域的邮件，在接收端不按键，确认空闲终端只开始一轮。核对模拟请求只含预先登记的任务，不含邮件正文、主题或凭据；邮件保持未读。
2. 断开测试 IMAP 服务，再恢复并放入一封新邮件。检查 `watch list` 的失败次数和下次重试时间；网络恢复后只处理新事件。Ctrl+C 停止并重启监听，旧邮件不应再次触发。
3. Windows 上分别检查 `email`、`command` 和 `--resume-closed`：轮询或唤醒时不弹出额外控制台。默认关闭会话只入队，不启动进程；显式允许恢复时只处理这条队首输入，回执与会话记录一致。

#### 后台面板中的 Cron

1. 用 `CronCreate` 创建一次性会话任务和持久项目任务，检查空闲与运行中的状态栏按类型显示计数，如 `1 shell, 2 monitors, 1 cron · ↓ to manage`。只有 Cron 时空草稿按 `↓` 也能打开 `/tasks`。另一会话只计入共享的项目任务。
2. 在列表或详情按 `x` 只删除选中范围内的任务，最后一项删除后面板关闭、计数归零。
3. 会话与项目的任务 ID 相同时，面板按选择删除，`CronDelete` 不得按歧义 ID 误删。一个范围的文件损坏时，面板仍显示另一范围和其他后台任务，显式 `CronList` 报错。创建、删除与到期调度必须互斥，取消删除时文件不变。

#### I7. Monitor 自动续期

1. 省略 `max_runtime_ms` 时，脚本仍在运行也会在首个 `timeout_ms` 到期后结束，最终事件为 `expired`。`max_runtime_ms` 必须是大于 `timeout_ms` 且不超过 86400000 的整数。
2. 启动会输出 PID 并等待本地文件的脚本，收到 `renewed` 后用 `TaskGet` 确认同一任务仍为 `running`。创建文件后，第二条输出的 PID 与首条相同，随后仅收到一个 `exited`。
3. 在收到首次续期通知后调用同一任务的 `TaskStop`，确认任务变为 `cancelled`，最终事件为 `stopped`。
4. 设置 2 秒间隔和 5 秒总上限。用命名管道让本地脚本等待放行，确认首条输出已写入事件后再推进暂停的 Tokio 时钟。验证两个续期边界以及最后一个间隔缩短至总上限。将时钟保持在上限，用 Linux pidfd 单独确认进程退出，再检查最终任务记录和 `expired` 事件。短间隔一分钟内只发一条 `renewed` 通知，重复收取事件应为空。
5. 在真实终端用本地模型 mock 通过 `ToolSearch` 加载 `Monitor`，核对请求中的新 schema。让脚本保持运行直到收到续期通知，确认终端显示该通知，模型恰好收到一条新的续期消息。让脚本退出，再检查模型没有收到重复续期通知。
6. Linux 子代理用本地模型 mock 加载并启动可续期的 Monitor。先等待续期并获取脚本和后代进程的 pidfd，再分别放行子代理正常返回和取消父执行 future。两种情况下任务都进入 `cancelled`，只产生一条 `stopped`，两个 pidfd 都确认原进程已退出，`waitid` 确认直接子进程已回收。正常返回还向父会话报告已停止的任务。
7. 省略总上限时，在当前线程的 Tokio 运行时第一次调度 Monitor 前把时钟推进 60 秒。它仍有完整的 30 秒间隔，观察期内继续运行。计时器赢得 select 时仍直接走原有的 `expired` 分支。
8. 子代理的 Monitor 续期后，通过其会话的普通 `TaskUpdate` 尝试完成或删除任务、清除 `metadata.monitor`、改写 `metadata.log_dir`，四项均应被拒绝。说明和普通 metadata 仍可修改。放行子代理返回，确认脚本和后代都退出、直接子进程已回收、任务为 `cancelled` 且仅一条 `stopped`。普通 `TaskCreate` 和 `TaskUpdate` 也不能伪造 Monitor 标记。
9. 遍历 Monitor 的任务状态表，分别使用普通 TaskUpdate 和进程所有者接口验证所有允许与禁止的状态写入。对三个终态分别测试再次启动、改写结果、重复停止、同态写入和删除；拒绝时同一请求中的说明修改也不能落盘。删除后不能复活原 ID。
10. 在隔离数据目录用普通文件阻止创建日志目录，另一次用不存在的命令模拟启动失败。两次均应能读到 failed 记录并删除。运行时在首次调度前退出也应使记录进入终态。
11. 子代理清理测试先等待脚本发布 PID，再查询已提交的任务库。用四个测试线程并行重复运行正常返回及 TaskUpdate 后返回的用例 20 次。
12. 锁住 SQLite 的 running 提交时，带总上限的脚本不能提前启动。发布成功后以启动脚本时的单调时钟计时；阻止 running 写入时进程的 pre_exec 标记应为空。
13. 脚本正常退出时保持 SQLite 写锁，确认只收到一次 exited。锁在 10 秒重试窗口内释放时，直接查询数据库应看到 completed 和退出结果；锁保持到写入方重试结束时，原记录应保持 running。再次读取和收取事件后仍应看到原记录。
14. 子代理的 Monitor 续期后将真实任务行置为历史状态 in_progress。放行子代理返回，验证父代理确认停止，shell 与后代均退出，且只有一个 stopped 事件。
15. 在上述写锁下归档日志目录，TaskGet 的 4 字节限制和截断标志应与当时已提交的 output 一致。用 1.5 秒后释放的写锁验证普通 TaskUpdate 的备注仍能写入且退出结果保留备注。另一次只将数据库改为只读后释放写锁，确认 TaskGet 和 TaskList 均可读取记录。
16. Monitor 正常退出后，用写锁挡住第一次终态写入，确保 TaskUpdate 已提交再放行重试。对比编辑回执、TaskGet、TaskList 与 SQLite：状态应为 completed，说明保留，updatedAt 取成功写入时的时间，不能早于已存时间（包括带时区偏移和纳秒的时间）。若编辑还设置了 output，终态摘要里的 task_output 应逐字保留该字符串，包括空串。
17. 重试合并 TaskUpdate 的 output 时，对照回执、TaskGet、TaskList 和 SQLite，逐字节核对内嵌 NUL、首尾控制字符、Unicode、转义文本及超过 1 MiB 的字符串。用预置的 JSON 行验证孤立代理项转义的原文，带 NUL 后缀的状态或时间戳不能按前缀匹配。通知的 subject 会过滤控制字符，但应保留 NUL 之后的正文。

### G. 长期记忆

1. `dcl memory add`、`list`、`list 关键词`、`update`、`delete` 输出 JSON；ID 不存在时报错。
2. `/memory` 菜单有 Long-term memories；列表可以搜索，`+ Add a memory` 能添加。
3. 详情里 `e` 编辑后列表立即更新并保留重要性，`x` 删除，`←` 返回，`Esc` 关闭。
4. `/memory` 的说明文件选项和 `/memory show` 不受影响。
5. 使用隔离 data-dir 检查 `/config`：Global、Project、Session 默认开启，Team 默认关闭；分别修改并重启，确认四个选择独立持久化。关闭只停止对应提示词和索引注入，不删除文件或改变受管文件权限。Global 开启时首次启动创建 `data/memory/global/MEMORY.md`，再次启动不覆盖原文。

#### M3 常驻索引（替代逐消息正文召回）

- 用隔离 data-dir 和本地模型端点，给四类索引及正文写不同标记。CLI 固定环境消息含日期，不含索引；示例回复后的首条实际任务消息按 global、team、project 放索引，只含开启且已绑定的作用域；空索引仍显示路径。首次请求不含 session 索引或条目正文；启用 session 后，仅在压缩边界的摘要前看到本会话的索引。另测已开启但未绑定团队，不注入其他团队的索引。
- 用普通文件工具保存条目，核对磁盘索引自动新增链接；下次模型请求在尾部仅提醒新增行，原首条前缀逐字节不变，再发一轮不重复。仅编辑正文时不产生索引提醒。用 CRLF、多字节字符、200/201 行和 25 KiB 临界值检查截断和路径提示。
- 对 summary/native、自动/手动、partial、plan clear context 和 overflow recovery，各在边界前改索引并发送一次，边界后独立改另一个。比较请求与从会话库恢复的重放：当前索引各一次，不重复边界前提醒；仅边界后的改动有新提醒。退出并用同一 data-dir 恢复，比较相同历史前缀的序列化字节。另核对 fork 复制、删除清理及 home/private 项目隔离。
- `memory_compaction::compressed_chat_*` 用小窗口和固定提示、工具配置隔离索引压力。上一轮实际输入加末步回复仍低于轮前阈值，只有新提示或变更索引才超过硬预算。核对仅产生一个本地压缩边界，不请求模型摘要，当前索引和本轮输入各一次；重建后的完整请求（含工具和输出预留）必须能装进原窗口。能装下的请求不得仅因原始历史较长而压缩。

### H. 提示词与工具配置

在数据目录写 `customization.json` 后，用 `dcl -p` 验证：

1. `custom_tools`：模型调用后得到命令的标准输出；`bypass` 下直接运行，其他模式需要授权。
2. 默认请求：没有配置时只带核心工具；`ListDir`、`WebFetch`、`computer_use` 等不在请求里，模型可以用 `ToolLoad` 加载。
3. `tool_loading` 四种组合：启用且按需、只开启用、只开按需、两个都关。两个都关的工具不能加载或调用；只开按需的工具在加载成功后的下一次请求才可调用。
4. 旧 `disabled_tools`：内置工具读作“启用关、按需加载开”。**只有工具页保存**才写入 `tool_loading` 并从 `disabled_tools` 移除内置名称；只保存提示词时旧条目原样保留。非内置条目（例如 MCP 的旧禁用名）始终保留并继续生效：不出现在请求里，直接调用被拒绝。
5. 稀疏保存：只改一个工具再保存，文件里的 `tool_loading` 只新增该条目，未提到的工具继续按默认值或原有旧条目解释。
6. 热变更：模型拿到常驻工具后，在一轮回答进行中把它改为“仅按需加载”，该轮内的后续调用要求先加载；改为两个都关则立即拒绝。已开始的调用不中止。
7. 恢复：重开会话后，只有“模型自己发起、且结果与该调用 ID 对应的成功 `ToolLoad`”恢复加载。用户消息里的同名结构、先结果后调用、ID 不匹配、出错的结果、重复使用或已被消费的调用 ID 都不授权。已改为两个都关的工具不再出现。同一批并行调用中结果顺序不同仍应正常恢复。
8. 真实进程重启：加载工具后退出 `dcl`，用 `--resume` 打开同一会话，首个请求就应包含该工具；在同一数据目录新建会话则不应包含。
9. Responses 协议：使用带 Responses 适配的供应商模型，确认首请求不含按需工具、加载后的下一请求带真实参数结构、工具能实际执行，且恢复后的首个请求已带此前加载的工具。GPT-5.4 及以上的内置 Responses 模型不把加载的工具追加到 `tools`，而是在该 `ToolLoad` 结果之后插入一对 `tool_search_call` / `tool_search_output`（`execution: client`），由后者携带定义；`tools` 数组在加载前后逐字节相同。`ToolLoad` 结果已不在输入里（被压缩或由宿主标记加载）的工具仍放在 `tools`。单测 `provider_runtime::loaded_tools::tests`；真实服务对比加载后下一请求的 `cached_tokens`：追加到 `tools` 时为 0，走 `tool_search_output` 时应接近前一请求的输入量。
10. 运行中改配置：在模型响应期间把常驻工具改成“仅按需加载”，该轮后续调用应被拒绝并提示先加载，且下一次请求不再带该工具。
11. `tool_descriptions`：模型读到修改后的说明，`ToolLoad` 返回相同的工具说明；未设置 `tool_summaries` 时，可加载目录里的这一行也使用该说明。
12. `system_prompt`：`replace` 和 `append` 生效，环境信息仍然存在。
13. 文件语法错误时这一轮报错退出；删除文件后恢复默认。
14. 按需加载后的权限：先加载一个需要审批的工具（例如 `Write`），拒绝审批时工具不执行、目标文件不产生，拒绝结果进入下一次请求；审批等待期间取消本轮，不执行工具也不再发起请求。
15. 请求级一致性：加载后让某个请求先遇到一次可重试错误，同一次逻辑请求的各次 HTTP 尝试携带相同的工具列表；请求快照的工具条目应逐项包含实际发送的名称、说明和参数 schema，token 估算应由该请求体重算得到相同结果；只有下一逻辑请求才按最新加载集合生成新列表，且加载后 schema 字节数确实增长。覆盖 OpenAI 与 Anthropic，并确认 Responses 适配结果。
16. 实际压缩：先成功加载一个按需工具，执行一次真实压缩后重开会话，首个请求仍带此前成功加载且当前允许的工具，模型可直接调用。摘要文本本身不能授权，新会话也不继承。
17. Responses 真实进程重启：用隔离数据目录 `config.json` 配置 Responses 适配供应商（模型 `api` 为 `openai-responses`，内置供应商 ID 为 `openai`），真实 `dcl` 进程加载后退出，`--resume` 新进程的首个 Responses 请求应包含此前加载的工具（GPT-5.4 及以上在 `ToolLoad` 结果后的 `tool_search_output` 里，其余模型在 `tools` 里）。不要用 `--base-url` 覆盖，它会清除内置供应商 ID。
18. 交互终端执行 `/tools`，面板以 `Built-in / Skills / Mcp / Plugin` 四个标签打开：`Built-in` 用 `Space` 改“启用”、`Tab` 改“按需加载”，并按 `Files & workspace`、`Shell & system`、`Web & services`、`Agents & delegation`、`Tasks & plans`、`Automation`、`Context & interaction` 分组；

   在 `/tools` → `Built-in` → `MCP` 检查 `ListMcpResources`、`ReadMcpResource` 和 `McpInstall` 默认只开按需加载。在一个模式用 `McpInstall` 注册本地测试服务，确认本轮后续请求能调用它；切换模式应不可用，直到在该模式执行 `/mcp enable <id>`。

19. 精确名称：`ToolLoad` 接收 `{"names":["WebSearch","ListDir"]}`。数组含 1–64 个非空字符串，名称区分大小写，重复项按首次出现的位置处理。已在请求中或已加载的工具作为 `already_available` 返回，避免重复加载。未知或不可用的名称逐项报告；调用报错且本次不加载任何工具。测试还验证空数组、字符串、额外字段、大小写错误、关键词及 `select:` 输入。

20. 目录每行按 `tool_summaries`、`tool_descriptions`、工具自身 `summary`、完整 `description` 的顺序取文本；

21. 显示：SDK `system/init` 和模型工具列表使用 `ToolLoad`。CLI 普通模式、进度行、紧凑分组以及恢复后的滚动记录显示 `ToolLoad(Read, Grep)`。长列表截断且保留右括号。64 列的紧凑模式保留 `ToolLoad(…)`，展开和折叠两种状态均可验证。回退活动行显示带名称的调用标签。浏览器工作明细和轨迹使用相同名称格式。

22. 真实终端另用本地 mock 准备约 71% 历史，打开 `/config` 面板修改阈值，核对默认与自定义提醒、首次请求工具 schema 和同回合压缩（见“模型请求压缩”）。

provider mock 直接驱动公开 executor，覆盖 Anthropic、Chat Completions、Responses：
首请求不带按需工具，ToolLoad 成功后下一 HTTP 请求包含真实 schema 并执行 ListDir；
在途时双关和重新启用更新后续请求、拒绝失效调用。损坏配置阻止下一 HTTP 请求。另在成功加载 `ListDir` 后，第二次 HTTP 响应期间分别切换双关、仅常驻和损坏配置，核对当次执行以及下一请求是否发送、是否携带该定义。
同一逻辑请求的 HTTP 重试固定工具定义，快照与实际请求工具集合一致。
恢复回归另从关闭后重新打开的 SQLite 读取成功的 `ToolLoad` 工具行，传入只有显示文本的历史；
验证首个真实请求恢复工具、当前开关及代理限制仍生效，错误/非助手/其他会话/压缩边界前记录不授予加载资格。
这些 core 结果不能代替终端 `/tools` 同会话联动或 Desktop 原生界面验收。

### H2. web-fetch 子代理

2. 真实模型：在全新数据目录和临时工作区运行 `dcl -p`，给一个公开网址并要求用 `web-fetch` 子代理回答。请求记录中主会话应调用 `Agent`（`subagent_type: "web-fetch"`），子会话调用 `WebFetch`，最终回答带来源网址。
3. ask 模式的真实终端：读取未授权的新域名，审批框应出现在主会话；
4. 在 `/tools` 打开 `WebFetch` 的“启用”，下一次请求主会话应直接带有它；两个开关都关闭时，`web-fetch` 子代理不能读取网页。

### H3. 数据库工具（MySQL / Postgres / SQLite）

2. 手工检查 MySQL 和 PostgreSQL：用一次性本地服务和只读账号执行 `save`、`query`、`list`、`delete`；再测缺少客户端、密码错误和超时。查询输出与进程参数中都不应出现密码。

### H4. SSH 工具

2. 手工检查（单元测试不启动 SSH 服务）：在一次性容器里运行 `sshd`，分别用密码和密钥连接执行带引号、管道和 `exit 3` 的命令；再测密码错误。`ps` 里不应出现密码，终端里的标签应为 `SSH(连接名,命令)`。再用 `stdin_file` 发送一个几 MB 的二进制文件，密码和密钥连接各一次，两端 SHA-256 应一致，标签为 `SSH(连接名,< 本地路径,命令)`。测完用 `ssh-keygen -R` 删除容器的主机记录。Windows 上还要确认密码登录可用。
3. 工具选择：用相同的隔离数据和限轮问题对照新旧 CLI。回环 SSH 只给一个目标保存非默认端口；不点名工具，问系统版本，记录首个 `SSH(list)` 前的调用、shell 登录尝试和答案。另问未保存的目标，检查能结束且不透露其他配置。在没有 `rg` 的远端查文件，核对是否直接用 `grep`。本地项目放入被忽略的大目录，分开统计链式文件搜索和过滤命令输出，后者用 `grep` 不算递归搜索。比较实际请求，确认 SSH 只在加载后出现于工具定义，名称、顺序和参数不变。

### H4c. 远程开发（`dcl --ssh`）

2. 手工检查（需要一台真实的 Linux 主机，用一次性文件夹和隔离的数据目录）：首次连接显示指纹，拒绝后不登录；没有安装 `dcl` 时上传执行程序，进度在同一行显示百分比（窄窗口也不换行），按 Ctrl+C 立即退出，再次连接或中途断开后续传；依次用密钥和密码登录。
4. `/mcp` 中把服务在本机和远程之间切换，用 `ps` 确认进程所在的主机，退出 dcl 后进程结束。远程的进程参数里不应出现 MCP 环境变量的值。
5. `/diff`、`@` 补全和 `!命令` 显示远程的内容；权限确认显示远程路径，拒绝后远程没有变化。
8. `/new`（`/clear`）的提示显示新会话在哪里执行：远程项目显示 `Runs on the remote host: 主机:目录`，本机项目显示 `Runs on this computer: 目录`。`/resume` 到另一个项目后再 `/new`，应显示恢复后的项目。

源码标识（`crates/cli/build.rs`，debug 构建只显示提交号和 `debug`，不检查未提交的修改，`--ssh` 仍按文件内容比较；以下适用于 release 构建）：

1. 干净的提交上构建：`dcl --version` 显示提交号。改动 `crates/` 后重新构建显示 `-dirty`；只改 `docs/` 不影响远程目录名。
2. 用不同的 `CARGO_TARGET_DIR` 把同一提交构建两次：文件 SHA-256 可以不同，但第二个构建连接同一主机时直接使用已有副本，不再复制。
3. 不在 Git 目录里构建（例如 `git archive` 导出）：不显示提交号，仍按文件内容比较。

### H4a. Vault 凭据保管与授权

2. 用隔离的 `--data-dir`、本地模拟模型和随机假凭据。打开 `/vault`，选 `M`，新增 `demo`，用 `Ctrl+A` 追加 `username` 和 `token`，`Ctrl+S` 保存。编辑时同名空值保留，验证取消删除、审计和锁定；重启后用错误和正确主密码解锁。另在 macOS、Windows 和有 Secret Service 的 Linux 用 `K` 验证系统取钥与手动锁定；密钥环不可用时不应降级为明文。
3. 在默认沙箱和进程内 Brush 分别用 `vault://demo/token` 与 `$(dc-vault get demo token)` 给 curl 传参。核对本机模拟端点收到两次正确的值；两种写法换成不存在的字段后都不发请求，不能发送空凭据。前台转后台后，新引用应失败，已启动程序的输出仍应遮罩。普通 Shell 用 `dcl vault run --env-file refs.env -- ...`，核对退出码保留。测试禁用、过期、锁定、权限拒绝不发送；检查终端、模型请求、历史、日志和截断文件没有原值。重定向文件、接收程序主动转发或编码不属于输出遮罩保证。
4. 本地 dsb 仅用 `--arg`，Browser 仅用 `args` 的值。检查敏感标记和回显抑制。回合运行中单独输入 `/vault` 应打开面板，任务继续；`Esc` 或解锁后回到原界面，输出不缺行，待回答的问题仍在；解锁后提示本回合可能仍不能用，下一条直接提交的消息可以使用。验证 `/vault` 带参数、排队输入、共享远控、子 Agent、后台、SDK、MCP 和 ToolScript 不继承前台解锁。关闭面板后普通对话和 MCP 工具仍应可用。
5. 在真实终端用 `↑↓` 选择保护方式，`Enter` 确认；确认 `K` / `M` 快捷键仍可用。主密码和确认框同屏，`Tab`、`↑↓` 切换；太短或不一致时留在表单，重输确认即可。检查新建、确认、解锁三处的光标都从对应标签后开始。逐键输入、粘贴中文、退格、`Ctrl+U` 时，每个输入字符对应一个圆点，光标紧跟圆点，窄屏不越界；`Esc` 取消。`Value` 输入也应跟随光标，切走后非空值及已保存的值都只显示固定 8 个圆点。检查终端原始输出没有测试密码明文。
6. 检查标题、内容、底部操作提示之间各有一行留白。不用快捷键，在空列表按回车新建，选 `Custom`，填完第一组字段，选 `+ Add field` 按回车追加，焦点应到第二组字段名；选 `Save` 回车保存。再次编辑检查两组字段，空白行不可选，`Ctrl+D` 仅移除当前组，取消后原数据仍在。缩小窗口，选中项和光标仍应可见。
7. `A` 新增，方向键选 GitHub，确认预填 `github` 且光标在 `token` 的值上。全空拒绝，只填令牌保存后列表只列 `token`。重新选择相同平台不能覆盖，可另取名。Cloudflare、Google、Gitee 应预填对应字段，值全部遮罩，允许追加自定义字段；取消后不留条目。`dcl vault add cloudflare` 应直接打开同一模板；编辑时只加载已保存字段。
8. 在 `/vault` 选中已有凭据按 `E`，焦点应在 `Name`。`Ctrl+U` 清空后输入已占用的名称，保存应被拒绝，`Esc` 取消后两条记录不变。再改为未占用的名称，不重填字段，`Ctrl+S` 保存。重启后核对新引用保留原值，旧引用失效；`dcl vault update 旧名` 也应能改名。
9. macOS/Linux 本机同一数据目录、同一 dcl 启动两个独立交互终端。A 用 `/vault` 解锁后，在已打开的 B 直接提交本地提示，模拟模型先调用 `dc-vault list demo --json` 再用 `Browser` 的 `description` 和 `args` 引用假凭据；核对脚本、引用可见，原值不进入终端、模型和历史。另开终端应可用；非交互 `dcl vault status` 仍锁定。验证 `dc-vault list demo; true` 的实际查询错误仍失败，`exists` 未命中仍可用于条件分支。
   - B 的 `/vault` 应显示新增、编辑和删除。按 `A`（空列表也可按 `Enter`），输入错误主密码后可重试，`Esc` 回列表。验证成功直接进入平台选择，保存后可连续改名、取消或确认删除，A 仍能使用和编辑凭据。
   - B 关闭再打开面板，查看列表和审计不要求验证，首次按 `Enter`、`E` 或 `D` 需重新验证。验证期间 A 若改名或删除所选凭据，B 应提示重新选择。B 按 `L` 后 A 不得再解析，已验证面板也不能继续写入。

10. macOS/Linux 上用同一用户的交互式 SSH 终端重复第 9 项。重新解锁后退出所有交互终端，再连接并启动 dcl，不打开 `/vault` 也应能在前台执行第 9 项的查询和模拟登录。用 `/vault` 的 `L` 锁定，确认 Agent 退出、旧引用失效，新终端需重新解锁。用隔离数据目录模拟 Agent 异常退出，遗留的定位文件不能恢复密钥；主密码再次解锁应可用。检查进程参数、环境和文件没有主密码、解密密钥或凭据。设置 `DEEPSEEK_CODE_VAULT_SHARE=0` 后启动的终端既不发布也不发现共享；无 TTY、嵌套 dcl 不能共享。系统密钥环模式不得启动 Agent。
11. 在本机隔离模型中验证内置 `dc-vault`：未登录时应先在前台 Brush 实际查 `dc-vault list demo --json`，再用 Browser 引用填写并提交。令本地测试程序只输出随机假令牌，管道接 `dc-vault set demo token --stdin`。核对新增、重复拒绝、锁定拒绝、审计及同一引用再次使用。不要把假值写进模型脚本。
12. 对已绑定 dsb 的测试 HTTPS 页，用 [Browser 固定保存操作](./browser-tool.md#save-a-newly-issued-credential) 保存新假令牌。验收唯一可见只读框或代码块、来源不符、密码框、隐藏或多个匹配、已有字段、篡改密文和未绑定任务；检查 dsb 脚本结果只有密文，模型和终端只收到引用或安全错误，历史和输出缓存没有原值。
13. 用隔离的主密码库，在尚未解锁的新交互终端里由模拟模型前台调用 `dc-vault status --json` 和 `dc-vault list demo --json`。worker 未取得授权时应报 `lock state unknown` 并提示 `/vault`，不得断言终端不在前台或返回条目。解锁后直接提交新提示，应返回 `unlocked` 和字段名；锁定后不得再返回条目。
14. 自动解锁：用隔离的主密码库，在 `/vault` 按 `T`、`Y` 并输入主密码。重启 `dcl` 后 `dc-vault status` 直接为 `unlocked`。开两个终端，一个按 `L` 后另一个立即不能取值，输入主密码后两个都恢复。按 `L` 后退出所有终端再启动，应重新自动解锁。Desktop 窗口直接发送的消息可用 Vault，排队消息不可用。再按 `T`、`Y` 关闭，`vault/auto-unlock.key` 应被删除，两个终端都要求主密码。

### H4b. 任务工具推荐、错误恢复和重试保护

2. 用隔离 `--data-dir` 和本地模拟模型检查 Chat、Responses 和 Anthropic 请求。一次响应调用多个工具，错误码和事实留在各自的结果中；恢复建议只在完整批次末尾出现一次（Responses 为最后一个 `function_call_output` 后的 user，Anthropic 为最后一个 `tool_result` 后的 text）。不把页面文本、命令、凭据或模拟的错误码插入提醒。单次普通错误不加恢复提醒。
3. 让模拟 dsb 返回 `actionStatus: unknown`，只允许自动向同一绑定任务发送一次固定的 `location.origin` 检查，不回传检查结果、页面状态或日志。原失败步骤仍可见；同批后续动作和本轮原脚本重放不得执行。检查成功不代表提交成功，下一批另行只读核验。检查失败时每次拦截都给出固定调用，允许省略 `args` 或传 `{}`，拒绝非空参数、`task_id`、`state:true`，不创建页面。`COMMAND_BUSY` 不当作结果未知。模拟共享服务重启时使用不存在的可执行文件和哨兵，不触碰真实服务。验证连续三个批次全被拦截后不再请求模型。
4. 相同执行操作失败两次后，改 `description` 不能重试，检查磁盘上的执行次数。成功修改源码后允许重新运行原测试命令；请求中的 Browser 未知结果保护不能被文件编辑解除。

### H6. 运行中的输入

手工在真实终端里确认：任务运行时按上键能取回当前这条消息；

### H7. Mode 的工具列表与内置 `bash`、`pi`、`toolscript` 模式

手工在真实终端里确认：`/mode use bash` 后发一条需要读文件的任务，模型用 Bash 完成，请求记录里只有 `Bash` 一个工具定义且系统提示词末尾有 `# Tools in this mode`；`/tools` 在 `pi` 模式下按 `Space` 只改该模式列表；

### H8. ACP 服务（`dcl acp`）

真实模型冒烟：`DEEPSEEK_CODE_DATA_DIR=<临时目录> python3 -u scripts/acp_smoke.py target/debug/dcl <目录> "用Bash工具执行 echo hi" "上一条执行了什么？"`，确认工具调用与结果、第二轮记得上一轮、列表与重启后的回放；加 `ACP_CANCEL=6` 并让模型执行 `sleep 30`，确认几秒内返回 `cancelled`，回放中该工具显示未完成。

### H9. Codex 协议服务（`dcl app-server`）

真实模型冒烟：`DCL_APP_ARGS="--data-dir <临时目录>" python3 -u scripts/app_server_smoke.py target/debug/dcl <目录> "用Write工具创建 hello.txt，内容为 hi；然后用Bash工具执行 cat hello.txt，最后简短回复" "上一轮你创建了哪个文件？一句话回答"`，确认 fileChange 审批、命令条目、流式回复、第二轮记得上一轮，以及重启后 `thread/turns/list` 的条目；加 `APP_APPROVAL=never APP_INTERRUPT=8` 并让模型执行 `sleep 30`，确认几秒内该轮为 `interrupted`、命令条目为 failed。

HAPI 共享 app-server 手工验收（临时项目、本地模拟模型）：

1. 未配置分类器时选择 Auto，应显示一次降级提示。重复同步设置不重复提示。`SSH({"action":"list"})` 默认无需审批；加显式确认或拒绝规则后仍受限。
2. 在 Ask 模式让 Bash 向临时文件追加一次内容。出现审批卡后锁屏或断网超过 300 秒，保持共享服务和回合运行。重连应看到原请求，文件尚未写入；批准只追加一次。
3. 新一轮等待时切换到 Bypass，核对同一子进程生效、原审批卡消失。另起一轮在 Ask 中中断，检查只撤回对应卡片，迟到的批准不写文件，聊天和其他会话仍可用。

### H10. 运行中替换或移除 dcl

1. `thread/start` 或 ACP `session/new` 后将另一份副本 rename 到原路径，首轮必须成功。检查 app-server 新建的 `dcl -p` 使用新文件的 inode。移除且不补回时，新线程和 ACP 的错误要提示 dcl 可能已更新或移除，需要恢复安装并重启宿主；其他已热身的线程仍能继续。ACP 还覆盖文件不可执行和进程提前退出。
2. Bash 等待审批时替换文件，执行 `turn/steer` 并批准。核对模型收到引导，`thread/resume` 包含上一轮回答；改变 `effort` 强制换进程，历史中的原提问、引导、回答与新提问各一次。
3. PTY 首次出现输入框后再替换文件，分别发普通提问和 `/background`。检查 supervisor 和实际执行进程均使用原 inode，回答与任务状态正确，持久化的可执行路径为安装路径，不带 ` (deleted)`，也不是 `/proc` 链接。

macOS 和 Windows 另用隔离安装目录按上述步骤验收：macOS 覆盖原路径，Windows 先将旧 `dcl.exe` 移到旁边再放入新副本。新进程应来自启动时记住的安装路径，不能使用备份路径。移走且不补回时检查重启提示。Linux 专用测试在这些平台上不会运行。

### P. 外部代理（Codex / Claude Code / dcl）

`tools/external_agents.rs` 的会话、线程身份与最终回答契约。自动化使用本机真实 Codex（0.163.0）与本地 Responses mock、隔离的 `CODEX_HOME` 和假密钥：

1. 会话 ID 规范化：`session_id` 接受大写、无连字符、`{…}` 和 `urn:uuid:` 等等价写法，启动前统一为小写带连字符 UUID；argv（`--resume` / `resume <id>`）和之后的一致性比较使用同一个规范值。非法 ID 在启动进程前报错。真实 Codex 的 D1/D2/D3 场景都应只有 2 次请求、两次结果报告同一线程 ID，且不出现 “not the requested session”。
2. 线程冲突：JSONL 中第一个 `thread.started` 的 ID 被保留；再出现语义不同的 ID 时失败并报告两个 ID，同一 UUID 的不同写法可以接受。续接时请求的 ID 出现在最后，也不能覆盖先前的冲突。可恢复的 `error` 事件之后仍正常 `turn.completed` 且退出码为 0，不算失败。
3. 最终消息：优先使用 JSONL 的 `agent_message`；没有时读取 `--output-last-message` 文件。两者都没有的空回答仍然成功，并带 `note: Codex completed without a final message`；文件无法读取时明确报错，不伪造回答。非零退出或缺少 `turn.completed` 仍然是失败，即使文件里有内容。

### Q. 终止信号清理（SIGTERM / SIGHUP）

`crates/cli/src/signals.rs` 在运行时启动后、任何一轮开始前注册 Ctrl-C、SIGTERM、SIGHUP。三种信号都走已有的协作取消：当前回合的 engine 任务被 abort 并等待结束，前台 Bash、hook、外部代理的进程树由 `ProcessTree` 的 Drop 结束；之后进程以非零状态退出，不能是“被信号直接杀死”。三者共用同一个通知通道：等待者在开始等待后收到一次通知，之后的回合仍可再次被打断。Windows 只有 Ctrl-C，但也通过同一通道发布，每次 Ctrl-C 都会唤醒当前等待者。

注册失败（例如某个信号无法安装）时启动直接报错并以非零状态退出，不会带着部分安装继续运行。原因是 Tokio 在丢弃某个 `Signal` 时不会恢复该信号的默认处理；部分安装后只监听 Ctrl-C 可能让 SIGTERM 被静默忽略。自动化用注入的失败验证注册在第一个错误处停止并返回错误，不安装真实 OS 处理器。

1. 前台 Bash：模型调用 Bash 运行 `sh -c 'sleep 30 & wait'`，确认 sleep 子进程存在后给 dcl 发 SIGTERM 或 SIGHUP；dcl 必须非零退出且不是被该信号终止，sleep 及其 shell 全部消失。
2. 外部代理：本地假 `codex`（PATH 前置，`customization.json` 中 `Codex` 启用且常驻）启动 `sleep 30 & wait` 进程组；发 SIGTERM 后 dcl 与假 codex、sleep 都不能残留。该用例只检查它自己观察到的 pid，不使用按名称的全局 kill。
3. 真实 Codex 0.163.0：第二模型复验脚本的 B3（SIGTERM）连续 3 次都必须先观察到 `shell_child_seen`，退出码非零，`shell_child_survivors` 与 `codex_survivors` 为空。B1（超时）与 B2（SIGINT）保持通过。补充脚本 `round09-sighup-real-codex.py`（开发支持目录）用同样结构验证 SIGHUP；它不是原复验脚本的一部分。
4. Ctrl-C 语义不变：运行中仍只取消当前回合；REPL 空闲时仍清空未发送的多行草稿并继续，不会退出。SIGTERM/SIGHUP 在空闲或运行中都应结束提示符并以非零状态退出。
5. 只结束本会话拥有的活动工作：故意的 `run_in_background`/`detach` 后台任务和无关进程不受影响，没有全局 kill。
6. Windows 手工验证（本轮未执行，需在真实控制台完成）：`--print` 模式让模型运行一个前台 `sleep`/`Start-Sleep`，按 Ctrl-C 后回合取消、进程非零退出、子进程消失；在交互 REPL 中运行长工具时按 Ctrl-C 只取消该轮，空闲且有未发送多行草稿时按 Ctrl-C 只丢弃草稿并继续。这两次 Ctrl-C 都必须被观察到，不能只在第一次生效。

自动回归：

同一命令还运行 Linux 生命周期矩阵。启动格在 supervisor 就绪前停住它，经 40×100 原始 PTY 输入 Ctrl+C 或发 SIGTERM，前端退出后才放行 supervisor，探活并检查未提交任务。观察格把事件文件换成 FIFO，在读取阻塞时按真实 Ctrl+C，也覆盖随后到达的 SIGTERM。通知格填满 stderr 管道，验证 monitor 事件已持久认领后再发信号。最终排空格在同一批次阻塞通知、确认任务已取消，再允许文本写入 /dev/full；检查返回的 stdout 错误类型、ENOSPC 和持久日志中的全部原因。每种情况都在 SQLite 写锁空闲及持有至观察进程退出两种条件下运行，从第一次输入计时，取消标记限 950 ms，退出限 5.6 秒。另用完整 REPL 运行一个真实 worker，保持 stderr 管道填满，在 SIGTERM 后验证取消标记、进程退出时间、日志中的终止原因，并在 worker 确认取消后持锁至退出，验证同一 worker 仍能响应 Ping。若在取消前就锁住实际会话分片，另查 supervisor 对两秒内无法持久化完成状态的 worker 的升级取消记录。普通权限提问中的 Ctrl+C 必须只取消当前回合，回到编辑器后可提交下一条提示。

`monitor_term_held` 分别检查附着调用返回的错误和真实退出判定，在 stderr 管道保持写满时记录到取消标记、退出判定和子进程退出的时间。REPL 用例在编辑器提示、supervisor 启动、worker 就绪和模型收到流式请求后才填满 stderr。需要验证协作完成时，看到取消标记后才放行模型响应。

发布阶段的四格使用真实 REPL 和 worker。独占 `state/locks/publication.lock`，确认 worker 正在等待同一把锁，且该代 worker 已有这条提示的持久记录。分别在此时、前台报告 `Session worker IPC timed out` 后、前台文件描述符软限制降为零时发送 SIGTERM。第三格在 500 ms 后恢复限制。三格都将锁持有到前台退出，核对原记录，释放锁并等待同一 worker 响应 Ping，再确认没有已发布任务、活动标记或模型请求。对照格直接放行，前台接入后记录清除，提示完成且仅产生一次流式回合请求。串行运行本节矩阵时加 `--test-threads=1`。

### I. 定时任务

1. 让模型创建每分钟运行的 `CronCreate` 任务：空闲时按时触发，显示 `⏰ Scheduled:` 并得到回答。
2. 输入框有内容或正在运行时不打断，空闲后再触发。
3. 恢复的会话在 `/continue` 或发送新消息前不触发。
4. 同一项目开两个会话时，持久任务只在一个会话触发。
5. `/loop 1m 提示词`、`/loop stop`、`ScheduleWakeup` 可用。

### E. 基础流程

调度器边界：Desktop/服务器的五字段日期规则见 `desktop-regression-tests.md` C；CLI 的 `tools::cron_jobs` 和 `tools::scheduled` 使用独立的 `cron::Schedule`，不能用 CLI 测试代替 `task::cron::tests`。

1. 启动到输入框，发送消息，收到回答。
2. 工具审批：`ask` 模式下出现菜单，允许和拒绝都生效；`Shift+Tab` 能切换模式。
3. `Esc` 中断当前一轮，已有对话保留。
4. `/background` 分离后 `/tasks attach ID` 能接回，`/tasks cancel ID` 能停止。
5. `/resume` 列表、`/rewind`、`/compact`、`/clear` 可用。
6. `--print` 和 `--output-format stream-json` 正常输出（`crates/cli/tests/sessions_misc/sdk.rs` 覆盖 SDK 协议）。
7. Java SDK 的端到端测试通过（修改 SDK 协议时跑，方法见 Java SDK 仓库的 README）。

### M. OpenCode Go 接入

使用 `OPENCODE_API_KEY` 与独立的临时数据目录；不要把密钥写进配置、脚本或记录，测试完删除临时目录。

OpenCode Go 用四种协议提供模型，模型地址和协议都来自内置目录的 `opencode-go` 条目：`chat-completions` 对应 `openai-completions`，`responses` 对应 `openai-responses`，`messages` 对应 `anthropic-messages`，`generate-content` 对应 `google-generative-ai`。预设供应商的 `baseUrl` 留空，运行时按模型自己的 `baseUrl` 取地址。

1. 目录同步：`node scripts/sync-opencode-catalog.mjs go` 只改 `opencode-go`，`zen` 只改 `opencode`（OpenCode Zen，地址都在 `https://opencode.ai/inference/...` 且不含 `/go/`）。确认条目包含 `deepseek-v4.1-flash`、`gpt-6-luna`、`claude-haiku-5-5`、`gemini-4-argon`，且 `baseUrl` 是 `https://opencode.ai/inference/go/...`。重新运行 `scripts/import-provider-catalog.mjs` 会覆盖这个条目，之后必须再跑同步脚本。
2. 首次启动第 1、2 项是 `OpenCode Go (recommended)` 和 `OpenCode Zen`，不再有单独的 `OpenCode`。选择 `OpenCode Go`：输入密钥后列出目录里的全部模型（带协议，数量随上游目录变化），用方向键或输入关键字选择一个；随后显示 `Checking the connection with <所选模型>…`，成功时显示 `Connected. OpenCode Go is saved as the default provider.`。`/model` 里应能看到全部模型，四种协议的模型都在。
3. 真实对话：按 chat、responses、messages、Gemini 四种协议各问一句 `say hi`，都要有回答。可用 `deepseek-v4.1-flash`、`grok-4.7`、`minimax-m3`、`gemini-4-argon`。`gpt-6-luna`、`gpt-5.6-luna` 和 `claude-haiku-5-5` 在部分网络或地区会被上游拒绝（`unsupported_country_region_territory` 或 `Endpoint is unavailable`），这属于上游可用性，不是本地协议错误；先用上面可用的模型确认链路。
5. 错误地址：`/provider add` 输入 `https://example.com/v1` 这类返回网页的地址，应看到 `The endpoint answered 404 Not Found with a web page, not an API response; check that the Base URL is the API base (it usually ends in /v1).` 和 `Check the Base URL and key, or /cancel and run /provider add again.`；保存后连接测试失败仍保留供应商，并提示 `... is saved; fix it with /provider edit ...`。
6. 上游按地区拒绝模型：`/provider add` 列出模型后直接回车用第 1 项（`beam-free`），连接测试应显示 `service reported an error: model unavailable in this region (regionerror)`，再补一行 `beam-free is not available in this region; pick another model with /provider edit ...`，而不是 `no recognized error classification`。用 `/provider edit` 换成 `deepseek-v4.1-flash` 应显示 `Connected with deepseek-v4.1-flash.`。
7. `/provider add opencode-go` 直接进入预设流程，不经过通用向导；同样先列出全部模型，选择后只测试所选模型。
8. 会话头：只有 OpenCode 的请求带 `x-opencode-session`（内置 `opencode`、`opencode-go` 或 Base URL 主机是 `opencode.ai`），值是会话 ID；连接测试等会话外请求回退为请求 ID，保证这个头始终存在。缺少这个头时上游返回 `400 MissingSessionID`，可作为反向验证。其他供应商不再收到 `x-session-id`、`session-id`、`thread-id`，用本地 mock 端点核对实际请求头。

真实终端步骤仍要按第 2 到第 7 条执行。

### N. 模型列表刷新

`/provider` → 已连接的提供商 → `Ctrl+A`：让本地 `/v1/models` 返回两个已启用模型、一个已停用模型和一个新模型，另存一个接口未返回的手工模型。`Ctrl+S` 保存后重新拉取应反映增删，保留项的自定义预算和输入类型、手工模型、未勾选的停用模型均不变。

`/provider` 模型预算：用隔离配置手动添加未指定窗口的 `gpt-6.3-astra`，确认显示 `context budget 258.0K`。筛选并选中该行，按 `Ctrl+E`，输入 `0` 应拒绝保存，`Esc` 应保留原值、筛选和选中行。再次编辑，输入正整数并回车，确认当前会话和重启后都使用新值，其他模型和 `max output` 不变。清空后保存应移除显式窗口。

`provider_panel.rs` 第三方目录手动检查：在隔离数据目录的 `cache/models-dev/catalog-v1.json` 放入 24 小时内的目录（至少 17 家非预设、未连接的提供商），用 `drive_dcl.py --mock-provider` 打开 `/provider`。

`/model refresh` 刷新当前提供商的模型列表，`/provider refresh [ID]` 刷新指定提供商（省略 ID 时刷新当前提供商）。刷新以上游返回的模型 ID 为准：新增上游新出现的模型，移除上游不再返回的模型（包括手工添加的）。同一 ID 保留本地名称、启用状态、上下文窗口和协议等设置；新模型使用现有模板并默认启用。

端点能访问但没有模型列表（例如 404）时，仍进入手动填写模型的界面。手动检查：在 `/provider` 选添加，填一个错误密钥回车，应停在 key 行并显示 401；

`model_listing` 的本地 HTTP fixture 分协议覆盖：OpenAI、Anthropic、Gemini 的认证；Anthropic 与 Gemini 的多页遍历和游标循环；OpenAI 兼容接口单页返回，以及它声明分页时安全拒绝；非法条目、错误类型的 `has_more`/`nextPageToken`、空列表、失败分页、非 JSON、200 错误对象、重复或缺失游标、超时。错误与游标都不回显凭据或令牌：Key 的原样、URL 编码（大小写十六进制、逐字符混合编码）、Base64/URL-safe Base64 形式都会被替换为 `[redacted]`，Base URL 路径中出现的 Key 同样会被隐去。

真实终端验收（使用隔离数据目录和本地 mock 端点）：

1. 保存一个提供商，启动 dcl 后执行 `/model refresh`：输出新增、移除和保留的数量以及各自的模型 ID，使用普通文本列表。随后直接执行 `/model`，无需重启即可看到新增模型。
2. 让当前模型从上游列表消失后再次刷新：保存前出现替代模型选择；用方向键选择并按 `Enter` 确认后，当前会话切换过去，对话历史保留，`/model` 显示新列表。
3. 在同一场景按 `Esc`，或在文本选择模式下直接回车（没有选择列表时）：整次刷新取消，`config.json` 字节不变，当前模型和默认模型都不变。有选择列表时 `Enter` 是确认，不是取消。
4. 用 `/provider refresh <另一个 ID>` 刷新非当前提供商：模型列表更新，当前会话的提供商和模型不变。
5. 重启 dcl：刷新后的模型列表仍然存在；被移除的模型不再出现在 `/model`。
6. 对没有 Base URL 的多协议提供商、未保存的临时提供商、未知 ID 和多余参数分别执行刷新：都应给出明确错误，配置不变。
7. 断开 mock 端点、返回空列表、只返回第一页后让下一页失败、上游返回缺模型 ID 或错误类型的分页字段、整次查询超过 20 秒总预算：都应报告失败，`config.json` 不变，错误信息不包含 API Key。查询进行中按 `Ctrl+C` 应立即显示 `Refresh cancelled; nothing was changed`，同样不写入。
8. 补全：输入 `/model r` 按 `Tab` 得到 `/model refresh `；输入 `/provider r` 按 `Tab` 得到 `/provider refresh `；输入 `/provider refresh ` 按 `Tab` 补出已保存的 provider ID。

OpenAI/Responses 的模型接口通常一次返回全部模型。它们声明还有下一页时，dcl 会拒绝这次刷新并保持配置不变，不会只同步第一页；Anthropic 和 Gemini 会读完所有页。

Windows ConPTY 使用独立数据目录重跑第 1、2、3、5、8 条。当前分支的 Windows 终端验收尚未执行，汇报时必须单独列出，不能用 Linux 结果代替。

### J. 欢迎区与计划模式提示

1. 新会话分别发送普通问题、`/plan <任务>`，以及先 `/plan` 再提问：欢迎区三行保持启动位置，计划模式提示使用 `DeepSeek Code`。
2. 本地模拟接口分别保持流式输出、返回短回答、断开连接：运行中、完成和连接失败后欢迎区不下移，输入框保持底部；第二轮短对话同样检查。
3. 运行中和等待输入时缩放窗口，再切换 `Alt+M` Compact 并返回普通视图：仍可容纳欢迎区时三行保持原位。长输出将欢迎区正常滚出后，最新问题固定栏出现，放大窗口不复活旧欢迎区。
4. 恢复仅含文本回答的会话：最新问题固定栏正常显示，`Ctrl+Home` 能到最早的问题；再检查排队撤回、工具展开和 `Esc` 中断。
5. 在独立数据目录和工作目录中运行 `welcome-plan-acceptance-20261106.mjs`，传入本次构建产物；脚本与真实 ConPTY 文本、原始终端输出及断言结果位于相邻开发支持目录。不得用正在运行的已安装程序替代本次构建产物。

### 输入类型与媒体回放

1. 在 `/provider` 的模型确认页用 Ctrl+O 展开高级设置，切到输入类型。检查未知目录用 `?`，已知但不支持的类型不勾选。用 1–5 多选、6 切换 PDF 纯文字、Ctrl+S 保存，重启后确认，再用 0 恢复自动。刷新目录不能覆盖显式选择。核对 app-server 的 `inputModalities`。
3. 在隔离目录用含图表的 PDF、WAV、带声视频各做 `@文件` 和 Read，再恢复会话追问先前未回答的细节。确认 Codex 有页面图、时间戳、声音；用 `start_seconds`、`end_seconds`、`fps` 重读片段。换纯文本模型后检查原始字节不出现在请求中；移除 PATH 中的 ffmpeg 后重试，确认有安装提示、会话可继续。

5. 用 418 秒、1080p、20 fps 的打字、滚动、鼠标移动录屏，随机插入仅出现 1 帧或 2 帧的 480×270 黑窗；

### K. 模型请求失败的诊断与重试

另以同一故障脚本启动交互终端，确认回答只出现一次、仍能输入 `/exit`。

全部使用本机可控的 HTTP/TCP 故障服务，不使用真实密钥或计费接口。自动化分三层：

- 上述 core `codex_websocket::` 还检查 `permessage-deflate` 默认提议、拒绝扩展后保留普通连接、显式关闭时更换连接、拒绝未提议或重复参数，以及压缩请求的 RSV1、工具定义、续传 ID、Ping/Pong 和压缩回复。跨语言复验用本地 tio-boot 回环，交替启停 `responsesWebSocketCompression`，复用连接预热后分别记录两端进程 CPU 时间和完整帧字节数，不用 `.meta.json` 代替线上帧计数。
- 不得使用真实账号或远端服务。

以下终端步骤需要在真实 ConPTY 中手工执行，使用本次构建的 `dcl.exe`。原有的 `terminal_acceptance.py` 自动化脚本已在 2026-11-10 的开发支持目录清理中随证据删除，步骤本身仍然适用。

1. 首次连接读走请求后直接关闭，第二次正常返回 SSE：请求成功，回答只出现一次，实际请求 2 次。
2. 每次都在发送阶段断开：达到“1 加 HTTP 重试配置”的上限后结束；最终输出、请求快照与任务记录中的尝试次数一致，重试次数等于尝试次数减一。
3. 服务端返回 503 并带 `Retry-After`：退避期间按 `Esc` 中断，取消后不再出现新的请求记录。
4. 服务端保持连接但不返回响应：在等待响应期间按 `Esc`，取消后超过下一次重试时刻仍没有新请求。
5. 已输出部分正文后断开：已显示内容只出现一次，不自动重放，摘要标明已开始输出；已完成的工具不再执行，历史不重复写入。
6. 401 与 400 参数错误：只请求一次，摘要分别显示认证失败与“参数错误”类别；服务端自由描述文字不再出现，已知错误标识（如 `invalid_request_error`）会保留。
7. 脱敏输入：`Cookie` 的每一项、`Authorization` 与 `Proxy-Authorization` 的完整值（含 `Basic` 编码凭据）、URL 查询参数，以及服务端回显的请求正文，都不出现在摘要、日志、事件、请求快照或会话记录中。服务端把用户提问回显到 `error.message` 时同样不出现。
8. 底层错误经过多层包装后仍能显示阶段、类别和次数；三处（最终输出、请求快照、任务记录）的数字一致。
9. 流式响应在收到部分内容后正常结束但缺少完成标记：阶段为流式中断、HTTP 状态为已收到的 200、尝试次数为发送层真实值。OpenAI、Anthropic 与内置 Chat Completions 都要报告真实次数与状态；Responses、Anthropic（内置）等其它内置协议仍按发送层单独重试，正文读取不再计入预算，次数与状态保持 `unknown`，不能用推测值替代。
10. 内置 OpenCode Go 的 Chat Completions 先返回 503，再返回 200 且只有响应头、正文停住，最后成功：共 3 次 POST，同一请求 ID 与重试计数 0/1/2，保留 OpenCode 会话头，两次重连都等待，正文只出现一次；若每次都在内容前结束且只有空握手，则 8 次 POST、7 次等待后报告 HTTP 200、尝试 8、重试 7、`content_started=false`，退避期间取消只发送 1 次。只有思考、未完成工具调用、被截断的原始 SSE 帧、未知数据或显式提供方错误都只发送 1 次。
11. 内置 Chat Completions 的原始数据边界以“原始帧”而不是归一化结果判定：未完成的原始 SSE 帧、单独的 `[DONE]`、以及只含未知类型的非空 `content` 数组，在正文被中断（chunked 未结束）或一直保持到注入的客户端超时后，都只发送 1 次 POST；第 2 个 POST 即使有成功回复也不会发出，不出现重连等待、替换正文或完成标记，失败为流阶段、HTTP 200、尝试 1、重试 0；超时用例的类别为 transient 且原因包含超时。干净 EOF 的半帧仍只发送 1 次，正常完整流仍只发送 1 次并成功。`max_retries=1` 时先 503、再 200 只有角色握手的干净 EOF、第 3 个请求有待发的成功回复：共 2 次 POST、1 次等待，最终为流阶段失败、HTTP 200、尝试 2、重试 1。
12. 内置 Chat Completions 的提供方 SSE 错误即使在 `error.message` 里回显请求内容，也只发送 1 次并退出 1；最终输出、`request_attempt/stream_failed` 事件、磁盘上的尝试日志与 SQLite 请求快照都只保留固定词表（如 `invalid_request_error`）与安全原因，回显标记不出现，失败为流阶段、HTTP 200、尝试 1。
13. 独立内置 Chat 传输在未初始化进程中使用损坏的 `config/orchestration.toml`：返回配置错误且在打开任何请求之前结束，本地服务收到 0 次 POST；同时核对正常配置下共享预算仍按 `max_retries` 生效。
14. 流式模型请求按“每次读取的空闲超时”计时，没有整段总超时。`[http].request_timeout_secs` 设为 1 秒时，内置 OpenCode Chat、直连 OpenAI、直连 Anthropic 与内置 Responses 都能在约 3 秒内持续收到字节后正常完成：各 1 次 POST、退出 0、输出完整；该值必须为正，0 在建立请求前就报配置错误且不产生 POST。缓冲式请求（非流式 `send_message` 与 Google 令牌交换）仍使用 300 秒总超时：缓慢输出但总时长超过期限的 JSON 正文仍以超时失败，只发送 1 次且请求体不含 `stream:true`。
15. 内容后停止发送：1 次 POST、退出 1、已输出的部分正文保留一次、失败为流阶段；即使还有重试预算也不重放。已刷新 HTTP 200 响应头但正文 0 字节：内置 Chat 与直连 OpenAI/Anthropic 在预算内重连（两次 POST 的第二次成功），内置 Responses 仍按发送层策略只发送 1 次。共享层可观测时报告 `http=200`、尝试 1，其余内置协议保持 `unknown`；退避取消以尝试日志中的 `retry_wait` 为起点写后台任务取消文件，之后不再产生新的 POST。
16. 内置 Chat 的三类原始边界（未完成的原始 SSE 帧、单独的 `[DONE]`、只含未知类型的非空 `content` 数组）在空闲超时生效后仍各只发送 1 次，尝试日志中没有重连等待，细节为流阶段、HTTP 200、尝试 1、重试 0。
17. 单次 `--print --output-format stream-json`（纯文本输入）在收到部分正文后停止发送：1 次 POST、退出 1，结果带 `stream_error`，部分正文只保留一次，持久化恰好一个 failed 回合和一条 `request_turn_end`。随后用 `--resume <同一会话>` 对成功回复再运行一次：原 failed 行保持不变，新回合 completed，两次调用共用同一存储会话，第二次退出 0 且只新增 1 次 POST。
19. 内容后超时的一次可选重放（第 14 轮，`[http].post_content_timeout_recovery`，默认 `false`）。开启时只对内置与直连 Chat Completions 生效，整个回合最多一次，且只重放“尚未提交的当前模型步骤”：
    - 关闭（省略该键或显式写 `false`）：文本/思考仍实时输出；正文在内容后超时只发送 1 次 POST、没有重放提示，最终结果 `is_error=true`、`stop_reason=stream_error`、部分正文只保留一次，未完成的工具调用不执行、不落行，回合为 failed、退出 1。
    - 开启：失败的那一步丢弃本步暂存的文本、思考与未完成工具参数，快照带 `abandonedForRecovery=true` 并保留诊断用的部分块；随后通过既有 `request_attempt` 通道发出且仅发出 1 条 `outcome=post_content_retry` 提示（含被放弃的 request ID、真实尝试次数与脱敏失败），等待既有的、可取消的退避后只发 1 次替换 POST。替换请求沿用同一会话、同一回合、同一模型步骤号，`replacesRequestId` 链接两张快照；`MessageStart` 仍只有一次，被放弃的那条不产生终止结果。替换成功后该步骤正常提交文本并继续工具调用与持久化；成功回合的最终状态为 completed，且不挂被放弃尝试的失败。
    - 只有 `class=transient`、`is_stream_body_timeout()` 为真、当前响应已观察到内容、`terminal_marker_observed() != Some(true)`、请求快照未记录 `[DONE]`/任意 choice 的 `finish_reason`/提供方 SSE 错误、消费端仍在，且首段真实尝试次数小于 `AttemptBudget::configured().max()` 时才重放。替换本身只有一个 POST（响应头停顿、重定向都不额外发）。替换再次失败、后续步骤超时或预算已用尽都不再重放，只提交最后一次尝试的暂存输出并走原有失败路径。
    - 开启期间该步骤的文本/思考在步骤完成时才出现（实时增量暂时缺失）；取消发生在提示之后、替换之前时不发替换 POST，发生在替换正文打开期间时不再读取、也不再发 POST，未提交的暂存输出被丢弃。
    - 第 14 轮修复（第 15 轮验证）：直连 Chat 的两种提供方错误形态（嵌套 `error` 与顶层 `{"type":"error"}`）都在正文随后真的空闲超时时否决重放；文本/思考/工具增量出现在非首个 choice 时同样算作已产生内容并允许重放（仅角色或空增量仍走 A 的内容前重试，且请求 ID 不变）。关闭（省略或显式 `false`）时快照键集与 `stop_reason` 与第 13 轮对照完全一致：`message_trajectory.requests_json` 的 41 个键（第二个模型步骤多 `responseModel`），既没有 `replacesRequestId` 也没有 `abandonedForRecovery`，结果 `stop_reason` 为第一步的 `stop`、正文为 `Before \n\nAfter`。消费端关闭会在退避、替换开打与替换读取三个阶段立即返回 `interrupted`，不再等待计时器或空闲超时。
20. 进程级流式连接复用（`[http].pool_idle_timeout_secs`，默认 `300` 秒）：
    - 所有生产流式模型请求共享 `model_http` 中的三个进程级连接池（`Redirect::Default`、`Redirect::None`、`single_post`），每池每 host 最多保留 32 条空闲连接；不再按请求新建流式客户端。
    - 同一回环 keep-alive 服务器上连续两次流式 POST 只触发 1 次 TCP `accept`；4 个并发请求结束后再发顺序请求复用已有空闲连接、不新增 `accept`。
    - `Redirect::Default` 与 `Redirect::None` 保持隔离，`single_post` 既不跟随重定向也不触发内部重试；`pool_idle_timeout_secs = 0` 在发起任何请求前报配置错误且产生 0 次连接。
    - 手工/本机 mock 验证：默认配置下同一服务地址跨轮次连续发送两条消息只建立 1 条连接；`pool_idle_timeout_secs = 1` 等待超过 1 秒后触发新 `accept`；取消正在输出的流后，下一条消息不复用被取消的连接。

同一目录的 `desktop/fixture.py` 配合真实 Desktop 窗口核对错误卡片上的阶段、次数与脱敏结果。

### K2. TLS BadRecordMac

使用本地 TLS 服务器，不使用真实密钥或调用真实提供商。

- TLS mock 在真实 TLS 1.2/1.3 握手并读取 HTTP 请求后发出加密 BadRecordMac 告警；核对错误链与分类。首次失败后成功时恰有两条不同 TLS 连接、相同 request ID；预算三次耗尽时 `stage=send; class=transient; attempts=3; retries=2`。
- 已输出正文后 BadRecordMac 不重放，正文只出现一次，`http=200`、`attempts=1`。类型测试覆盖嵌套 IO，并拒绝只含相同文字的普通 IO 错误。

上述共享发送层自动化不能替代真实提供商、Windows ConPTY 或 Desktop WebView 验收。Desktop 仍按 D2 核对实际卡片与快照。

### L. 超长历史的摘要分段、每段恢复与分层合并

全部使用本地模拟接口和临时数据库，不发真实请求。

- `native_compaction::native_retry_`：首次在 120 秒内断开且未收到 HTTP 状态码时，换连接重试一次。一次断开后成功只保存原生结果，两次断开后改用文字摘要。核对两条记录的请求 ID 相同、尝试编号为 1 和 2，用量不重复。收到 503 或等到 600 秒超时都只发一次原生请求。
- 手动 `/compact` 时核对实际发送的预算、唯一边界和续接内容。
- 续接包含长 TaskGet 的历史，先发两次主请求，再手动 `/compact`，核对三次请求中同一工具的预览完全一致且数据库原文未变。
- 手动压缩不得重新展开已清理的工具结果；
- 真实服务端的命中率需用已启用记录的代理另行测量。
- 覆盖无头、独立子命令、SDK 与终端手动压缩、阈值、超限重试、SDK 与终端 worker 回合中压缩（终端用例在 Linux PTY 运行）。

5. OpenAI 的 `length` 与 Anthropic 的 `max_tokens` 都按结构化结束原因识别，不依赖错误文字；其他结束原因仍按普通失败处理，不进入拆分，且不新增请求。正常结束但正文为空或超过 32,000 个字符同样是结构化结果，不当作输出上限，也不会保存或替换上下文。
6. 有主回合前缀时，只要模型安全窗口能容纳完整请求并预留输出预算，就先用完整历史生成摘要。没有可复用的主请求、完整请求装不下或需要分段恢复时，沿用以下分段规则。分段与合并请求的完整输入（系统指令、阶段提示词和历史）不超过 64,000 tokens，即使模型窗口能装下整段历史也先分段。该上限覆盖恢复合并：两份子摘要拼起来超过 64K 时，即使 1M 窗口仍装得下，也拒绝发送并只让该分段失败。约 85 万 tokens 的合成历史产生 14 个左右的分段，每个请求都在上限内，随后经 3 次分层合并得到最终摘要。
7. 预算与篇幅目标分离：分段与合并始终约为 2048 tokens，最终摘要始终约为 4096 tokens；输出预算为 32768/32000/128000 时也不放大目标。截断后不再提高预算，直接按同一预算拆分。模型上限为 4096 时目标随预算缩小，拆成两段后合并，内容顺序、中文、emoji 与超长工具结果完整。
8. 每个初始分段有独立恢复额度（通常 8 次），成功分段的剩余额度转入合并池；合并池初始 16 次，每个中间合并或最终摘要节点最多使用 8 次。某段额度、拆分深度或输入预算耗尽时，错误列出失败分段的数量与索引、该段拟请求与最后实际发送的预算、已用次数与原因；其中因“无法发出下一个请求”而结束的恢复，还会保留触发它的那次响应（分段、结束原因、字符数与字符上限、实际预算、已报告或未知用量），不会退化成只说明额度用尽。其它分段继续完成并写入缓存，`/history` 中的原始记录不变，缓存中没有截断文本。
9. 合并按时间顺序分层，每组最多 8 份摘要且不超过单次输入上限；单剩余项直接进入下一层；摘要数量无法减少、或连两份摘要都放不进合并输入预算时明确失败，不发送超限请求、不循环。
10. 恢复过程中关闭并重新打开数据库与引擎后重试，或中途取消后重试，已完成的分段与子摘要都直接复用；恢复期间历史发生变化时拒绝提交，原有记录与新增记录都保留。
11. 手动 `/compact` 与自动压缩显示同一套逐段进度。阈值触发时显示 `● Auto-compacting conversation`。完成块按历史记录条数计数（包含已有压缩边界，一条助手记录可含多个工具结果），不是聊天轮数；上下文估算带 `~`。摘要或原生加密压缩说明后有一条结束横线，期间到达的后台通知在横线后按到达顺序显示。
12. 真实 ConPTY：相邻开发支持目录的 `compaction-recovery-20261107/compaction_truncation_acceptance.py` 用隔离数据目录和本地模拟接口。每次运行写入独立目录（`--out`，或 `runs/<时间>-<随机>`），目录内保存 `run.json`（二进制路径、SHA256、运行时源码 revision 与是否有未提交改动、相关源码与验收脚本的 SHA256、场景参数、起止时间）和 `results.json`；非空目录直接拒绝，不会覆盖旧证据。运行时 revision 只说明当前检出，不能当作二进制的构建来源。每个场景声明必须产生的检查项；缺少必需项、任一项为假或场景报错都判为失败，重启未就绪与取消被忽略都不能跳过。场景：
    - `auto`、`manual`（窗口 14,000）：超大历史、两段摘要、首段截断。断言原始分段恰为 2、恢复子段恰为 2、合并在子段之后，核对终端 `fragment 1/2` 与 `fragment 2/2`；自动场景还检查 `Auto-compacting conversation`、压缩后原请求继续且只执行一次并携带摘要。完成时，TUI 先显示 `●`、消息数、耗时和原始记录仍在 `/history` 的提示，下一行 `⎿` 给出摘要导出路径，再显示 `Conversation compacted` 分隔行和摘要。没有导出文件时使用 `/history`；原生加密压缩只显示可读说明，不展示密文。
    - `large`、`large-manual`（窗口 100,000）：历史约 86k tokens，整段能放进 90% 安全线但超过 64K 单次上限，因此仍拆成两段；摘要请求使用配置的输出上限，截断请求按同一预算拆分出的子段正常完成。断言所有摘要请求不超过 64K、至少两次截断被恢复且后续请求预算不变、进度可见；自动场景还验证原请求只继续一次并携带摘要。
    - `empty-auto`（窗口 100,000）与 `empty-retry-manual`（窗口 14,000）：首段在同预算下返回空正文，随后在同一预算原样重试成功。断言两次请求预算相同、请求体完全相同、该分段之后的所有请求都重复同一输入（没有拆分）；自动场景还要求原请求只继续一次并携带摘要。
    - `oversized-retry-manual`（窗口 14,000）：首段截断、随后返回 32,001 字符。断言不再提高预算，后续拆分请求使用同一配置预算、两个拆分输入与第一个请求不同，压缩完成并替换历史。
    - `empty-manual`、`blank-manual`（窗口 14,000）：普通入口直接返回空正文或纯空白正文，断言第二次请求与第一次同预算、同请求体，成功后替换历史，`/compact` 显示完成提示。
    - `oversized-manual`（窗口 14,000）与 `oversized-auto`（窗口 100,000）：32,001 字符正文。断言没有原样重试、输出预算不变、后续请求是更小的拆分输入，压缩完成并替换历史；自动场景还要求原请求只继续一次。
    - `invalid-restart-manual`（窗口 14,000）：首个分段的请求体带唯一标记，模拟持续返回 32,001 字符；另一个分段正常完成。断言失败信息同时包含 32,000 字符上限与历史保留、历史不变、缓存中没有超长文本；用 `--continue` 重启后再次 `/compact`，必须就绪、确实发出请求、只请求带标记的分段、已完成的其它分段直接复用，并且再次失败、历史不变。
    - `cancel-auto`（窗口 14,000）：自动压缩的首个分段请求一直不返回，在等待期间按 `Esc`。断言请求确实处于挂起、释放原响应后既没有新请求也没有提交、原有历史作为前缀保持不变、缓存中没有无效正文。
    - `cancel-manual`、`cancel-empty-manual`、`cancel-invalid-manual`（窗口 14,000）：同样的挂起分别发生在手动 `/compact` 的首个分段、空正文的同预算重试、以及最后一个分段的拆分恢复。断言 `Esc` 经现有输入读取器取消这次手动压缩，界面显示 `Compaction interrupted before it was saved`，释放迟到响应后没有新请求或提交，已有有效缓存仍在。
    - 四个取消场景随后都用唯一标记发出一次新的普通请求，必须收到与该标记匹配的最终回复、数据库保存该回复、输入恢复后才视为通过；仅“服务器收到请求”不通过。
    - `export-manual`（窗口 14,000，后置钩子延迟 4 秒）：手动压缩成功后读回 `compactions/<会话 ID>/` 下的 Markdown 文件，按固定格式解析会话 ID、带时区时间、消息数和正文，与配置的窗口、独立的活跃消息数、已提交摘要逐项相等比较；正文多一段、少一段、消息数、会话 ID 或缺时区都不通过。显示耗时必须覆盖实际等待（含后置钩子），允许调度误差。`status-manual` 还在压缩后立即 `/status` 检查 `estimated after compact`、解析出的窗口数值等于配置值、`Compactions: 1`，再用受控用量发出一次新请求检查切回 `last request`，最后重启确认次数与实测用量都保留。
    - `post-commit-manual`（窗口 14,000，后置钩子延迟 8 秒）：等边界和摘要文件都出现后再按 `Esc`。断言界面显示新的 `Conversation compacted` 块、`Stopped the remaining post-compaction steps` 和提交后真实等待的耗时（与实际区间一致），不出现 `before it was saved`；边界只增加一条、文件只有一个、次数只加一，路径仍可见。随后的唯一标记请求复用提交前取消场景的完整判定：匹配回复可见、写入数据库、输入恢复，缺一不算通过。
    - `cancel-ctrl-c-manual`（窗口 14,000）：与 `cancel-manual` 相同的挂起，用 `Ctrl+C` 而不是 `Esc` 取消，其余判定相同。
    - `cancel-merge-manual`（窗口 14,000）：分段正常完成、挂起合并请求时按 `Esc`。断言合并阶段同样被取消，释放迟到响应后没有新请求或提交，已有分段摘要仍然有效。
    - `export-auto`（窗口 14,000）：自动压缩完成后读回摘要文件，断言自动入口同样显示耗时与路径、文件元数据与正文正确。
    - `export-failed-manual`（窗口 14,000）：把导出目录占位成普通文件，使导出必然失败。断压缩照常提交、`Summary export failed` 可见、没有摘要文件、次数只加一，随后唯一标记的普通请求完成并被保存。
    - 计时口径：脚本用独立 PreCompact 标记观察钩子开始，以本次命令之后的完成提示为终点，使用单调时钟；明确记录这是不含更早规划的阶段区间。输入等待单独记录，首个摘要 HTTP 请求和压缩后的主请求都不能充当操作起点。8 秒前/后置钩子另有独立下限检查，故意漏算该阶段的时长必须失败。延迟 Enter 的受控探针要求启动等待被单独记录且耗时判定通过。
    `safe_budget_respected` 使用与引擎相同口径的完整请求体估算（含系统指令、按消息分组向上取整），只检查摘要路径的请求。所有场景的日志记录每个请求实际收到的注入类型与请求体哈希，不根据预算猜测。`compaction-review2-20261108/harness_negative_probe.py` 与 `harness_negative_probe2.py` 用受控假对象回放“重启未就绪”“忽略 Escape”“缺少必需检查”“存在假检查”“没有必需项”和“场景报错”，要求判定器一律返回非零；它们不替代真实重启或真实复用的场景。`compaction-review3-20261108/negative_probe_post_cancel.py` 让后续请求到达服务器但永不返回，要求汇总器因缺少完整回复、持久化与输入恢复而失败，同时证明请求确实已到达。`compaction-review4-20261108/harness_semantic_probe2.py` 把错误窗口、错误消息数、错误会话 ID、缺时区、额外正文、缺正文、错误耗时和丢失空格的路径逐个注入同一组检查函数，要求全部被拒绝，并用正确样本确认仍然通过。

13. 完成通知回归：在 100 列和 20 列 PTY 上执行 `/compact`；分隔行恰好一行并占满宽度，长路径第一行带缩进及路径正文。恢复、Ctrl+O 与交互 `/history` 都显示同一块，旧边界省略未知值；JSON 历史仍返回原始数据。摘要中的 ANSI、OSC 等控制序列不应出现在终端，导出正文保持原样。
14. 用本地 Responses 网关分别返回已知用量和无用量的加密窗口，核对输入与保留窗口的计数；不能把占位说明计为摘要。SDK 与附着 worker 各跑一次中途 Read 触发的压缩，检查唯一完成事件、同一边界的重置和下一主请求估算。换模型重压缩和两种持久压力压缩每个已提交边界也各有一次完成通知。

### N. 技能目录发现与优先级

模型可见的技能列表、`Skill` 工具和斜杠列表共用 `skills::discovery::discover(data_dir, workspace)`。阅读顺序（后者覆盖前者）是：内置工作流（`bundled.rs`）、`<数据目录>/skills/bundled`、`<数据目录>/skills`、`<工作区>/.claude`、`<工作区>/.agents`。同一名称只列一次；项目覆盖数据目录，项目内 `.agents` 覆盖 `.claude`。`CLAUDE_CONFIG_DIR`、`~/.claude` 和 `~/.claude/skills` 不再读取，个人技能应放在数据目录。`<数据目录>/skills/bundled` 和 `mcp` 仍会列出（斜杠列表原本就显示它们），但不会覆盖已发现的内置或项目同名技能；`<数据目录>/skills/<名称>` 的直接用户技能仍按“项目覆盖用户、用户覆盖内置”处理。发现过程只读，不创建 `<数据目录>/skills`，不跟随符号链接。

数据目录技能的名称沿用 round 01 之前的斜杠命令规则：取 frontmatter `name`（缺省时为技能所在目录名）转小写、空白折叠为 `-`，其他标点保留。因此 `My Skill` 仍是 `/my-skill`，`R&D (team)'s check` 仍是 `/r&d-(team)'s-check`；多层集合也只使用技能自身名称，不加集合前缀。两个数据目录技能归一化后同名时，两者都改用按 `SKILL.md` 路径计算的稳定 `skill_<hash>`（只有哈希碰撞时才按排序后的路径追加 `-2`、`-3`），不会按文件系统顺序只保留其中一个。`~/.claude`、项目与插件技能的名称规则不变。

2. 真实终端：用独立数据目录，把 `skills/<名称>/SKILL.md` 只放在数据目录，运行 `dcl --data-dir <目录> --print "/<名称> 参数"`。确认斜杠命令展开、`dcl skills list` 显示该技能；再让模型自行调用 `Skill`，确认工具名与斜杠名称一致，返回的说明包含实际数据目录路径，`references/...` 等相对路径可解析。
3. 同名覆盖：在数据目录、工作区 `.claude/skills` 和 `.agents/skills` 放同名技能，确认列表只有一项并按 `.agents` > `.claude` > 数据目录选择；移除高层副本后依次落到下一层。
4. 开关：`enabled: false` 不出现在列表和工具中；`disable-model-invocation: true` 不在模型列表、`Skill` 工具也不能调用，但斜杠命令仍可用；`user-invocable: false` 仍只供模型调用。
5. 容错：在同一目录放一个格式错误的 `SKILL.md` 和一个有效技能，确认有效技能仍可用，无效文件只产生路径诊断（运行日志），不会回显文件内容；`<数据目录>/skills` 不存在时发现过程不创建它。
6. `--data-dir` 与 `DEEPSEEK_CODE_DATA_DIR`：两者选中的非默认数据目录都生效，模型列表和工具使用同一位置，不回退到 `~/.deepseek-code` 或 `~/.claude`。
7. 内置工作流不得被意外覆盖：在 `<数据目录>/skills/bundled` 放与内置同名的技能，确认仍执行内置定义；直接放在 `<数据目录>/skills/<同名>` 的用户技能按既有规则覆盖内置。插件命名空间技能的行为不变。
8. 名称兼容：把 frontmatter `name` 写成 `My Skill` 或含 `(`、`&`、`'` 的名称，确认斜杠命令分别为 `/my-skill`、保留标点的旧名称，模型列表和 `Skill` 工具使用同一个名称，不存在大小写不同的第二个别名。再放两个同名的数据目录技能，确认两者都按 `skill_<hash>` 列出，重复运行结果相同。

11. 用 `/check` 触发宿主展开，然后让模型请求 `{"skills":["check",{"skill":"dep","mode":"recall"}]}`。确认正文只出现一次，依赖独立返回，CLI 标题为 `Skill(check, dep [recall])`。再给召回项加 `args`，确认报错定位 `skills[1].args`，不回显参数且整批没有执行。另测普通请求和不同参数不被错误去重。

### N.1 模式内的技能开关

1. 用独立数据目录启动默认 Code，`/skills` 中用方向键选中 `agent-mail`，空搜索框下按空格关闭（搜索后用 Enter 选择 `off`）。`/skills state agent-mail --mode code` 应显示 `off`、全局 `user`，`config/modes.json` 的 skills 为 `excluded`，只排除这一项。在数据目录新增一个个人技能，重启后确认新技能仍可调用。
2. `/mode` 编辑 Code，Skills 页搜索并勾回 `agent-mail`，Ctrl+S 后应恢复 `all`。用 `/skills state agent-mail user-only --mode code` 验证只允许用户调用；切换到旧 `selected` 模式时原白名单应保留。`dcl skills state agent-mail --mode code` 不切换工作区。
3. 全局执行 `dcl skills state agent-mail off`，即使某个模式白名单已选中，仍应返回 `off`。模式内尝试打开应提示先解除全局关闭，且其他模式和全局配置不变。内置工具指南仍只用全局设置管理。

### N0. 项目 alias

1. 在一个 Git 项目里输入 `/alias`，面板顶部显示项目根目录。`Ctrl+A` 新增，名称填 `pull`，提示词用 `Ctrl+J` 换行，`Enter` 保存。确认文件是数据目录的 `alias/<项目目录名>/pull.md`。
2. 补全菜单和 `/help` 列出 `/pull`，说明以 `[alias]` 开头。从项目子目录启动也能使用，在另一个项目里看不到。
3. 再新增 `install`，输入 `/pull && /install`，模型只收到一条按顺序列出两步的消息。`/pull && /missing` 报错且不发送。不以 alias 开头的消息即使含 `&&` 也原样发送。
4. 面板里 `Enter` 编辑，`Ctrl+D` 删除并要求确认，`Esc` 逐级返回。与内置命令同名时留在表单并显示原因。

6. 两个同名项目并发打开手写目录时只允许一个取得原目录。用 CRLF 编辑 `.workspace` 后重新打开原项目；同名项目仍隔离。在目标路径建一个目录，再尝试改名，核对原文件内容及目录均保留。手写 `help.md`、`new.md` 在面板和文本列表中显示为无效。
7. 将别名目录设为不可读，检查终端启动、命令列表和普通消息。只有打开 `/alias` 时应显示读取错误。
8. 在终端输入 `/a sample.png`，保留草稿。按 Enter 前新增同名别名时，请求应含别名正文和图片；删除别名时，应执行已安装的同名技能，只把文件名作为技能参数。没有同名技能则提示未知命令，不发送请求。

### N1. 运行中会话的 MCP 与技能重载（I54）

按顺序运行（本地 stdio fixture 需要 Node；Worker 使用 loopback 模型端点）：

- Linux stdio 生命周期：每次启动设置独立的 `DEEPSEEK_CODE_MCP_INSTANCE=<worker UUID>:<instance UUID>`。禁用、重启和退出时按同 UID 进程的可读环境标记和已记录的进程树清理，先发 SIGTERM，宽限期后对存活者发 SIGKILL，确认清理后才允许替换。直接配置 `/usr/bin/setsid node … survive-eof` 时，Linux PTY 用例连续十次在禁用确认后检查旧 PID 和标记，再启用并检查是否重叠。Worker 死亡时 supervisor 按该 Worker 的 UUID 清理并回收孤儿。若后代清除标记（例如以空环境 exec）或禁止读取环境，又在被观察前脱离进程树和原进程组，单次禁用可能无法识别它。
- 管理器用例：保留未修改服务的 PID，增删、修改、禁用和重新启用另一服务。待移除服务已有调用时，先让调用正常返回再移除。无效配置不能停止现有进程。
- 同一 Worker 连续提交五轮：增加服务和项目技能，修改同名工具定义及技能正文，切换为按需加载，再禁用两者。核对实际请求中的 `tools`、最新用户消息的差异提醒以及保持不变的第一条用户消息，并检查 Worker 的终端通知事件。
- 手工补充：保持交互终端打开，在同一数据目录的第二个终端用 `dcl mcp add/remove/enable/disable` 改动本地测试服务；也可从会话安装。每次只在下一轮检查变更及简短通知，不需重启会话。用编辑器的原子保存方式修改数据目录技能、项目 `.claude/commands`，切换内置技能状态；核对斜杠列表、实际调用内容及模型可见性。项目 `.mcp.json` 不是独立 CLI 自动执行的服务清单，需先按原流程导入。

### N3. 原生 Rust Computer Use（`cua_js` / `dcl cua mcp`）与 `computer_control`

- Linux X11：下方 `--chrome` 用例核对 `getAXTree` 的焦点、空文本、父索引、feed 位置、URL 去查询与片段、密码隐藏；一次粘贴后用 `waitForAX` 比较稳定节点身份并回读中文和换行。超时、树被裁剪必须拒绝。`tools::cua_repl::skill` 检查用户脚本的路径、摘要和 JSON 数据边界。
- Linux 重启日常 Chrome：在临时 `XDG_CONFIG_HOME` 中启动不带无障碍参数的 Chrome，开两个标签页。`openBrowser({profile:'system',restart:true})` 应正常退出并重新启动它、恢复标签页、返回单独的新窗口，控件可读。再调用一次须拒绝且不关闭任何窗口。
- Linux Chrome 长文本：在 textarea、单行输入框、contenteditable、Quill、ProseMirror、Lexical、CodeMirror 中用 `fill` 填 1000 字中文和多行文本，核对一次 drop、无键盘输入、剪贴板不变、文字一致。拒绝拖放的页面改为逐键输入单行文本，多行文本须报错且不按 Enter。窗口在后面时不抢焦点。地址栏从不使用拖放。
- Linux `insertText`：下方 `--chrome` 用例在 GTK 持有 `KeepMe` 时，先拒绝失焦编辑器，再向蓝窗空白 contenteditable 投递一次中文、emoji 和换行。核对一次 drop、一次 input、无键盘和 paste 事件、独立回读一致、红窗未改动、原剪贴板仍为 `KeepMe`，且不能覆盖已有草稿。焦点不变但同页按钮遮挡时须拒绝；页面改写文字时须报告回读不符，计数仍为一次。GTK 输入框走 `EditableText`，不触发拖放。
- Linux `pasteText`：下方 `--chrome` 隔离夹具需要 GI Atspi 2.0 订阅窗口激活和焦点事件。先验证未聚焦时拒绝、GTK 占用剪贴板时拒绝且原内容不变。没有 `EditableText` 的蓝窗空文本框显式粘贴一次中文和换行，页面计数 `PasteEvents:1:1`，独立 AT-SPI 回读逐字相同，红窗仍为空。再次写入已有草稿必须拒绝。`setValue` 不自动转为粘贴；超时或读回异常时不要重放。

  - AT-SPI：显式 `AT_SPI_BUS_ADDRESS` 不可用时不能换总线，截图仍可用；未设置且会话 D-Bus 断开时，从所选屏幕的 `AT_SPI_BUS` 读到 `Press-Alpha`。双注册表另验：两个 GTK 进程分别只注册在 X11 和会话总线，按 PID 均可读取和点击；在同一 MCP 会话观察后切换私有屏幕总线，旧索引应报过期，按钮不触发。
  - 对照私有总线 `Action.GetName` 与 `findElements('OfflineBlue')` 的动作顺序。拒绝按钮写入和未知动作，不补点；仅蓝窗变为 `ClickedBlue`。普通文本框只写一次 `BlueTest42`：若 Chrome 没有 `EditableText`，`setValue` 须在交付前拒绝；在独立 GTK 用例对 `FixtureTextBeta` 用 `setValue` 清空并聚焦，再用 `insertText` 写入 `BlueTest42中文🌏`。用进程内 `Gtk.Entry.get_text()` 和独立 Chrome `Text.GetText` 核对目标与未改动的同名实例，不使用键盘回退。
  - 键盘：在没有控件树的 `NoAX` 窗口里，一段脚本完成点击、`Ctrl+A`、输入 `Typed 中文, Ok! 试试`、`Shift+Tab` 和回车；`Gtk.Entry.get_text()` 应逐字一致，按钮收到一次点击。结果只含截图路径，不附图片。`Super+L`、`Alt+Tab` 和未知键名在发送前拒绝。
- macOS：Finder 双击可丢弃的测试文件，核对只打开一次；`AXOpen` 返回 `-25205` 时应提示结果不确定并作废索引，先观察，不能自动补点。双栏窗口分别按元素和窗口内坐标滚动，只有目标栏移动。退出后 `listWindows` 返回空列表，不能重启应用。
- macOS 真机：在非零原点的测试窗口双击选词，激活后拖动选中指定文本；按关闭按钮触发应用退出，若 `AXPress` 返回 `-25204`，核对提示先检查结果，不补点、不报缺少坐标，并用 `listWindows` 确认窗口已关闭。
- macOS WebKit：在 DCD 空白会话按 Tab 使输入框失焦，确认 AX 树的 `AXTextArea` 可编辑且没有 `focused`。不先点击，直接用 `cua_js` 的 `setValue` 写中文；回读值应完全一致，发送按钮可用。再在已聚焦时清空草稿，确认发送禁用。不得自动补点、重复写入或发送。
- 丢失点击回执只发一次。
- 只升级 CLI 的真机验收需另行批准，在可回滚测试机核对替换前后 Helper 的 PID、App 二进制摘要、签名要求、两项权限和 `via_helper`，确认没有安装、重签、重启或弹窗。临时 socket 只验证协议和请求序列，不能证明真实授权继承；单改 `--data-dir` 不隔离 App 或 LaunchAgent。
  - 核对命令次序和次数：身份无效、歧义、私钥不可用、旧/新签名损坏、换签、降级、DR 不匹配、plist 无效或目标变化时零停服、零启动。覆盖 ad-hoc 首装与显式迁移、同身份不同内容升级、证书与旧 DR 独立校验、XML 特殊字符及跨数据目录互斥。未授权或锁屏但诊断可信时成功；错误 5 结合实际 PID 和 IPC 判断，不能重复启动候选。
  - 核对未退出的进程阻止切换；启动失败、PID 或协议错误、非 Helper 诊断、取消、两次改名之间中断时恢复 App、plist 和原先加载/运行状态。首次安装失败和崩溃重入不能误删外来文件或接管其他 socket；恢复失败应保留可读的原件备份和事务路径，下次持锁先恢复，不重放请求。
- 稳定签名真机 A/B 升级须另行批准，在可回滚测试账户上用内容不同且同一固定身份签名的两个构建。A 手动授权一次，记录二进制摘要、叶证书及 DR；升级 B 后确认摘要不同、B 满足旧 DR、身份一致。核对两项权限、`via_helper`、PID 和只读 `list_apps`，记录是否再次提示授权，不留应用列表等隐私内容。没有可信证书或真实授权环境则标为未验证，不能用模拟验签代替；正式发布另需可信的预签名 Helper App 和固定发布身份。
  - `cua_helper_cli` 仅用工作区二进制检查帮助和明确拒绝管理的隔离路径（自定义模拟 socket、强制本地、目录错配）。检查 `--output-format json` 非零退出仍只有一份 JSON，未接管默认服务。恢复成功、授权交互和并发分支在 `cua_helper_install` 的 `ensure::` 模拟层验证，不当成真实 CLI 启停。
  - 记录模拟命令和 IPC 顺序、次数：健康和 legacy 连续两次 `ready` 无变更且不创建锁；缺文件、异常签名、参数/进程不符、无 GUI、协议和诊断失败、待恢复事务均拒绝变更。两个独立测试进程竞争同一锁，锁后复查，只加载一次。覆盖未加载、无 PID、延迟就绪、错误 5 成败、挂死及无响应外来 socket、新 PID 核实、取消、锁与命令超时。整个恢复不超过 15 秒，不重复 `bootstrap` 或 `kickstart -k`。
  - `cua_helper_install` 的 `managed_peer_` 用例：让 ping、diagnostics 和模拟 launchd 的 PID 一致，但与原握手连接的内核对端 PID 不同。普通 `status` 仍展示诊断；受管 `ensure` / `setup` 必须非零、`unmanaged`，不另连核验、不请求权限、不启停。请求后由另一测试进程换绑并冒认原 PID，确认也不得重启。核对刷新后不采信冒认的新进程，`install` / `stop` 拒绝冒认的旧目标，激活核验失败恢复旧版。正例使用真实对端 PID，连续两次健康探测只接受两次连接。
  - 仅模拟 `request_permission`：分别缺辅助功能、屏幕录制、两项均缺、已授权和锁屏。检查只请求缺项且同连接确认 PID；`opened=true` 不能当作已授权。`--no-wait`、非交互、拒绝确认、权限已刷新或服务已换 PID 都不重启；明确确认且仍未生效时只重启一次，复验新进程，提示刷新 AX 树及索引，绝不发送输入或 `reset`。
  - 尺寸不符、越界、跨窗口、PID 变化、窗口缩放或最小化均不发点击。macOS Retina 真机另测无 AX 子控件的窗口：`getScreenshot()` 后按完整预览的像素尺寸 `clickScreenshot([x,y], {width,height})`，刷新截图核对实际控件变化。
  - 在隔离 Vault 和测试应用内，用有固定 `AXIdentifier` 且支持写入的 `NSSecureTextField`，按 `dc-vault` 的原生填写步骤执行。应用仅报告假值匹配及写入次数，验证一次写入、未提交、无回读、无剪贴板变更、无截图或原值回显。换窗、换焦点、错误 CDHash、只读控件、网页、自绘输入框和锁屏均不得写入。验证原生写入和远端登录是两个不同的验收项。
- macOS 真机：仅在有权限的测试桌面，核对禁用控件的 AX 树与 `findElements` 均提示禁用；在可丢弃的窗口中查看 `delivered` 后另读 AX 验证状态。Worker 空闲退出后恢复原会话，直接调用 `cua_js`，验证提示新运行环境，不重放旧输入。
- `dcl cua call list_apps` 与 `integrations/codex-node-repl/cua_client.mjs`（连接 `dcl cua mcp`）：验证外部 MCP 与 Codex `node_repl` 调用链路；Linux / macOS 真机 GUI 行为须在对应桌面系统实测，详见 [docs/computer-use.md](computer-use.md)。

### N4. 内置 `brush` 中的 MCP 工具命令（`<server>__<tool>`）

- 真机/实服务手工补充：启用某个 stdio MCP（如 `mobile-mcp`）后，在单次 `Bash`（默认 `brush`）调用中串行组合多个 `<server>__<tool>` 命令（含 `--help`、`--key val`、`--stdin` 和返回图片的命令），核对仅消耗 1 次 tool call、图片既落盘又自动以多模态块回传给模型，且首次 `adb connect` 启动的 `adb` daemon 跨轮存活。

### O. 内置 skill-creator

1. 首次运行 `dcl skills list` 只列出一个内置 skill-creator。过期的 `skills/bundled` 整树替换；另存于 `skills/<名称>` 的用户技能和状态文件应保留。
2. 模型通过 `Skill` 工具调用 skill-creator：返回的说明含 `Base directory for this skill:` 和本次物化的临时目录；目录内有 `SKILL.md`、`scripts/init_skill.py`、`scripts/quick_validate.py`、`license.txt`、`NOTICE.md`、`references/frontmatter.md`，内容与内置字节一致。断网、未预先安装时同样可用。
3. 在真实终端执行 `/skill-creator 创建一个处理 CSV 的技能`：走同一执行路径，命令表只出现一次 `/skill-creator`。
4. 用没有 PyYAML 的 `python3` 运行物化后的 `scripts/init_skill.py demo --path <临时目录>`，再运行 `scripts/quick_validate.py <临时目录>/demo` 必须通过；缺少 name/description、name 含空格或 frontmatter 未闭合时必须返回非零。

### O2. 内置 task-template

2. 内置技能默认关闭。全新数据目录的第一个请求中，`Available skills` 只应包含默认启用的 `skill-creator`（装了 CodeGraph 时再加 `codegraph`），不应包含 `task-template`。先执行 `dcl skills state task-template user`，再用本地模拟接口启动 `dcl`：`Available skills` 应列出一个 `task-template`，描述包含 `Agent`、队友和后台代理。模拟接口发起 `Skill` 调用后，第二个请求的工具结果应包含传入的任务参数和四段说明（问题、具体改动、验证方式、报告），并要求按 `requirement → evidence → unverified` 记录。
3. 在同一数据目录执行上面的启用命令后，在真实终端输入 `/task-template <任务>`，确认本地模拟接口收到展开的任务参数及同一套四段说明。

### O3. 内置技能默认状态与安装速度

2. 用户的显式选择写入 `<数据目录>/skill-states.json`，升级或重新安装 `<数据目录>/skills/bundled` 后保持不变；删除整个 bundled 目录后会重新安装；版本记录匹配时跳过单个文件的修复。
4. 同一组测试在记录暂存目录名后、创建空目录后分别中断，重试应清除暂存目录。在 Linux 上还检查被替换的根目录和嵌套目录的模式与命名访问 ACL、默认 ACL。需要核查刷盘顺序时，对空数据目录的 `dcl skills list` 跟踪 `openat,close,syncfs`，确认首个暂存文件创建前打开的目录描述符一直保留到 `syncfs`。

### 不经模型的 /doctor 子命令

在有一个格式错误 `SKILL.md` 的工作区（例如 `.claude/skills/bad/SKILL.md` 的 frontmatter 不是有效 YAML）启动 `dcl`，并用本地模拟接口记录模型请求数：

1. 输入 `/doctor errors`：输出列出该文件的 `skill definition:` 与 `definition skipped`，末尾说明可以用 `/doctor` 让模型协助；期间不产生新的模型请求。
2. 输入 `/doctor skills`：输出与 `/skills` 的 Stats 选项卡相同（每个技能的上下文开销、7 天 token、使用次数、最近使用），同样不产生模型请求；MCP 状态与开销已移到 `/tools` 的 Mcp 标签。
4. 在工作区放一条有效经验和一份缺少 frontmatter 的 `.md` 文件，分别输入 `/experience-doctor`、`/doctor experience`：两次都显示相同的索引开销、近 7 天读取 token 估算、读取次数和最近读取，以及跳过文件的原因；关闭 Experience 后，新会话的索引开销应为 0，不抹去历史读取。终端中打开只读的 `Experience  [Stats]` 页（`Entry  File  Context  7d tokens  Reads  Last read` 表格，Esc 关闭）；用 `-p` 执行这两组别名则直接打印同样的小写表头文本，不调用模型。宽度 100 列的终端里每行不超出屏幕。`doctor_commands::experience::tests` 覆盖表格、超出索引上限的 `-`、Experience 关闭和统计不完整时不给建议。
5. 输入 `/doctor skills now` 或 `/doctor prompt-audit`：仍交给 `doctor` skill，不应被本地统计命令截获。

### 第十一轮：SDK 回合内引导（mid-turn steering）

stream-json 宿主在一轮进行中发送的普通用户消息不再只等这一轮结束，而是通过 `services/input_queue` 的 Steer 模式在下一个工具边界交给正在运行的回合；REPL 与 Desktop 的既有路径不变。全部使用本地模拟模型与临时数据目录。

- 真实模型（本地不接受真实密钥的步骤不在此列）：用 `--input-format stream-json` 保持 stdin 打开，先发送要求三次 `sleep` 工具调用的消息，8 秒后发送“跳过剩余 sleep”的消息。预期 `queued_input` 事件在第一次工具结果之后出现，第二个模型请求包含该文本，剩余调用可以不再执行。2026-11-10 的基线与本地模拟证据在相邻开发支持目录 `steer-20261110/`。

### 第十二轮：失败回合后的 SDK 继续输入与单次 --print

模型流在“已输出正文后静默”时以流超时失败，但失败回合既不结束仍打开的 SDK 输入，也不改变单次 `--print` 的退出约定。全部使用本机回环 HTTP、假密钥与临时项目/数据目录；空闲超时使用 cwd 中正的 `[http].request_timeout_secs = 1`，不是 300 秒生产值。

  1. 只写第一条普通用户帧，stdin 保持打开；
  2. 服务端在 1 次 POST 中刷新 HTTP 200 并发出一个文本增量，随后不再发送任何字节；
  3. 客户端按空闲超时失败，读到 1 个 `result`（`is_error=true`、`stop_reason=stream_error`）；该回合 1 个终止 `turn_timing`（允许此前 1 个 running 帧）、1 个 `request_turn_end`，按 turn ID 与 SQLite 的 failed 行对齐；
  4. 读到失败 `result` 之后才写第二条普通用户帧，仍使用同一进程和同一会话；
  5. 第二次 POST 返回完整回答，第二个 `result` 成功、`session_id` 不变，SQLite 出现 completed 行，两个回合各 1 个 `result`；
  6. 最后才关闭 stdin；只有此时才出现一次 “One or more SDK turns failed or were interrupted”，进程退出 1。

自动化只覆盖本机回环与 Linux 进程，不代表 Windows/ConPTY、Desktop 运行时或真实提供商。

### 第十三轮：内容后超时的一次可选重放

`[http].post_content_timeout_recovery` 默认 `false`；开启后仅内置与直连 Chat Completions 生效，整个回合最多一次。全部使用本机回环 HTTP、假密钥、临时项目与数据目录，空闲超时用 cwd 中正的 `[http].request_timeout_secs`（1 秒或 5 秒），退避用毫秒级配置。

未覆盖：Desktop 运行时、真实外部提供商、Windows/ConPTY，以及启用期间的实时增量（开启时该步骤的文本与思考在步骤完成时才出现）。

## LSP 和 ToolScript 宿主调用

- 手工在交互会话中查询 Rust 符号，等本轮完成后执行 `/lsp status`，检查 `Session worker` 的 PID、就绪或索引状态、空闲时长和 Linux RSS；

## ToolScript 内层审批桥接（J4）

内层调用的 `RequiresConfirmation` 经 job 内 UUID request/response 文件转交拥有该调用的前端，继续使用普通 `ToolPermission` mailbox、SDK `can_use_tool`、终端审批菜单和 Desktop 审批通道。请求保留实际输入与内层 occurrence ID；`toolscript` 来源包含 `parent_tool_use_id` 和 `task_id`。来源不是工具参数，不改变执行输入。父上下文处理普通审批超时、用户选择、改写输入与规则提交；worker 接收结果后再严格读取持久权限并校验输入，显式 deny 与 Super 门禁不能被批准覆盖。

每个审批文件只属于一个内层调用。一次允许不改变脚本权限；用户明确选择现有持久规则或会话授权时，后续调用按该规则判定。审批宿主持有独立 OS 文件锁，worker 在等候回复时检测宿主消失；TaskStop、脚本取消/结束和宿主关闭都使待定请求失效，取消 mailbox watcher，拒绝迟到回复。worker 的 500 ms 严格刷新在等待期间继续运行，刷新失败仍记为 `policy_refresh_failed`。普通无宿主 `--print` 明确拒绝；SDK 可用 `initialize.canUseTool=false` 明确关闭审批能力，省略时保持原 SDK 默认行为。

SDK 用例通过真实 CLI、本地 OpenAI mock、ToolLoad 与私有 worker 验证允许/拒绝、两次独立审批、持久规则、批准改写输入、等待时 EOF、真实模型 TaskStop 与迟到 allow、持久 deny 和损坏策略刷新、无审批能力、Router/Coder 门禁优先，以及 PreToolUse 强制 ask 不被普通 allow 规则绕过。测试输出 `J4_APPROVAL`、`J4_STATE`、`J4_LOG`、`J4_DB`，逐项核对调用 ID、父 ID、输入、输出、错误终态和文件副作用，不预造 assistant 或工具行。Super 场景仅预设真实会话角色及任务关系。夹具在 ask 模式只预先允许外层 ToolScript；内层 Write 必须独立审批。TaskStop 场景另允许 TaskStop，以便模型能够取消待审脚本，这不授权 Write。

另外重跑相邻 dev-support 中 `toolscript-20261111/j2a/run_j2a.py` 和 `j2b/run_j2b.py`：先读脚本用法，以本 worktree 构建的 `target/debug/dcl` 和全新临时 fixture 目录执行，不能复用旧证据。J2 脚本只验私有 worker，J4 SDK 用例才验证真实模型入口。

人工终端/ Desktop 验收：ask 模式让 ToolScript 执行 Write，现有审批框应显示原工具预览和 `From ToolScript (parent …)`，分别选择一次允许、拒绝、会话/规则授权；取消脚本后旧提示消失，迟到允许不得写文件。编译、组件测试、SDK 协议测试不能替代真实 TUI / Desktop 运行验收。Windows/macOS、远程提供商、跨回合后台提示接管和磁盘故障须单独报告，不推断为通过。

## 长命令输出摘要

- 摘要缺省开启。用 `dcl config set summarize_long_command_output false`（可加全局 `--data-dir`）写入所选数据目录的 `settings.json`，CLI、SDK 和使用同一数据目录的 Desktop 共用此设置。任意来源明确设置 `false` 即关闭，其他位置的 `true` 无法覆盖。JSON 支持顶层或 `tools` 对象内的键，来源为数据目录的 `settings.json`、`config.json`、`customization.json` 及工作区的 `.claude/settings.json`、`.claude/settings.local.json`。TOML 支持 `[tools]`（或顶层）的同名键，读取数据目录的 `config/orchestration.toml` 及工作区和进程目录对应的 `config/orchestration.toml`、`../config/orchestration.toml`。启动时加载的 TOML 变更后可重启；`DEEPSEEK_CODE_SUMMARIZE_LONG_COMMAND_OUTPUT=false` 同样关闭。
- Bash（含 PowerShell）和后台 TaskGet 快照、分页合计 stdout/stderr 的原始字节，达到 12,000 字节才附加摘要。工具截断不单独触发摘要。PTY/ConPTY 控制台任务保留原结果。用 11,999 和 12,000 字节的无效 UTF-8 输入跨过门槛，核对真实模型请求中的快照和分页。完整短输出（包括 44 字节的字面占位符）应与关闭摘要时逐字节一致。
- 用同一后台命令的快照和页验证：`seq -f 'row-%04.0f-diagnostic' 0 599` 的 600 行在快照的 `output`、`result`、`stdout` 中有多份，合并可见区间后没有省略项。重复内容跨多个片段时按源坐标去重；字节按原始宽度，整行数只计完全不可见的行。
- 用 `printf '%012000d' 0; kill -TERM "$$"` 验证 TaskGet 保留信号 15；直接用 `exit 143` 验证正常非零退出。前台失败状态只出现一次。完全可见的流、头尾、已显示的标记行及小于 10 秒的耗时不添加说明。
- `Omitted output:` 最多附五条带行号的隐藏标记行。生成双流、转义文本和无效 UTF-8，测试 9,999/10,000 毫秒边界、跨截断的源行、已有 spill 路径、无省略时逐字节保持原消息，以及 16,000 字节预算。
- `bash_git_diff`：在 `git status` 后输出多文件长补丁。模型预览优先保留各文件和 hunk 头，文件头放不下时注明省略数量；关闭摘要后仍使用普通预览。通过 `Saved tool result` 读取完整输出，核对原始字节与省略统计。
- 回放跨捕获缺口或 stdout/stderr 的真实 libtest 输出、相互矛盾的 pytest/Jest footer。摘要只引用来源可核对的原文，不计算任何测试计数或推断结果。固定种子生成双流、伪 footer、随机内容、无效 UTF-8 和随机截断边界；逐一校验行号、引文、原始字节数、行数和 16,000 字节消息预算。
- 本地 OpenAI 和 Anthropic mock 覆盖普通调用、后台 TaskGet、恢复/分叉、手动压缩与关闭设置。核对原始事件、SQLite 记录、分页文本和游标；摘要仅出现在模型副本。

## 沙箱模式与设置位置

沙箱默认开启（`workspace-write`），本机有可用的 bubblewrap 时，测试里的 Bash 和 Python 都会被包裹；没有可用后端的环境（多数 CI、Windows、容器）走“默认开启但不包裹”的分支。两种环境下都要跑同一组测试。测试夹具需要“命令是执行器的直接子进程”等前提时，在数据目录 `config/settings.json` 写 `{"sandbox":{"mode":"danger-full-access"}}`，不要依赖环境里恰好没有 bwrap。

- macOS 上同一用例需在 Mac 测试机手工验证 `sandbox-exec` 的 deny 规则。
- 手工：在没有 bwrap 或不能创建用户命名空间的 Linux（例如 `unshare` 受限的容器）中交互启动，`System Reminder` 出现 `Sandbox not active` 一行；设置 `sandbox.mode` 后不再出现，后端缺失时 Bash 明确报错。`/config` 的 `Sandbox` 一项能在三种模式间切换，项目 `.agents` 指定模式时给出说明。

## Shell 审批与工具展示回归

1. Auto 模式执行普通 Bash 和复合读取命令时不弹审批，也不请求分类器；PreToolUse 修改命令后，以最终输入执行并传给 PostToolUse，工具调用 ID 保持一致。
2. Ask 模式为普通 Bash 选择 `Allow for Session`，同一会话下一条普通 Bash 直接执行；危险规则命中的命令仍单独审批，菜单不提供会话授权。
3. `/permissions bash-session show` 显示已授权，`revoke` 后显示未授权；Worker 重连保留授权，冷启动、其他会话不继承授权。显式拒绝规则保持优先。
4. 让模型执行一次返回 12 行的 `Grep`：折叠结果显示前几行和 `+N lines (click to expand)`；实际点击后能看到最后一行，复制内容为完整文本。
5. 后台任务运行时，`TaskGet(任务名称)` 在 `block:true` 等待结果前出现；恢复历史后仍显示名称。
6. 工具运行期间用独立 SQLite 连接持有写事务 3 秒：前台不弹锁库提示，继续显示工具结果并保留已有建议；持续锁超过 5 秒才提示状态延迟。释放锁后正常结束，过期建议不能获批；任务目录中没有新增 `cancel` 文件。
7. 空标准输入失败后允许保留诊断日志，但不能创建会话数据库或配置；损坏的配置文件不能被覆盖。
8. Windows 短暂独占 `pending-question.json` 后释放，前台仍能读取审批；持续占用时在有限重试后报告具体文件路径。文件已删除则视为审批已处理，其他会话不能读取或回答该审批。
9. Ask 模式弹出普通权限审批时，直接输入 `/mcp state mockweather user-only` 再按 `Enter`：审批保持打开、选项不变，`j`/`k` 不再移动选择，选项下方显示 `Typed ahead: … · Esc keeps it and returns to the choices`。按 `Esc` 把已输入文字移出缓冲（不删除、也不回答），该行改为 `Kept for the input: … · answer the prompt as usual`，随后数字 `1`/`2`、`Enter` 和方向键恢复原有回答方式；回答后这段文字追加到输入框末尾且不自动提交。缓冲非空时按 `Backspace` 清空同样恢复快捷回答。审批因该回合结束等外部原因关闭时，已输入文字（含 `Esc` 移出的部分）按顺序追加到输入框末尾。计划审批、AskUserQuestion 和多选菜单的按键行为保持不变。

## Plan 联网与文件编辑授权回归

1. Plan 调用新的公网域名 Fetch，无域名审批且状态保持 Plan；本机和内网地址每次询问，批准后真实访问，拒绝不发请求。覆盖 Auto、Bypass、无宿主、跨主机重定向和不支持的协议。
2. Auto 创建、编辑普通文件（包括工作区外确切文件），不调用分类器或请求确认；受保护路径、Hook、显式规则仍有效。
3. Ask 编辑菜单选择 `Allow for this session`：本轮及下一轮跨文件编辑直接执行，状态仍是 Ask；菜单中的 accept-edits 切换选项仍可独立选择。
4. `/permissions edit-session show`、Allow 页显示授权；撤销后再次编辑需确认。Worker 重连保留授权，冷启动、复制和子会话不继承。
5. 无效参数、拒绝、取消、过期、重复审批均不得留下会话编辑授权；切入 Plan 后编辑普通文件仍拒绝。

### 重连等待与逐次诊断

- 真实 PTY（macOS/Linux 或 Windows ConPTY，用 `dc-docs/scripts/drive_dcl.py --mock-provider`）：检查 `/config` 的 `Name / Value / Description` 对齐表格布局、长描述自动换行、底行固定快捷键提示、超出视口的滚动提示，以及 `Language`（`auto`/`en`/`zh`）切换后立即生效并持久化到 `config/config.json`。前两次请求失败后成功时，确认重连通知跟随当前语言并展示失败目标地址或代理地址；Retry-After 等待时 Esc 取消后无新增请求。检查 `logs/request-attempts/<session-id>.jsonl` 中逐次状态及本轮结束状态，不保存请求正文。

### 第六轮新增复核入口

- `compaction-review6-20261109/auto_cancel_verify.py 3|6 [ctrl-c]`：独立 ConPTY 回读完成路径/耗时、边界/文件/次数、worker 和 execution_turns 取消状态，以及下一唯一标记回复的显示、保存和输入恢复。
- `timing_verify.py auto|pre`：8 秒 PostCompact / 8 秒 PreCompact 加 1 秒 PostCompact；正例通过且零时长负例必须失败。
- `browse_resize_verify.py`：80 列进入 Ctrl+O，完成时仍浏览，resize 到 120 列后返回，核对路径与单次提交及下一请求。
- `status_pending_verify.py`：自动压缩后挂起主请求，检查 Status 仍为 estimated after compact 和 Compactions: 1。
- 上述脚本与分次证据已在 2026-11-10 的开发支持目录清理中删除，清单保留为可重跑步骤；未执行组合不视为通过。

### 第七轮：超限恢复与轮次生命周期

- `compaction-review7-20261109/recovery_outcomes.py success|summary-failed|retry-failed`：独立本地HTTP服务，128K窗口，第二个主请求明确超限；检查同一turn覆盖首次请求、恢复与重试，最终Completed/Failed、SDK只一次终结，尝试诊断及model_requests保留、所有轮次都有有效assistant关联。
- `run_cancel_matrix.py`：真实ConPTY，reactive摘要提交前Esc、提交后Esc/Ctrl+C；worker和execution_turns均Cancelled；保存结果按阶段显示，取消后不发送第三个主请求，下一唯一请求完成并保存；没有重复边界/文件/次数，也没有悬空message_turns。
- 第七轮的产品构建、逐项结果与证据记录已在 2026-11-10 的开发支持目录清理中删除，仅保留上述步骤。不用更改已结束轮次或删除finish_at的单次结束保护来修复恢复取消。

### 会话分库与 JSONL 导出

2. 用本地 OpenAI、Anthropic 服务分别生成会话，运行 `dcl sessions export <id>`。标准输出逐行解析 UTF-8 JSON，首行为 `deepseek-code.session` 的版本 1 头。核对归档标志、两种修订号、多模态内容、父子调用 ID、请求及按摘要去重的请求体。运行中的回合先保存 MCP 返回值、再保存工具调用时，第一次导出的 `mcp_output` 应保留 `tool_use_id` 和结果，并带有 `occurrence_pending: true`。调用落盘后再次导出，同一 ID 应能关联到 `tool_call`，标记消失。分支导出保留来源回合 ID，回退后只含保留下来的历史。
3. 保持回合运行，通过管道读到导出头后追加消息。该次导出只含快照内已提交的内容，运行中回合的状态为 `running`。按 owner、字段和索引连接大字段的 Base64 字节，核对长度和 SHA-256 后再解码文本。逐类统计末行之前的记录，并对其原始字节（含每行 LF）计算 SHA-256，与 `end` 核对。截断或校验失败的文件应判作不完整。
4. 运行 `dcl sessions export <id> --output <file>`，核对成功后目标可读、标准输出为空。已有目标时应失败，错误写入标准错误，原文件保持原样。外部附件保留路径引用，导出内容包含原始用户输入与工具结果。

### 会话创建与消息追加的 SQLite 写者竞争

- 非竞争错误（如触发器中止）必须立即返回并整笔回滚；`BEFORE INSERT` 早失败和“消息/计数写入后、最终时间戳更新时失败”两种中断点都要覆盖。
- 口径：每次尝试仍使用每连接原有的 5 秒 `busy_timeout`；30 秒只是整笔事务的重试预算，不改变全局超时，也不序列化整个应用。测试里夹具持有写者的保护上限长于该预算，避免夹具与预算同时到期。
- 未包含：`derive_empty`（fork/clear/子会话）仍是单次 `BEGIN IMMEDIATE`，本轮没有观察到失败，也未改动。
- 不确定：R37 全量套件失败只在“写者被占用超过一次 busy_timeout”这一边界上被确定性复现；保留的日志不能证明当时写者为何 ≥5 秒不可用（调度饥饿还是其他长写），因此不声称已还原那条历史时间线。

### Super Agent 第 3 阶段：角色、Router 工具与 CRP 启动

本轮覆盖角色与工具授权、任务持久化事件和 Coder/Reviewer 启动。审核、集成、Watcher、`/crp` 页面和 Desktop 入口属于后续阶段，不能按完整流程验收。

  - 角色默认 Agent，按会话持久化；`--role` 只在显式传入时覆盖，恢复会话时沿用已保存角色；角色与权限模式互不影响。
  - Router 会话的工具表中没有 `Edit`、`Write`、`MultiEdit`、`NotebookEdit`，但仍保留只读工具和 `Bash`；执行层同样拒绝这些工具（计划文件的既有例外保留），伪造调用不能绕过。
  - `CrpCreate`/`CrpList`/`CrpShow`/`CrpSend`/`CrpUpdateSpec`/`CrpAnswer` 只对 Router 开放且只作用于本 Router 的任务；`CrpAnswer` 只能回答存在、待处理、规格版本与权限策略版本都匹配的审批，重复回答同一 operation 返回原结果。
  - `CrpSubmit`/`CrpProposeTask` 只对任务当前 Coder/Reviewer 开放；Coder 只能提交 plan/implementation/integration，Reviewer 只能提交 review/harness；报告正文与当前 `spec_version`/`review_round` 不符会被拒绝。成员工具只写待处理事件，不直接改变任务状态。
  - `ingest_event` 与 `process_pending` 分离：未处理事件不改变任务；重复处理同一事件是 no-op；非法事件让整批处理失败且不留下半应用状态；只处理本 Router 的待处理事件。
  - 编排器一次 tick 依次准备环境、以计划模式启动 Coder、按 `manual`/`auto` 策略创建或自动批准计划审批、批准后恢复同一 Coder；重复 tick 不产生重复会话、Job 或审批。配置的 Coder 模型不存在时回退 Router 模型并记录警告。
  - Reviewer 使用按 `submitted_commit` 固定的独立工作树，与 Coder 可写工作树不同。
- 当前无法自动化的部分：`/orchestration` 面板渲染、等待用户输入时的手工恢复、参考文档第 13 节的完整配置项（本轮只读取 `router`、`agents`、`approvals.plan`、`review.maxRounds`、`scheduler` 中已被使用的字段）、Windows 下的工作树与进程行为、真实多仓库与审核/集成流程。

### Super Agent 第 5B2a 阶段：单仓库交付经同一 Coder 执行

交付默认关闭，只有 `settings.json` 的 `superAgent.delivery.enabled=true` 才启用，因此 0–5A/5B1 的既有流程和三个真实 CLI 场景保持原行为。启用后，处于 `DELIVERY_PENDING` 且有一个或多个 Git 仓库、没有非 Git 目标的任务会把主机验证过的集成提交逐个交给**原 Coder 会话**落地：已检出的目标分支在该真实工作树执行 `git merge --ff-only --no-overwrite-ignore`，未检出的目标执行带旧值的 `git update-ref` CAS。命令在派发前由主机按持久化计划生成，路径用单引号引用；每个 Git 读操作都必须成功，`worktree list`/`status` 读取失败时绝不继续写入。主机只负责调度与验证，真正写操作由 Coder 完成，且从不 push。

- 派发前持久化 `sa_delivery_dispatches` 收据（task/spec/round、计划 operation、Coder 会话、purpose，随后绑定 job）。重复 tick 复用同一计划、收据和启动操作，不会重复派发；收据事实冲突会明确失败。
- 已持久化的计划是权威：主机不再用移动后的目标重算基线。每次先检查计划仍绑定当前 `INTEGRATION_PREPARED`/`REVIEW_COMPLETED` 证据和 reviewed/integrated 提交，再检查 `branch:` 锁仍由本任务和本次 lock operation 持有；释放或被其他任务持有则阻塞，不派发、不写 Git、不窃取锁。
- 第 33/34 轮把交付执行身份结构化：`DeliveryOperationIdentity`（版本、task/spec/round、计划 operation、证据/审核事件、内容指纹、repository、old/new OID、attempt、原 Coder 会话）决定唯一 purpose key（`delivery.v<N>.<sha256>`）；同一计划下 A/B 仓库或不同 attempt 得到不同 operation key 与 job，单独的 legacy `delivery` 只用于旧记录。身份随 operation、job 目录中的 `delivery-identity.json` sidecar、handle 和 receipt 传递；接管或观察前逐项校验。typed 记录缺少必需版本或字段会阻塞，不会静默降级为旧格式；sidecar 以原子 no-clobber 方式写入。
- 旧 `purpose="delivery"` 记录只在完整持久化单仓库计划唯一绑定、且原 job 存在时才被接管；不升级为新记录、不猜测仓库、不另起子进程。
- 第 35 轮实现顺序多仓库交付：完整持久化计划仍按 task/spec/round/证据校验仓库全集，不构造单仓库替身。每个 tick 按计划持久化顺序只推进一个尚未完成的仓库；同一 Coder 会话、每个仓库各自 typed purpose/job，不会并发恢复同一 Coder。已到达 approved new OID 的仓库只记录一次观察，不运行命令；待交付仓库在派发前重新读取该仓库的 old OID、ref、检出拓扑、干净状态和协作锁，历史观察不是新副作用授权。
- 每个仓库的子进程停止后只验证该仓库并独立持久化观察；A 已交付而 B 仍是旧提交不算失败。B 失败时阻塞原因点名仓库，保留 A 的观察、真实提交和进度，不回滚、不提前产生 `INTEGRATION_COMPLETED`。只有全部计划仓库都有匹配的持久观察、且再次实时验证所有目标仍等于 approved new OID 后，才记录任务级完成；已观察仓库之后发生漂移会阻塞而不是刷新旧基线。失败仓库保持阻塞并保留原 attempt，不自动发明重试。
- 有 job 收据时只做只读观察：运行中的子进程即使目标暂时匹配也不会被判定为完成；子进程停止后才按固定计划验证真实 ref 和当前检出。读取 job 时必须先验证实际文件的 job id、Coder session 和 Router parent，身份不符或状态不可读会明确阻塞并保留文件，不能把该 job 的状态当作交付证据。
- 收据存在但尚未绑定 job 时，宿主读取 launcher 的持久化 operation；其内容必须先通过 task/spec/round/purpose、Coder role/resume kind 和原 Coder session 校验，之后才允许接管已保留或运行中的 job、绑定收据或观察状态。仅仅命中相同存储 key 不构成证据；矛盾记录、畸形 job ID、读取错误和不可解析状态都产生明确阻塞原因，原记录和文件保持不变，不会新起子进程或覆盖收据。
- 只有主机验证通过才在同一事务内把仓库标为 `COMPLETED` 并追加 `INTEGRATION_COMPLETED`（`complete:true`），任务进入 `FINALIZING`。失败、脏检出、错误 OID 或成员伪造的成功消息都保持未交付并阻塞。
- 第 37 轮补齐完成路径：`FINALIZING` 任务只通过既有事务门禁记录 `TASK_COMPLETED`，且需同时满足：持久不可变交付计划仍绑定当前 task/spec/round 及其准备/批准事件、仓库集合精确且唯一、所有目标再次实时验证仍等于 approved new OID、每个仓库都有匹配的持久观察、当前轮次存在可解码的 `FINAL_DELIVERY` Review 与 Harness、无仍在运行的 Coder/Reviewer 子进程，以及主机记录过对那份 harness 的分析事件（该事件只在存在真实、当前、非阻塞且被决定事件引用的 harness 时写入）。任一条件不满足即保留具体原因并等待或阻塞，绝不直接改状态、不伪造报告。
- 内容未改变的集成沿用实现阶段批准进入交付，因此交付后由原 Reviewer 会话以独立 purpose `final-completion` 再提交一次真实 `FINAL_DELIVERY` Review+Harness（不复制、不改写实现报告）；内容改变时复用交付前的 `FINAL_DELIVERY` 审核。两个阶段 operation/job 互异。`CrpSubmit` 在 `FINALIZING` 只接受当前任务 Reviewer 的当前 spec/round 的 `FINAL_DELIVERY` Review 与 Harness，拒绝 `IMPLEMENTATION`、过期 round 和非成员提交；真正的工具拒绝会导致明确阻塞而不是无限等待。
- 多个 Git 仓库按上述顺序交付；Git+非 Git 混合目标仍明确不派发，任务留在 `DELIVERY_PENDING` 并在 tick 报告中给出警告。已观察 A 之后，待交付 B 若检出变脏、目标 ref 漂移或协作锁被释放/被其他任务持有，编排层在启动任何子进程前以点名 B 的原因阻塞：A 的观察与真实 ref 不变、持久不可变计划的 old/new OID 和证据不变、不刷新基线、不重新获取或窃取锁、不产生全局完成事件。
- 未验证：失败仓库的受控重试协议、多仓库/非 Git 完成后的清理/工作树/分支归置、Watcher/UI、Git+非 Git 混合交付、非 Git-only 完成；上述“实时父策略”证明引擎按持久化父模式拒绝 Bash，不是操作系统级沙箱拒绝；外部 `git` 与协作锁之间的竞态仍不具原子性；Windows 未运行。

### S4a：已完成单 Git 仓库的持久化安全清理

状态机仅允许已 `COMPLETED` 的任务接收 `CLEANUP_COMPLETED`，状态仍保持 `COMPLETED`，其他终态事件继续拒绝。`COMPLETED` 的后续 tick 单独执行清理，失败只写 `cleanup_status=PENDING` 和持久原因，不改变任务完成状态。多仓库、非 Git 及混合目标明确 PENDING，后续需独立实现；本阶段不代表完整 Super Agent，也不含 Watcher/UI。

- 持久 operation 绑定 task/spec/round/repository、完整 RepoTarget、完成事件和 delivery plan。先保存报告索引与 diff，后保存归档路径/hash 和逐步删除意图。缺失资产只能凭既有意图恢复，已记录删除后重建的资产必须保留。每次恢复先复核当前完成证据、job 状态、Git 注册/身份/交付 OID 和归档，禁止只按路径不存在判断所有权。
- 只使用不带 force 的 `git worktree remove` 和 `git branch -d`；针对源 checkout 与目标分支不同的情况，仅为该命令指定已验证目标作为 upstream，不改持久配置。包括 ignored 文件在内的新增内容一律留待人工处理；`assume-unchanged`/`skip-worktree` 会隐藏修改，因此同样拒绝。归档基线必须是不可变 OID，分支删除前拒绝符号引用，避免重试时触及它指向的目标。目标状态观察不刷新用户索引。只按 delivery plan 中精确 task/lock operation 释放锁。已完成后的清理允许目标分支在交付 OID 上继续前进（交付 OID 必须仍是其祖先），任务分支仍必须精确指向交付 OID；完成门禁仍要求目标精确匹配，不能提前应用此放宽。
- 保守限制：后台 job 的生命周期损坏/未知时，先核对目录 ID、session 和 parent_session；身份完整且明确无关的 job 不阻止清理，相关或身份缺失/冲突/不可读的 job 保持 PENDING 并记录具体原因。无法识别归属的 child-owner 记录仍保守处理。归档超过既有 64 MiB 限制同样保持 PENDING。协作锁不能阻止外部 Git/文件写入；文件系统/Git 与 SQLite 之间不承诺原子性，恢复依靠持久意图与实时复核。Windows/ConPTY、Watcher/UI、多仓库与非 Git 清理未验证/未实现。

第 2 轮命令、实际匹配数量、退出码与源码 hash 见相邻开发支持目录 `super-agent-20261110/codex-round-02-report.md`；不把历史数量或 core fixture 证据当作真实 CLI/其他平台的通过结果。

### Linux PTY 模型入口（Codex P3）

PTY worker 的连续回合按原任务 ID 等待 host 释放准入。提交失败时输出同一 UUID 的 accept、admission、reply 和 release 时间（Unix 微秒）、客户端发起时间、worker 状态和 stderr。未到达的阶段标为 unseen；IPC 超时后不重发。

- Linux Bash `interaction:"pty"` 必须同时 `run_in_background:true`；初始 `rows` 1..500（默认 24）、`cols` 1..1000（默认 80）。使用普通 Bash 构造完成的 program/argv/environment/cwd，保留 shell 配置、session environment、权限、hooks、path scope。当前配置了 sandbox、显式 Bash 进程 timeout 或 Monitor 时明确拒绝；不回退到无 sandbox。TaskGet 的等待 timeout 不终止进程。
- OwnerGuard 由运行时持有到真实退出；活跃计数沿用 worker 生命周期。真实 tty 检查覆盖 stdin/stdout/stderr、`/dev/tty`、初始 `stty size`，模型 resize 后必须读到 `40 120`，下一 resume turn 继续输入。活跃时拒绝 worker shutdown；TaskStop 后确认任务 cancelled、清理完成和 PID/start tick 对应的进程退出，再关闭 worker。
- TaskInput 先完整校验参数，再按所属会话中 owner 写入的 task kind 分派。模型不能通过 TaskUpdate 更改 managed task 的 interaction/log_dir，也不能伪造 managed_shell。resize 必须单独调用；与 data/eof 混用、未知字段、非法尺寸/timeout 都在任何写入前拒绝。
- PTY eof 发送当前 canonical VEOF；它不是永久关闭 stdin，有缓冲输入时可能仅交付缓冲。真实用例分别等 PTY 日志出现 `EOF_READY` 和 `VEOF_OBSERVED` 再检查模型取得的快照，并验证 read 返回 EOF 后下一次模型输入仍成功。非 canonical 或禁用 VEOF 的能力错误、部分写入/取消不重放由既有 owner/transport 套件验证。正常 exit 0、非零退出与 TaskStop 分别检查 completed、failed、cancelled，不手工改 task 状态。
- 模型入口验证 plan 拒绝 PTY 启动和 TaskInput、PreToolUse deny 拒绝输入、显式 Bash deny 与 sandbox 拒绝启动；marker 不变。外 session 输入拒绝。TaskGet 分页拼接与完整输出完全相等；SQLite 各调用 occurrence ID 独立，成功输入的 hooks ID 与持久行对应。
- 初始化目录失败不留下 running task 或 child；执行 gate 已启动但目标 exec 失败时，TaskGet 必须给出 failed 与真实清理结果。失败日志保留，不把 Bash 返回 running 当成目标程序已成功 exec。

范围：仅 Linux 接线。Windows/ConPTY、macOS 明确未实现；不以 Linux 编译或内部 owner 测试代替这些平台、Desktop 运行、远程模型或完整长输出压力验收。

### 模型请求压缩（CompactContext）

模型调用 `CompactContext` 后，当前批次的工具结果全部保存就立即压缩，在同一回合从摘要继续，不等待下一条用户消息。最低用量默认 10%，独立于 `/autocompact`。新版调用不写入下一轮队列，旧版已保存的请求仍可取用。

2. 交互终端直接提供，`ToolLoad` 返回 `already_available`。
4. 只看 `input.is_some()` 会把真实终端判为无主会话，去掉 Worker 目录判定时该用例失败。
7. 真实终端：历史超过最低用量后，让模型直接调用 `CompactContext`，不再输入消息。确认当前回合显示压缩完成，后续主请求使用摘要并正常回复。再发一条消息，不能重复压缩。SDK、普通 `--print` 和子代理中不应出现该工具。

## Super Agent Watcher 核心与安全续接（阶段 6 第一部分）

改动 `super_agent/watcher.rs`、恢复配置、Launcher 续接或 CLI `super_agent_tick` 时：

Watcher 只执行一次判定，调度由宿主负责；CLI 现有 tick 调用它，无新增常驻循环或界面。缺失/无法确认 Job 身份或副作用结果时保守 BLOCKED；审批/用户/依赖等待不自动续接。未知工具起始时间使用持久首次观察时间计算超时，没有 timeout 的活动工具持续受保护。恢复预算为自首次中断起的墙钟时间，跨宿主重启保留；不声称实现 token/费用预算。非 Git 缺少事后 hash 基线、未完成副作用工具、Git 合并/变基中间态，以及未由现有 typed delivery 路径证实完成的交付，均要求人工核对，不盲目重放。Windows/macOS 的真实 kill/双宿主场景需对应平台另验；上述 Linux 集成不替代 Desktop/Watcher 常驻调度验证。

### Windows ConPTY（Codex 03；Windows 结果以平台 CI 为准）

`.github/workflows/platform-tests.yml` 在 `ci/**` push 或 workflow_dispatch 运行。测试列表集中在 matrix 的 `core-filters` / `cli-tests`；每条命令保存退出码与实际执行数，0 项失败，日志以 `runtime-tests-<os>` artifact 保存。Windows 运行 `tools::pty_bash`、`tools::conpty`、`tools::shell_input` 和 CLI `conpty_worker`。Linux 保留 `tools::pty`（owner/transport/gate/supervisor/adapter）、`owner_loss`、pipe owner/input 和六个 PTY/pipe/TaskGet CLI 目标；macOS 验证明确拒绝 PTY。Linux 结果不能替代 Windows 编译或运行。

- Windows Bash PTY 复用 portable-pty ConPTY，仍使用正常 Bash 的配置 shell/program/argv/env/cwd；环境移除/覆盖保持 Windows 大小写不敏感。初始 rows/cols、sandbox/timeout/Monitor 拒绝与 Linux 相同；Windows WSL、cmd（raw 命令行引号）和 pipe 保持明确不支持。
- 控制只在原 owner 进程的 canonical root/session/task 注册表中进行；TaskInput 先经过真实任务会话归属检查。持久 worker resume 可继续写，其他进程明确报不支持，不以 PID/心跳或模型 metadata 授权。TaskGet 读取现有合并 stdout 与分页，等待 timeout 不停止任务；TaskStop 使用正常取消标记。
- ConPTY 的内部 gate 在启动用户 shell 前加入 Job Object，关闭 gate 的 job 句柄后才启动实际命令；不允许 breakaway。owner 最后句柄关闭（含强杀）由 Windows 清理任务树。正常退出/停止后查询 Job Object 的 ActiveProcesses=0，再落真实终态。输出独立持续读取，处理 portable-pty 要求的 DSR 光标查询，避免 ClosePseudoConsole 与输出互相阻塞。
- Windows `eof:true` 本轮明确不支持，data+eof 整次拒绝且不写；Ctrl+Z/Ctrl+D 可通过 data 显式发送，由应用解释，不能当通用 EOF。同步匿名管道写由精确线程句柄 CancelSynchronousIo 取消并 join；错误时 `bytes_written_lower_bound:true,outcome:"unknown"` 不承诺不存在未报告的部分写入，不能自动重放。
- `conpty_worker` 使用本地 mock + 真实持久 worker，Windows 检查控制台、回显、resize、跨轮、TaskGet timeout、Job Object 子孙清理、外 session 与同 session 外进程输入拒绝、plan、EOF/非法参数无效果、正常退出、初始化失败、Git Bash 默认 shell、SQLite 独立调用 ID。`CONPTY_ID`/`CONPTY_TREE`/`CONPTY_CLEANUP` 用固定进程句柄记录身份，清理断言先于测试失败兜底清理。
- 退出码 259 的真实 CLI 用例先等待 PowerShell 输出 `EXIT_259_READY`，固定 gate 的进程句柄并确认尚未退出，再通过 TaskInput 释放真实 `exit 259`；随后仍用原 20 秒 TaskGet 上限断言 `failed`、精确退出码 259、清理完成及同一句柄已退出。不能把冷启动尚未完成时的 `running` 当成 STILL_ACTIVE 误判的证据，也不能延长退出等待或放宽终态断言。
- 本地 Windows 和托管 CI 使用同一先决条件。预检复用产品的 `pwsh` 解析规则。未解析到 `pwsh.exe` 时，这四项测试会在启动 worker 前明确失败，显示解析结果并提示在 `%ProgramFiles%\PowerShell\7` 安装 PowerShell 7 或更新版本。仅添加到 PATH 的安装可能被内置 Windows PowerShell 覆盖。若解析器选中了 PATH 中的 `pwsh.exe`，仍须通过主版本检查。将用例的请求改回 `powershell` 应由 worker 的实际路径断言拒绝。产品继续按原规则回退，手工验证夹具仍可使用 Windows PowerShell 5.1。

平台结果以对应提交的 Actions 日志为准，未运行项必须单列；Desktop 实际 UI、真实 Windows Terminal 仍需人工验证。Windows owner 强杀后的日志尾部/SQLite 终态 reconcile 尚未移植；TaskGet 保留 unresponsive 与已捕获日志，不虚构 completed 或 cleanup_complete。人工步骤见 [Windows ConPTY 人工验证](./windows-conpty-validation.md)，使用同次检出的仓库夹具与本地 mock。

### 完整模型请求记录（默认关闭）

开关顺序：`--record-requests` 强制开启；否则 `DEEPSEEK_CODE_RECORD_REQUESTS=1/true/0/false` 覆盖数据目录 `settings.json` 的 `requestRecording.enabled`；两者均未指定时才使用 `--full-access` / `--yolo` 的自动开启。显式环境变量或配置 `false` 关闭自动开启；无效环境值视为未指定。运行时按会话保存 CLI 策略，子代理通过显式父会话继承，后台 Worker 参数继续携带 CLI 开关；不会改写 settings。

记录保存在 `<数据目录>/request-records/<会话ID>/NNNN-<请求ID>-aK.*`，请求体及响应不脱敏；元数据 URL 去掉查询、fragment 和 userinfo。头名称包含 auth/cookie/api-key/apikey/api_key/token/secret/credential/password 或以 -key 结尾时移除；任意头值匹配 Bearer/Basic、sk-/sk_、ghp_/github_pat_、AIza、AKIA、eyJ 前缀也移除；所有头值中，长度至少 32、混合字母数字、仅含 token 字符且不是 UUID 的值视为不透明密钥移除。合法 UUID 保留，但敏感头名称和已知密钥前缀仍优先移除。逐块写并 sync_data；开始时元数据即为未完成，收到完整结束标记或正常非流式 EOF 后标记完成；进程突然退出至少保留初始未完成元数据。

需另行验证 Windows 路径、ACL/文件锁/替换行为、ConPTY、Desktop 实际运行、真实供应商与 Bedrock 二进制事件。Linux 本地 mock 和 all-targets 编译不能代替这些证据。

## 文件记忆接入（2026-11-13）

在两个协议下保存首条消息，手工修改磁盘索引后恢复同一会话，核对首条内容逐字一致，新索引提醒出现在本轮，系统消息内没有索引或摘录。

手工终端：`dcl --data-dir <临时数据> --path <临时项目> memory files list`；用 `put <name.md> <source.md> [--version HASH]` 创建/更新、delete 必须提供版本，过时版本失败。`/memory entries` 新建、编辑器保存、取消和删除确认；另一进程改相同文件后旧面板提交应报 Conflict。`/memory legacy` 与 flat memory 命令仅管理旧归档，不能误报为当前项目文件。Home 使用 `--session`，移动会话工作区后旧能力不能继续写；Plan 不创建记忆目录或修复磁盘索引。Windows 和真实终端的未执行项须独立列为未验证。

### 子代理结束时停止其后台 shell 任务

子代理在自己的会话（`delegation_depth > 0`，子会话 UUID）里用 `run_in_background` 启动的 Bash 任务是子会话的 managed shell；子代理结束（完成、失败或取消）时，委派 owner 按 TaskStop 的同一路径停止仍在运行的任务并等待确认：最终状态为 `cancelled` 的任务记入 `Stopped …`，自行结束（`completed`/`failed`）的任务不报告，已发出停止请求但 5 秒内未确认终态的任务记入 `Requested a stop …`，连取消请求都失败的记入 `Could not stop …`；任务库整体读不出来时记入 `Could not check the subagent's background tasks: …`，不会伪装成“没有任务”。报告/确认共用同一 5 秒预算，期间所有任务库与日志读取都在 blocking 线程池上执行，不占用运行时线程；请求阶段在每次 TaskStop 前检查预算与放弃标志，因此超时后仍在运行的旧请求任务不会再开始新的停止：最多完成它已经准入/已开始的那一次 TaskStop，该次操作的结果可能因此不在报告里，但只要请求阶段没有检查完所有任务，结果就带 `Could not check the subagent's background tasks: timed out after 5 seconds before every task was checked.` 这一行（即使请求任务在超时前自行结束并正常返回也一样）；已被恢复的子代理新建的任务不会被这次清理停止。确认只读任务记录的有效状态，不读日志，因此日志不可读不会掩盖已 `cancelled` 的状态。清理 guard 位于子任务自身的 future 内，被取消（owner 被丢弃）时只发请求不等待，不会漏掉随后才发布的任务。摘要追加到成功结果文本，也追加到失败/取消路径（含 transcript 处理与最终文本持久化失败）的 Agent 错误文本。已结束的任务保持原状态。子代理的前台 Bash 到达超时也不再被杀死，而是转入后台，随后由同一清理停止。

4. 真实终端：让子代理启动 `sleep 300` 后台命令后结束；父会话结果出现 `Stopped 1 background task(s)`，`ps` 中不再有该 `sleep 300`。

#### 第 2 轮修复二（保持 SQLite WAL 预留锁）

SQLite 管理的主库、`-wal`、`-shm` 与回滚日志不再由本进程用独立描述符打开：独立描述符的关闭会清除该进程在同一 inode 上的 POSIX 字节范围锁，从而释放其他连接持有的 WAL 写预留。这些条目改用 `statat(..., SYMLINK_NOFOLLOW)` 元数据校验（普通文件、本人、0600）；主文件头部通过 `SQLITE_FCNTL_FILE_POINTER` 取得 SQLite 自己的 VFS 文件并用 `xRead` 读取（魔法 `SQLite format 3\0`，物理 WAL 版本字节 18/19 均为 2），随后仍用 SQL 事务确认 `user_version` 与 domain。标记与 `schema.lock` 仍用私有描述符（创建、加锁需要 FD）。非 Unix 构建把 `anyhow_error`/`is_missing` 等 rustix 依赖置于 `cfg(unix)`，Store 入口继续返回 `UnsupportedPlatform`。

平台证据：观察者与锁字节位置只在 Linux 上验证；macOS 的锁语义、Windows 的无 POSIX 锁路径、只读挂载与网络文件系统都未运行。非 Unix 仅做了宿主上的 cfg 类型检查（可选 surrogate），不构成原生编译或运行证据。

#### 第 6 轮：CLI 与持久 Worker 注册生命周期（R1 设计收尾）

本轮把只读注册表接上真实参与者：`Session::open` 保持原签名，委托给 `open_with_registration(cli, paths, selection, resumed_id, mode)`；`mode=Automatic` 在全部初始化与 workspace 解析成功后读取 `settings.json` 的设置快照，仅当 `enabled && registry` 时解析根、观察 workspace 并注册；`mode=HostOwned` 供持久 Worker 宿主使用，避免同一会话出现第二行。注册失败只输出一次 `Local coordination registry unavailable: <category>. Session continues without peer visibility.`，不打印原始错误、路径或提示；禁用时既解析根也不创建心跳任务。

- 持久 Worker 宿主在验证 worker 身份/生命周期锁之后、监听循环之前注册一个 `background_agent/executor` 宿主守卫，其 `worker_id` 是已验证的 Worker 实例 UUID，空闲与逐轮期间都保持；`Session::open` 用 `HostOwned`，宿主退出时先尝试 Session 关闭，再等待注册关闭（即使关闭报错）。恶意或过时的宿主进程被强杀后，其 Open 行由 owner proof 报告为 `Gone`。
- `main` 在 `-C` 之前捕获启动目录；仅在启用协调或显式 `--coordination-dir` 时把解析后的绝对根写入 `DEEPSEEK_CODE_COORDINATION_DIR`，所有已知宿主子进程（supervisor、Worker 宿主、SDK/远端子进程）继承它，注册不再依赖当前目录。正常退出在 `session.close().await` 之后调用 `close_coordination()`（即使关闭报错），远端交接在 `std::process::exit` 前也调用。注册租约与 PresenceLease、ExecutionLease 相互独立。

自动回归：

未运行/未验证（不得由上述自动化推断）：真实 TTY 的交互式 frontend 交棒（本用例用空闲 stream-json 前端 + 真实宿主验证分组，未驱动 raw-mode UI 交棒）；B 运行中排队与撤回、D 中途关闭/`/continue` 挂接/恢复、E 取消与 Worker 清理的终端人工场景；活动 `Active`→`Idle` 的 5 秒心跳时序与 Drop 取消边界；`/clear` 的行替换；复用旧 Worker 属于另一协调根时的根不匹配展示；`busy`、`domain_mismatch` 与其它类型化存储错误经 CLI 的警告分类；100 个参与者截断；macOS/Windows 的原生进程证据与非 UTF-8 Worker workspace；只读/NFS 挂载、真实崩溃与 PID 复用竞争、权限受限的 procfs/pidfd、非回收 init 下的孙进程重新挂靠。

#### 第 6c 轮：事务式切换与宿主自身刷新

本轮修正 review-06 的第 3、4 项：resume/clear 只有一个提交点，失败时旧会话与旧注册行保持一致；提交后的新代际按当前设置重新决定是否注册；持久宿主在接纳回合时刷新自身行，并拒绝非规范 Worker 身份。

- `session.rs`：`start_hooks` 拆为 `prepare_start_hooks(id, workspace)`（检查 `owns_lifecycle` 与 `lifecycle_events::check_configuration`，不启动任何钩子）和 `start_prepared_hooks(source)`（置位 `lifecycle_owned`、执行 SessionStart 并把失败记为 `SessionStart hook: {error:#}` 诊断）。`resume_saved` 在结束旧钩子之前完成目标钩子预检和以目标 ID 为准的 `session_permission_mode::set`（原先在 `self.id` 赋值之后执行的可失败写入）；`clear` 在结束旧钩子之前完成目标预检。两者此后只有字段赋值：workspace/provider/model/auto_route、请求录制策略、ID、等待状态，然后替换注册并（必要时）运行已预检的钩子。任何预检或权限写入失败都会在提交前返回，旧 ID、workspace、等待状态、provider、lifecycle 与注册守卫全部保持。
- `persistent_worker.rs`：`Request::Submit` 在 `begin_job` 成功之后、启动回合之前对宿主守卫调用 `request_workspace_refresh(worker.workspace)` 并置 `Activity::Active`；空闲心跳发现子进程发起的 idle→active 转换时也入队一次刷新。同一 workspace 路径换分支即可被观察到，不产生每回合注册。
- `local_coordination.rs::register_worker`：在 `enabled && registry` 决定之后、任何根/存储/租约工作之前要求 `canonical_uuid(&worker.id)`；不满足时恰好输出一次 `Local coordination registry unavailable: unavailable. Session continues without peer visibility.` 并返回 `Ok(None)`，宿主继续提供 IPC 与生命周期锁。

自动回归：

未运行/未验证（不得由上述自动化推断）：Linux TTY 交互式交棒（B 排队与撤回、D 中途关闭/`/continue`、E 取消与 Worker 清理）；`/restart` 与 `/rc` 的端到端重启（本轮只验证主流程重新导出与构建器输出）；voice 真实音频；`Deferred` 启动后在后续代际首次开启协调的端到端多进程证据（只有源码级重新导出）；`Rejected` 之后拒绝回落的路径；macOS/Windows 原生路径与 IPC；只读/NFS 挂载、真实崩溃与 PID 复用竞争。

#### I4. 会话提供商绑定代际与旧版 Worker

- 在 Linux 下使用开发记录 `launch-binding-20261119/round5/verify-wire.sh`。它在独立 HOME、数据目录和回环提供商上生成 `idle`、`mid-turn`、`nested`、`legacy` 和 `failed` 场景，逐次检查 SQLite 代际以及实际 HTTP 地址、模型和 Authorization。旧 Worker 的原回合可以继续；终端必须显示切换待生效，后续新回合必须使用新提供商。失败的模型更新必须保留代际，并允许原绑定继续触发空闲 hook。
- 同一脚本检查预热 Worker 中的外部 DeepSeekCode、SDK 指定提供商的环境凭据、非 UTF-8 Bedrock 凭据路径、升级前后忙碌 Worker 的重新连接以及失败切换后断开终端的异步唤醒。每个子场景在 subreaper 下运行。
- 同一代际矩阵还覆盖旧 Worker 退役前尝试提交新提示、观察端退出、显式取消、同一会话的单回合 Worker，以及工具调用往返期间 OpenAI 和 Anthropic 的双向切换。检查后一请求同时保留工具调用 ID 并使用新端点、新鉴权和新模型。

### I39 提示建议与主会话缓存

- 用交互终端连接本机 mock，主回复报告缓存命中。确认输入框出现灰字，退出并恢复同一会话，再次出现同一条灰字且请求计数不变。按 Tab 接受后退出，再次恢复应无灰字。检查会话消息只含用户实际提交的内容和主回复。

### P Python 工具

手工/真实模型检查：

1. 用 `ToolLoad` 加载 `Python`，下一次请求才调用。直接调用应被拒绝；两个开关都关时目录、加载和调用都不出现。新会话提出纯 Python 片段/数值实验时，模型应先 `ToolLoad {"names":["Python"]}`，而不是用 Bash heredoc 或 `python -c`；`python -m`/带参数的脚本仍走 Bash。
2. `print(1)` 得到 `stdout:"1\n"`、`exit_code:0`、`script_saved:false`，且没有 `script_path`。检查 `__file__` 是真实 `.py` 路径，stdin 为空时 `input()` 立即得到 EOF。
3. `env` 中的变量在 `os.environ` 可见；`PYTHONPATH` 能导入工作区模块，工作区始终在 `sys.path` 中。非零退出码和 stderr 原样返回。
4. `save_name:"python/script/001.py"` 写到 `<workspace>/temp/python/script/001.py`，自动建目录、可覆盖旧文件，结果含 `script_saved:true` 与绝对 `script_path`；重复执行覆盖内容。目标为符号链接时拒绝。
5. 指定 `interpreter` 或 `conda` 时结果回显实际路径；同时传两者报错。`python.path` 可通过 `dcl config set python.path ...` 设置，`dcl config show` 可见，空值清除。
6. 前台超时后进程被清理并返回 `timed_out:true`；后台任务返回 task id，`TaskGet` 能读到输出，`TaskStop` 能停止。后台未保存的临时脚本不会在前台清理阶段删除。
7. 开启沙箱（Linux/macOS）后 Python 被解释器级包装，网络允许列表和主机审批与 Bash 相同；Windows 上明确报错。计划模式拒绝 Python；`Python(*)` 和裸 `Python` 放行任意代码，`Python(import *)` 只按前缀匹配。
8. 模型预览按 `interpreter:`（仅与请求不同或有工作区虚拟环境覆盖时）→ `script:` → `Exit code:` → 小写 `stdout:`/`stderr:` 顺序显示，路径是单反斜杠，不落入 `Metadata:`。
9. CLI 审批框显示完整代码、`env`、`cwd`、`interpreter`/`conda` 和 `save_name` 目标；不提供 Allow for Session。工具调用摘要显示 `Python(description | 首行代码或保存路径)`，不再只有描述。`/permissions allow Python(*)` 后的调用不再询问。

### P1 Node 工具

先记录 PATH 中的 `node --version` 和实际可执行文件路径。用本机 Node.js 和本地包，不访问 npm；缺少解释器时不能把执行场景记作通过。

1. 分别核对 Chat Completions、Responses、Anthropic：首轮按需目录有 Node、无 schema，`ToolLoad` 后下一请求有八个参数且只要求 `code`。支持工具搜索的 Responses 在 `tool_search_output` 中提供定义。核对真实入口文件和回传的 `script:`、`stdout:`、`stderr:`。用 `DCL_NODE_TEST_BINARY` 指定绝对路径，单独跑 `node_tool::installed_binary_smoke -- --exact` 检查安装产物。
2. 两次独立前台 Bash 执行 `node -e 'console.log(42)'` 和 `node -p '9 * 9'`，检查工具结果后的独立提醒（Anthropic 为同一 user 消息中的后续文本块）。随后四个工具轮次没有重复提醒。管道、额外标志、带参脚本和不可用的 Node 不触发，Python 单独计数。
3. 真实 PTY 检查 `/tools` 的 Shell & system 分组。ask 模式检查完整源码、环境、目录、解释器、超时、后台意图与覆盖路径；拒绝不写文件，允许一次后下次仍询问。分别在默认、紧凑布局下检查运行中输出、窄窗口多行展开收起、恢复历史、转后台后的任务 ID、`TaskGet` 和 `TaskStop`。
4. 临时 `.cjs` 读 stdin 为 EOF，退出后删除；保存的 `.mjs` 支持顶层 await，`.js` 按包作用域解析。相对导入基于入口文件而非 `cwd`，ESM 不搜索 `NODE_PATH`。重复保存原子覆盖，穿越、链接、只读或受保护目标必须拒绝。非零退出（包括 141）、超时和取消不能显示为成功。
5. 原生 Linux/macOS 在系统临时目录外检查工作区可写、越界写失败、代理主机审批和只读临时执行。Windows 分开核对显式要求沙箱时先报错且不落盘，以及无沙箱时的 `.exe` 执行。

### I42. Experience 索引与变更提醒

- `experience::tests` 验证 frontmatter 解析、64 KiB/8 KiB 上限、根与一级子目录扫描、三级目录不扫描、同名跨根去重、确定性排序、`- 相对路径 | 名称: 描述` 行格式、正文不进入索引、凭据启发式跳过，以及 `experience.enabled` 默认 true 与持久化。
  - `forget_*` 与 `prune_*` 断言 `.experience.json` 和 `<session>.experience.names.json` 纳入会话删除与 30 天清理。
- 手工终端：在含 `.agents/experience/` 的临时工作区连本地 mock，确认首条消息顺序、`/config` 开关、恢复同一会话和压缩后只有一份块。Windows 与 Desktop WebView 未在本机验证。
- 分别在根经验目录缺失、为空、仅子项目有记录的工作区新建会话，检查发给模型的首条消息。目录缺失时明确跳过该路径，不主动创建目录；空目录提示暂无条目；子项目记录仍可见。

### I43. 内置资源监控（CLI 与 Desktop 接入）

改动范围：`services/resource_monitor.rs`、`native_engine/engine_core.rs` 与 `native_engine/tool_loop.rs` 的告警注入、`crates/cli/src/session.rs` 的监控启动与工作区同步、`src-tauri/src/lib.rs`、`src-tauri/src/bridge/mod.rs`、`src-tauri/src/bridge/routes/chat.rs`、`src-tauri/src/commands/mod.rs` 的 Desktop 接入。

自动回归：

手工终端（必须人为压低阈值；真实主机负载触发无法在自动用例中稳定复现）：

1. 在隔离数据目录的 `<data>/config/settings.json` 写入 `{"resourceMonitor":{"enabled":true,"intervalSecs":2,"memoryAvailablePercentThreshold":99.9,"memoryAvailableMinBytes":1099511627776,"memoryConsecutive":1,"cooldownSecs":0}}`，启动 `dcl --data-dir <data>` 并发送普通消息。下一轮请求必须包含 `<kind>system_resource</kind>`、实际摘要和可执行的 `details`，终端显示 `● System resource warning: ...`；冷却期内同一资源只注入一次。
2. 同一场景加 `--print` 或 `--output-format stream-json`：出现 `{"type":"resource_alert","kind":"memory","summary":...,"details":...}`，其他事件顺序不变。
3. 空闲 REPL 等待数个采样周期：不得发起请求、不得显示提示；随后发送消息，告警只在该回合注入。两个同时空闲的 `dcl` 进程都不能被资源告警唤醒。
4. 将 `enabled` 设为 false 或设置 `DEEPSEEK_CODE_RESOURCE_MONITOR=0` 后不再采样。恢复会话（resume）和 EnterWorktree/ExitWorktree 后，监控的磁盘目标应跟随新的工作区。
5. Desktop 用同一配置对话时，Bridge SSE 应出现 `resource_alert`。本次未运行真实 Desktop 窗口，Windows 亦未验证。

### I44. Responses 明文 summary reasoning 回放（同源透传）

改动范围：`crates/runtime/src/native_engine/provider_runtime/messages.rs`、`crates/runtime/src/native_engine/provider_runtime/tests.rs`、`.agents/experience/responses-stateless-reasoning-replay.md`。

1. 同源（`provider` 与 `model` 一致）的 `openai-responses` `provider_content` 中，若原生 `reasoning` item 携带非空 `encrypted_content` 或非空明文 `summary` / `content`（例如通过透传代理的 `deepseek-v4.1-flash`），工具循环中的后续请求必须原样回放该 item。

自动回归：

### I45. `openai-responses` `encrypted_content` 跨用户轮次持久化与回放

改动范围：`crates/runtime/src/config/mod.rs`、`crates/runtime/src/native_engine/provider_manager.rs`、`crates/runtime/src/native_engine/reasoning.rs`、`crates/runtime/src/native_engine/request_trace.rs`、`crates/runtime/src/native_engine/tool_loop.rs`、`crates/runtime/src/native_engine/history_replay.rs`、`crates/runtime/src/runtime.rs`、`crates/runtime/src/db/session_store/compaction.rs`、`crates/runtime/src/services/compaction.rs`、`crates/runtime/src/native_engine/provider_runtime/messages.rs`、`crates/runtime/src/native_engine/provider_runtime/tests.rs`、`crates/runtime/tests/compaction/responses_cross_turn_reasoning.rs`。

1. `openai-responses` 请求完成（`status == "completed"`）时，在会话轨迹的 `providerReasoning` 中保存完整原生输出数组（`reasoning_only: false`），包括消息、工具调用的 ID 和状态、文本标注及原始参数字符串。失败的请求不保存原生输出；重放时仍过滤无可用内容的推理项。
5. DeepSeek Responses 返回同时带 `summary` 和 `content` 的推理项时，保存并重载会话后两者都应保留。切换到 `gpt-6.3-astra` 或 Codex，普通请求和原生压缩请求的异源推理只能带非空 `summary`，不能带 `content`、`id` 或 `encrypted_content`；仅有原始推理文本时省略整项，避免 `input[N].content` 返回 `array_above_max_length`。普通消息、工具配对、同源回放和其他模型的明文回放不变。

自动回归：

### I46. GPT 原生 Responses 压缩后切 DeepSeek / 异源模型惰性重压缩

改动范围：`crates/runtime/src/services/compaction/native.rs`、`crates/runtime/src/runtime.rs`、`crates/runtime/src/db/session_store/history.rs`、`crates/runtime/src/db/session_store/compaction.rs`、`crates/runtime/src/native_engine/engine_core.rs`、`crates/runtime/tests/compaction/cross_model_native_compaction.rs`。

1. 当会话最新压缩边界是不透明的 Responses 原生压缩窗口（`provider_content.compaction == true`）且已切换到不匹配的 `(provider, base_url, model)`（例如 GPT-5/6 原生压缩后切 `deepseek-v4.1-flash` 或 `deepseek-chat`）时，发送下一轮消息不再被 `validate_history` 拦截，而是跳过不透明占位边界行从可读历史惰性重新摘要并原子提交新边界（插在压缩后首批用户消息之前，完整保留后续可读轮次），随后正常继续本轮请求并发送 `EngineEvent::CompactionNotice`。
3. 未触发异源原生压缩窗口、或仍在原 `(provider, base_url, model)` 继续对话时保持零额外摘要开销。

自动回归：

### I47. 回合进行中 `steer` / 通知消息滚动分段与恢复顺序

改动范围：`crates/runtime/src/db/session_store/segment.rs`、`crates/runtime/src/db/turn_repo.rs`、`crates/runtime/src/native_engine/tool_loop.rs`、`crates/runtime/src/native_engine/child_transcript.rs`、`crates/runtime/src/runtime.rs`、`crates/cli/src/session.rs`、`src-tauri/src/bridge/routes/chat.rs`、`crates/cli/tests/sessions_misc/sdk/steering.rs`、`crates/cli/src/repl.rs`。

1. 回合运行期间在工具边界或回合末尾交付 `QueueMode::Steer`、后台通知或跨会话 peer 消息时，引擎先刷新已完成部分并发送 `EngineEvent::SegmentRollover`，在 `session.db` 追加位于新 `user` 行之后的新 `assistant` 段（链接到同一 `execution_turns`）；最终总结与后续工具写入新段，不再回写到插话前的 `assistant` 行。
2. `dcl --resume` 与 `SessionStore::model_history` 按真实时间顺序呈现 `初始请求 -> 工具调用 -> 中途 steer -> 最终回复`，且保留最终回复末尾的 `✻ Worked for ... · done` 完成行；以工具调用结束的旧段在 `replay_rows` 中不重复输出工具前的提示文字。
3. 公开 `stream-json` 输出不泄露内部 `SegmentRollover` 事件。

自动回归：

### I48. 跨会话切换（`/resume`、`/clear`、`/branch`）不串读上箭头输入历史

改动范围：`crates/runtime/src/db/session_store/history.rs`、`crates/cli/src/repl.rs`、`crates/cli/src/terminal/editor.rs`、`crates/cli/src/terminal/input.rs`、`crates/cli/src/main.rs`、`crates/cli/src/session.rs`、`crates/cli/src/worker_frontend.rs`。

1. 启动恢复会话（`--resume` / `-c`）或 REPL 中切换会话（`/resume`、`/clear`、`/branch`、`/rewind`）时，`PromptEditor` 的上箭头历史替换为新会话自身的 `repl::prompt_history`，清空旧会话残留的 `history` 与 `terminal::stash()`。
2. `repl::prompt_history` 仅包含当前会话用户本人输入（排除压缩边界/摘要、`<task-notification>`、peer 消息和系统生成提示词），不在不同会话间串线。

自动回归：

### I49. 后台任务完成唤醒与前台 `sleep` 轮询守卫

改动范围：`crates/runtime/src/tools/managed_work.rs`、`crates/runtime/src/tools/sleep_guard.rs`、`crates/runtime/src/tools/mod.rs`、`crates/runtime/src/tools/background_shell.rs`、`crates/runtime/src/tools/shell_tool_description.rs`、`crates/runtime/src/tools/shell_notifications.rs`、`crates/runtime/src/services/background_sessions.rs`、`crates/cli/src/background_commands.rs`、`crates/cli/src/main.rs`、`crates/cli/src/sdk.rs`、`crates/cli/tests/worker_sessions/background_wakeup.rs`。

1. `-p`/`--print` 与 SDK `stream-json` 在任何托管后台工作（managed shell、Monitor、后台 Agent）结束前不退出：每轮正常结束后以约 150 ms 的零模型请求轮询收集完成通知，收到通知后继续下一轮；SDK 在首轮 `result` 后上游关闭 stdin（`steer_run.py` 行为）时仍保持流打开，直到通知轮完成且没有托管工作。非托管的 `Bash(detach: true)` 服务不阻塞退出。
3. 当前会话有运行中的托管工作时，前台 `Bash` 的前导 `sleep <dur>`、`Start-Sleep`、`timeout /t`、`ping -n/-c ... 127.0.0.1` 或前导轮询循环返回 `blocked` 引导错误且不执行命令；`run_in_background: true`、`detach: true`、作为参数/引号文本出现的 `sleep`、以及无托管工作时的 `sleep` 均放行。错误列出正在运行的任务 ID 与 subject。

自动回归：

`background_wakeup` 的打印用例验证两轮 `result`、4 次模型请求及通知中不含日志正文；`--output-format json` 用例在唤醒后只输出一个可解析的 JSON 文档，其 `result` 是唤醒轮的结果；SDK 用例在首个 `result` 后关闭 stdin 并等待第二个 `result`；`--max-turns 2` 用例证明初始回合耗尽预算后，已完成的托管任务不会再启动通知轮；detach 用例用一个只有测试稍后写入 `release` 才退出的服务证明非托管服务不拖延进程退出。

### I50. 图片能力默认值、旧 `supports_vision:false` 与本地 OCR 图片替换

改动范围：`crates/runtime/src/native_engine/provider_manager.rs`、`crates/runtime/src/config/mod.rs`、`crates/runtime/src/native_engine/tool_loop.rs`、`crates/runtime/src/ocr/`、`crates/ocr-protocol/`、`crates/ocr-worker/`、`crates/cli/src/config.rs`、`src-tauri/src/bridge/routes/providers.rs`。

1. `input` 显式列表优先；未设置时使用目录。列表包含 `image` 表示支持图片，已知列表不含 `image` 表示不支持，没有列表且目录未声明则显示未知。
2. 不把旧 `providers.json` / `config.json` 的 `supports_vision`、`supports_text` 迁移为显式选择。即使旧值为 `false`，未知模型在自动模式下仍发送原图。
3. 图片处理模式 `image_mode` 独立于输入类型：`preserve` 发原图；`ocr_text` 只发本地 OCR 文字；未设置时仅已知不支持图片的模型使用 OCR。OCR 只替换本次请求副本，保存的消息、工具输出和 `Read` 图片字节不变；缺失 OCR 包时返回明确失败说明，不偷偷改发原图。
4. `dcl` 不依赖 Desktop/Bridge：OCR worker 通过 stdin/stdout 调用，模型或 DLL 缺失时报告 `unavailable`，正常文字/图片会话继续。

自动回归：

手工检查：

1. 用一份写有 `supports_vision:false` 的旧 `providers.json` 启动 `dcl`，在 `/provider` 中确认目录未收录的模型显示未知，目录声明仅支持文字的模型显示纯文本。
2. 选一个 `"input":["text"]` 的模型并将图片处理保持为“自动”，粘贴一张含 `Error E0425` 的截图；请求体只含 OCR 文字块，不含 base64 图片。切到 `preserve` 后恢复原图；切到视觉模型不启动 worker。
3. 删除 `dc-ocr-worker.exe` 或模型目录后再试：回答说明本机 OCR 不可用，原图未被发送，`dcl` 不崩溃；恢复文件后同一会话可继续识别。

### I50a. 请求中的图片：成批省略较早的工具图片，看图的模型收到缩小的副本

改动范围：`crates/runtime/src/native_engine/image_context.rs`，以及 `tool_loop/anthropic.rs`、`tool_loop/openai.rs` 中调用它的地方。

1. 工具图片（Read 读的图片、Browser 或 MCP 截图等）超过 12 张，或按实际发送的编码合计超过 4,000,000 字节后，一次省略至最近 4 张以内且合计不超过 2,000,000 字节，必要时只留最新一张；清理后留出的余量使后续截图不会每张都改写历史前缀。编码超过 300,000 字节的不透明 PNG 若转成 JPEG 能减到一半以下，就按 JPEG 发送，尺寸不变。旧图只在压缩时按步数淘汰，普通请求不按步数改写。`image_context` 的单元测试对照 Responses、Chat、Anthropic。省略的图片换成一行可重读的提示，用户图片始终保留。
2. 模型直接看图（未处于 OCR 模式）时，长边超过 1568 像素或总像素超过约 115 万的 PNG、JPEG、WebP，会按比例缩小后发送。PNG 和 WebP 输出为 PNG，JPEG 仍为 JPEG；GIF 不缩放，以免丢失动画。缩放结果按内容缓存，同一会话的后续请求不再重复解码。
3. 只改本次请求的副本：保存的消息和工具输出仍是原图。OCR 模式不缩图，本地 OCR 读取原始分辨率（见 I51 第 4 条）。

真实终端：复制 `dev-support/deepseek-code/image-context-20261205/pty_image_check.py`，把副本中 `reads < 4` 改为 `reads < 13`。用 `python3 <脚本副本> <全新临时目录> <dcl 路径>` 让本地假模型连续 13 次 Read 一张 3200×1800 的 PNG。最后一次请求应有 9 个占位符、4 张工具图片，外加用户提示里提到 `big.png` 时自动附上的那张；每张都是 1429×804，磁盘上的原文件不变。

手工检查：用看图的模型连续 Read 13 张大于 1568 像素的截图，在请求记录（`dcl` 的 request recording）里确认前 12 次请求的图片都在且尺寸已缩小，第 13 张之后只剩最近 4 张，前 9 张换成了占位文字；会话历史中的原图大小不变。

### I51. 原图留存与按需 `OcrImage` 工具

改动范围：`crates/runtime/src/ocr/`、`crates/runtime/src/tools/ocr.rs`、`crates/ocr-protocol/`、`crates/ocr-worker/`、`crates/runtime/src/permissions/manager.rs`。

1. 图片被 OCR 替换前，原始字节按 SHA-256 写入本地缓存，位置与 CLI 粘贴图相同（默认 `<data dir>/data/pasted-images`，`<data dir>` 默认 `~/.deepseek-code` 并遵循 `DEEPSEEK_CODE_DATA_DIR`，`DC_OCR_CACHE_DIR` 可覆盖），同一图片只写一次；文字块与失败块都带该路径，文字块含“识别可能不准，需核对标识符/路径/数字/代码”的提示。
2. `OcrImage` 是延迟加载工具：默认不在请求里，模型先 `ToolLoad(names:["OcrImage"])`；它读取工作区/`Read` 允许路径，也接受 OCR 缓存目录中的路径，其他越界路径仍拒绝。
3. `region` 以原图像素裁剪：起点越界或宽高为 0 返回 `unsupported_input`，右/下越界夹取；`scale` 在参考缩放/补边之后应用（1～4），检测输入始终 ≤4 MP，放不下时降到最大可用倍数并回带实际 `scale`；响应 `width`/`height` 是原图尺寸，`Line.quad` 是原图像素坐标。
4. 识别宽度按长宽比保留：1900×20 的终端行需要约 4560 像素宽；固定 1024 压缩会丢字符。测试用真实截图或宽图覆盖。

自动回归：

`DC_OCR_TEST_IMAGE` 可选，默认使用内置 `crates/runtime/tests/fixtures/ocr-e0425.png`（含 `E0425` 与 `did you mean` 两行文本）。

手工检查：

1. 纯文本模型自动 OCR 后，检查文字块包含原图路径与准确率提示；`ToolLoad(["OcrImage"])` 后按路径 + 区域 + `scale:2` 重读，结果只包含该区域的行，且 `quad` 坐标落在原图范围内。
2. 重启 `dcl` 后同一路径仍可读；删除缓存目录后该路径报“无法读取”，但不影响其他工具。
3. 把同一条 OCR 文字发给视觉模型不会出现该工具，也不需要它。

### I52. 硬件自适应、EP 协商与空闲回收（步骤 1A）

改动范围：`crates/runtime/src/ocr/hardware.rs`、`crates/runtime/src/ocr/mod.rs`、`crates/ocr-worker/src/ep.rs`、`crates/ocr-worker/src/{main,model,rec}.rs`、`crates/ocr-protocol/src/lib.rs`。

1. `classify_hardware` 对 2 核 4 GB、4 核 8 GB、可用内存 <2 GB、6 核 16 GB、24 核 32 GB、带 NVIDIA GPU / Intel NPU 分别得到 Low/Low/Low/Standard/Accelerated/Accelerated；`DC_OCR_TIER` 强制档位后数值一致。
2. worker `--backend auto` 在只有 `DirectML.dll`、没有 DML 导出符号的机器上先报 stderr 诊断再回退 `cpu`，响应 `backend` 为 `"cpu"`；显式 `--backend directml` 相同。
3. `--rec-batch`/`--max-det-pixels` 越界值被 clamp 到 1～6 / 1～4 MP；非法 `--backend` 拒绝启动。
5. 硬件探测不产生子进程；注册表/系统调用失败时 GPU/NPU 列表为空且启动不受影响。

自动回归：

手工检查：

2. 用 `DC_OCR_TIER=low` 启动 `dcl` 并粘贴截图，确认仍能识别（低档只降低并发与检测上限）。
3. 在无独显机器上确认 stderr 只有 CPU 一行，不会反复尝试加速器。

### I53. 模块化 OCR 流水线、方向模型与进度帧（步骤 1B）

改动范围：`crates/ocr-protocol/src/lib.rs`、`crates/ocr-worker/src/{classify,cls,doc_ori,geometry,model,rec,main}.rs`、`crates/runtime/src/ocr/mod.rs`、`crates/runtime/src/tools/ocr.rs`、`scripts/prepare-ocr-package.mjs`。

1. 显式 `rotate: 90` 能转正顺时针 90° 侧置的截图（测试图 `tests/fixtures/ocr-e0425-sideways.png` 预旋转为逆时针 90°），识别出 `E0425`，响应 `applied_rotation=90`，`pipeline_stages` 含 `rotate` 与 `rec`。
2. `rotate` 仅接受 0/90/180/270；45、360、450 返回 `unsupported_input`。`rotate: 0` 抑制 `auto_rotate`。
4. 缺少可选方向模型时 `use_doc_ori`/`use_cls` 平滑跳过，`pipeline_stages` 不含对应阶段；截图识别结果与不带这两个开关时一致。
5. 装入 `PP-LCNet_x1_0_doc_ori.onnx` 后旋转一个 90° 侧置页面，`auto_rotate` 能自动转正；置信度低于 0.90 时不旋转。
6. 装入 `PP-LCNet_x0_25_textline_ori.onnx` 或 `ch_ppocr_mobile_v2.0_cls.onnx` 后，倒置文本行在 `use_cls` 下被翻转后识别。
7. `scripts/prepare-ocr-package.mjs` 在源目录存在可选模型/EP DLL 时一并复制，缺失时仍成功（仅 4 个必选件参与校验）。

自动回归：

手工检查：在 `OcrImage` 调用中传 `{"rotate": 90}`，确认返回 `applied_rotation` 与 `pipeline_stages`；传 `{"auto_rotate": true}` 且未安装方向模型时仍能正常识别。

### I54. 全链路实时 OCR 进度（步骤 1C）

改动范围：`crates/runtime/src/native_engine/tool_loop.rs`、`crates/runtime/src/ocr/policy.rs`、`crates/runtime/src/tools/ocr.rs`、`crates/cli/src/{session,worker_frontend}.rs`、`src-tauri/src/bridge/routes/chat.rs`、`src/api.ts`、`src/api/chat.ts`、`src/api/conversations.ts`、`src/features/streaming/createStreamCallbacks.ts`、`src/stores/useChatStore.ts`、`src/components/{OcrProgressBanner,MainContent}.tsx`、`src/locales/*.json`。

2. 自动 OCR（`auto_image`）：有 N 张去重图片时第一条为 `starting`，中间帧带 `image i/N`、`current/total` 与 `backend`，无论成功或失败最后一条必为 `done: true`。
4. CLI：`event_json` 输出 `{"type":"ocr_progress","phase","stage","current","total","page","backend","message","done"}`；交互式状态行随阶段更新，`done` 后恢复 `Working`，notice 列表在连续帧下保持为空。
5. Desktop SSE：Bridge 原样转发，`src/api.ts`、`src/api/chat.ts`、`src/api/conversations.ts` 均以 `onSystem('ocr_progress', message, parsed)` 透传一次。
6. 前端清理：`done: true`、`onDone`、`onError`、切换会话和 `resetChat` 都会清空 `ocrProgress`；其它会话的 `done` 不得清除当前会话的进度条。
7. Banner：显示阶段文案、`current/total` 与进度条、`CPU`/`DirectML`/`CUDA`/`OpenVINO NPU` 等后端标签；`done` 或空态不渲染；18 种语言字典必须与 `en` 键完整对齐。

自动回归：

手工检查：用文本模型（`ocr_text` 模式）粘贴一张大截图，CLI 状态行应依次出现检测/识别与 `current/total`，Desktop 底部出现带后端标签的进度条，识别结束或请求失败后进度条立即消失；只发纯文字消息时两端都不出现任何 OCR 提示。

### I55. 扫描 PDF 混合 OCR（步骤 2 / M3）

改动范围：`crates/ocr-protocol/src/lib.rs`、`crates/ocr-worker/src/{main,pdf}.rs`、`crates/ocr-worker/tests/fixtures/pdfium_shim.rs`、`crates/ocr-worker/Cargo.toml`、`crates/runtime/src/ocr/{mod,pdf}.rs`、`crates/runtime/src/tools/read.rs`、`crates/runtime/src/db/session_store/state.rs`、`crates/runtime/src/native_engine/tool_loop.rs`、`scripts/prepare-ocr-package.mjs`、`Cargo.lock`。

1. 协议兼容与 capability 标记：旧图片请求不出现 `pdf_path`/`page`/`dpi` 键；旧版错误 JSON 可解码（`capability: None`）；仅 `PdfRuntime` 初始库获取失败（含缓存复发与不支持的 32 位/未钉扎目标）附加 `capability: "pdfium"`；宿主仅对 `ocr_pdf_page` + 完整响应 + `unavailable` + `capability == "pdfium"` 复用 worker，普通图片/未标记 `unavailable`/EOF/超时/错 ID 仍销毁 worker。
2. worker 与 ABI 钉扎：仅启用已钉扎的 64 位桌面目标（Windows x64 钉扎非 V8 `bblanchon/pdfium-binaries` `chromium/8179` `pdfium-win-x64.tgz`，archive SHA-256 `836a77c9053f624839c66010cddea7b675628a36b8831d2330178bb169d241b6`）；32 位/未钉扎目标在 `Library::new` 前 fail-closed；离线校验同目录归档 SHA 与唯一常规库成员 SHA；`FPDFBitmap_FillRect` 返回 `c_int` 且校验 `!= 0`；文档/页/位图均由 RAII Guard 按 `bitmap → page → document → file` 顺序释放；`render_size` 在取整后用整数乘法保证 `w * h <= min(8 MP, max_det * 2)` 且单边 `<= 3200`。

分环境验证配方（逐项记录实际匹配用例数、跳过项、PID 序列与前提条件，不得以 `node --check` 或 ABI shim 替代真实 PDFium 验收）：

4. **打包脚本语法检查与真实归档打包（区分对待）**：
   - 语法检查（不等同于打包验收）：`node --check scripts/prepare-ocr-package.mjs`
   - 真实打包验收（需具备 `chromium/8179` `pdfium-win-x64.tgz` 与匹配的 `pdfium.dll`）：运行 `node scripts/prepare-ocr-package.mjs --from <dir>`，分别核对日志中的 `archive_sha256` 与 `member_sha256`。
5. **真实 PDFium 与 Desktop 手工验收（缺本地已校验归档时标记 `Unverified`）**：
   - 在已放入已校验 `pdfium.dll` + `pdfium-win-x64.tgz` 的环境中，读取含中文路径、`/Rotate 270` 扫描页、文字层页与 A3 宽幅页的真实 PDF，确认扫描页 `(OCR)` 方向正确、文字层零 OCR 耗时、中途 Ctrl+C 取消后句柄立即释放且再次读取从 `v2` 缓存秒回；Desktop 窗口中确认 OCR 进度条在完成或取消后可靠消失。

### I56. 流中断恢复、工具图片路径提示与 `WebSearch` 纯文本投影

改动范围：`crates/runtime/src/performance/{mod,request_failure}.rs`、`crates/runtime/src/native_engine/tool_loop/openai.rs`、`crates/runtime/src/native_engine/{image_context,mcp_output,model_tool_output}.rs`、`crates/runtime/tests/engine_failure/post_content_recovery.rs`。

1. **流读取阶段断连分类与未提交阶段恢复**：响应体读取阶段遇到可恢复传输中断（如 TCP Reset `os error 10054`、`UnexpectedEof`、`BrokenPipe`、`hyper` 未完成消息）分类为 `ErrorClass::Transient` 并置位 `is_stream_body_disconnect()`；当模型尚未输出任何正文（仅在思考或拼接未提交工具参数）时触发一次 `post_content_retry` 安全重放；已输出正文时保持不静默重放并返回 `stream_error`。
2. **工具图片提示头与省略块**：OpenAI 侧工具图片头携带文件路径 `Image content from tool result <id> (<path>):`；旧图片被省略时将头与 `[An earlier tool image was left out of this request to save context. Read the file or run the tool again to see it.]` 合并为单条 `input_text` 块，避免两张图片展开为四个块。
3. **`WebSearch` 模型侧纯文本投影**：保留数据库与 UI 的结构化 JSON，发给模型的输出转为简洁纯文本（`Query` + 编号 `title`/`url`/`snippet`），去除 `provider*`/`model`/`response_id`/`usage` 等冗余字段并保留 `Error: ` 前缀与 hook 后缀。
4. **Gemini 原生搜索**：自动策略下，`google-generative-ai` 使用 `x-goog-api-key` 和非流式 `:generateContent` + `googleSearch`。`/tools/antigravity-cli/v1beta` 默认用 `gemini-3.1-flash-lite` 搜索。用 `dcl config set search.antigravity_model MODEL` 或 `/search-config antigravity_model MODEL` 指定模型，下一次搜索检查 URL 和请求记录，传 `clear` 恢复默认。不得改动会话模型、其他 Gemini 网关或独立搜索的模型和密钥。只接受 `groundingChunks` 网页来源，按 `groundingSupports` 关联片段；只有正文时报告失败并保留用量。

验证命令：

### I57. `/tools` 面板黑屏修复、网页抓取提示词收紧与 `web-fetch` 精简缓存

改动范围：`crates/cli/src/plugins_panel.rs`、`crates/runtime/src/prompt/code.md`、`crates/runtime/src/native_engine/{delegation,request_identity,tool_loop}.rs`、`crates/runtime/src/native_engine/tool_loop/{setup,turn}.rs`、`crates/runtime/src/native_engine/tests/request_identity_tests.rs`。

1. **`/tools` / `/skills` / `/plugins` 避免先黑屏再渲染**：`plugins_panel::run` 先完成 `load(paths, session, scope).await?`（技能/插件/MCP 与 SQLite 用量加载），数据就绪后再调用 `PanelScreen::enter()?` 切入备用屏幕并立即绘制首帧。
2. **网页抓取提示词收紧**：`code.md` 明确读取 `WebSearch` 链接或任意网页须通过 `Agent(subagent_type: "web-fetch")`，不要改用 `Bash + curl` 抓网页或猜测第三方公开 API。

验证命令：

### I58. 扫描 PDF 默认方向纠偏、`doc_ori` 角度修正与 `UVDoc` 展平推理

改动范围：`crates/runtime/src/ocr/pdf.rs`、`crates/ocr-worker/src/{doc_ori,unwarp,model,main}.rs`、`scripts/prepare-ocr-package.mjs`、`docs/ocr-ppocrv6-small-rust.md`。

2. **修正 `doc_ori` 旋转方向取反**：`PP-LCNet_x1_0_doc_ori` 输出的是页面当前顺时针角度，纠偏角度改为 `(360 - observed) % 360`（class 1→270°、class 3→90°）。
3. **接入 `UVDoc.onnx` 弯曲文档展平**：新增 `crates/ocr-worker/src/unwarp.rs`，请求传 `use_unwarp: true` 且 `UVDoc.onnx` 存在时在 `doc_ori`/`rotate` 之后、`det` 之前执行展平并上报 `unwarp` 阶段；`prepare-ocr-package.mjs` 纳入可选模型，`docs/ocr-ppocrv6-small-rust.md` 补全全部模型与运行库说明。

验证命令：

### I59. `PP-DocLayoutV4` 版面、`PP-OCRv4` 印章、`SLANet_plus` 表格与 `PP-FormulaNet_plus-S` 公式识别

改动范围：`crates/ocr-protocol/src/lib.rs`、`crates/ocr-worker/src/{layout,seal,table,formula,model,main}.rs`、`crates/runtime/src/ocr/{mod,pdf}.rs`、`crates/runtime/src/tools/{ocr,read}.rs`、`scripts/prepare-ocr-package.mjs`、`docs/ocr-ppocrv6-small-rust.md`。

1. **版面分析（`PP-DocLayoutV4.onnx`）**：请求传 `use_layout: true` 且模型存在时，输出 25 类区域（含 `seal`、`table`、`display_formula`、`inline_formula`）、4 点多边形轮廓与 D²RO 阅读顺序，并按版面顺序重排 OCR 文字行；模型缺失时静默跳过。
2. **印章模式（`PP-OCRv4_server_seal_det.onnx` / `PP-OCRv4_mobile_seal_det.onnx`）**：请求传 `use_seal: true` 且模型存在时，对 `layout` 检出的 `seal` 区域（或整页）运行 DBNet 印章检测，对弧形文字执行 Kasa 圆弧拟合与极坐标几何展平、对直线印章文字直接最小外接矩形裁切，交由 `PP-OCRv6_rec_small.onnx` 识别并随 `seal_lines`（含多点轮廓）返回；桌面端默认优先 `server`，Android / Termux / proot 自动优先 `mobile`（支持 `DC_OCR_SEAL_MODEL=mobile|server|auto` 覆盖），仅安装其一时自动回退加载。
3. **表格结构识别（`SLANet_plus.onnx`）**：请求传 `use_table: true` 且模型存在时，预测表格 HTML 结构与单元格框，并将 OCR 文字行匹配填入对应单元格，返回 `tables`（完整 `<table>...</table>` HTML）。
4. **数学公式识别（`PP-FormulaNet_plus-S.onnx` + `unimernet_tokenizer.json`）**：请求传 `use_formula: true` 且模型与词表均存在时，对公式区域做白底居中归一化推理并按 BPE 词表解码为 LaTeX，返回 `formulas`。
5. **工具参数与缓存隔离**：`OcrImage` 与 `Read`（扫描 PDF）均暴露可选 `use_layout` / `use_seal` / `use_table` / `use_formula` 布尔参数；`OcrImage` 返回对应结构化字段，`Read` 附加 `[Table]` / `[Formula]` / `[Seal]` 段并按开关后缀隔离磁盘页缓存。

验证命令：

### I60. 轮次中自动压缩优先采用服务端真实 `input_tokens` 与去重本地估算

改动范围：`crates/runtime/src/native_engine/token_counter.rs`、`crates/runtime/src/native_engine/history_replay.rs`、`crates/runtime/src/native_engine/tool_loop/{turn,openai,anthropic}.rs`、`crates/runtime/src/native_engine/request_recording.rs`、`crates/runtime/tests/compaction/mid_turn_auto_compact.rs`。

3. **压缩记录 `before_estimated_tokens` 排除 base64 图片**：`CompactionRecord::start` 对消息数组改用 `TokenCounter::estimate`，不再将多模态图片 base64 按纯文本除以 3 计入。

验证命令：

### I61. idle 压缩完成后刷新状态栏与 `ensure_request_fits` 硬容量校验恢复

输入框上边线：用普通窗口、`/autocompact 80`，检查空闲和运行中右侧先显示 `x% until reminder compact`，70% 软提醒不切换，达到 75% 强提醒但未压缩时切换为 `x% until auto-compact`。至少 1M 的窗口默认按 40% → 45% 切换。两阶段分别按当前目标的剩余比例检查 21% 隐藏、20% 显示、5% 及以下为警告色。自定义自动阈值不高于提醒时只看自动压缩；关闭自动压缩时提醒仍有效，提醒后改看整个窗口，未知窗口不提示。40、60、80、160 列按上箭头；空间不足先去掉左侧 History，再去掉右侧提示，不能截断。检查 `/continue` 接入、`--resume`、压缩、`/clear` 和换大窗口后与状态栏用量一致。

改动范围：`crates/cli/src/main.rs`、`crates/runtime/src/native_engine/history_replay.rs`。

1. **idle 压缩完成后刷新状态栏**：`crates/cli/src/main.rs` 在 `idle_compaction.deliver_finished(...)` 后重新计算 `session_commands::status_bar(&session).await` 并调用 `reader.set_status_bar(bar)`，使状态栏立即更新为压缩后的 `context_tokens_after` 而非停留在压缩前主请求用量。

验证命令：

### I63. 扫描 PDF OCR 优先、会话级媒体告警去重与 Windows 原生 `Windows.Data.Pdf` 渲染

改动范围：`crates/runtime/Cargo.toml`、`crates/runtime/src/media.rs`、`crates/runtime/src/media/{pdf,sample,turn}.rs`、`crates/runtime/src/media/tests/defaults.rs`、`crates/runtime/src/native_engine/request_identity.rs`。

1. **会话级媒体告警去重与渲染失败熔断**：`media::turn::warn` 按会话 ID 去重，避免历史回合的 `[[dc-media:...]]` 在后续新回合重放时重复向 TUI 弹出 `Page 1 image not sent...`；多页 PDF 渲染器失败时在首个失败页熔断并合并提示。
2. **扫描 PDF 默认 OCR 优先**：`Read` 对扫描 PDF 完整完成本地 OCR（`ocr_pages > 0 && !missing_text && missing_ocr_pages.is_empty()`）时，`Snapshot::ocr_complete` 为 `true`，发送阶段直接交付 OCR 文本而不重复附带整份页面 PNG；缺 OCR 或直接附件仍走图片交付；单张图片 `Read` 不受影响。
3. **Windows 原生单文件渲染与 OCR 缓存复用**：`sample::page` 优先复用 `cache/ocr/<digest>/pXXXX_dpi150.png`，其次在 Windows 上通过内置 `Windows.Data.Pdf.PdfDocument`（零外部 `pdfium.dll` / `dc-ocr-worker.exe` 依赖）渲染 PNG，失败后再回退外部渲染器。

验证命令：

### I64. `/orchestration` 面板、Checkpoint 双角色协作与 Glob 按需遍历

改动范围：`crates/runtime/src/orchestration/checkpoint/`、`crates/runtime/src/native_engine/{delegation,engine_core}.rs`、`crates/runtime/src/native_engine/tool_loop/`、`crates/runtime/src/super_agent/role.rs`、`crates/cli/src/orchestration_panel.rs`、`crates/runtime/src/tools/search.rs`。桌面端多代理编排移到 `crates/runtime/src/workflow/`，行为不变。

1. **面板**：`/orchestration` 取代 `/role`，三项为 Off、Super Agent、Checkpoint。Super Agent 成员设置从 `/config` 移入此处，`dcl config set superAgent.agents.*` 仍可用。检查模型行 `◂ [模型] ▸` 与强度滑块、模型列表过滤、Ctrl+S、Ctrl+U、Esc 放弃修改，60、80、160 列不换行。
2. **两个角色**：在同一个会话中轮流工作，见 I81。权限规则和沙箱照常生效。
3. **检查点**：按 Operator 模型调用计数，等当前工具批次结束再切换。
4. **验收**：缺少任一标准的证据，或宿主运行的检查命令返回非 0，都不能通过。命令失败时证据要给出退出码和输出，不显示原始 JSON。
5. **暂停**：默认不限调用次数；连续两次无进展，或用完用户设定的次数后暂停。同一轮内不能继续也不能另开任务，重启进程后用户发话才继续。
6. **Glob**：只进入模式可能匹配的目录。在大工作区执行 `docs/*.md` 不得遍历其他目录；`**`、花括号和绝对路径模式的结果不变。

验证命令：

### I65. Browser 与命令行 `dsb` 共用任务、Vault 技能提醒与合并步骤

> 2026-12-29：dcl 已移除 dsb 后端，Browser 只用内置原生浏览器。本节中依赖 dsb 的步骤只作历史记录，对应检查见 [Browser 文档](browser-tool.md) 的真机测试。


改动范围：`crates/runtime/src/tools/browser/`、`crates/runtime/src/tools/{mod,background_shell,brush_shell}.rs`、`crates/runtime/src/native_engine/tool_loop/vault.rs`、`crates/runtime/src/prompt/code.md`、内置 `dc-vault` 技能。

1. **同一任务**：会话的 brush、系统 Bash、后台命令和 Monitor 都带 `DSB_TASK_ID`，值与 Browser 工具的任务相同，首次使用 Browser 之前也如此。先用 shell `dsb` 打开命名资料，再用 Browser 工具，应直接在同一页面执行，不报 `BROWSER_CONFIG_CONFLICT`。
2. **宿主绑定优先**：启动 dcl 前已设置的 `DSB_TASK_ID` 不变。从会话 shell 里再启动的 dcl 使用自己的任务，不沿用外层的。
3. **Vault 技能**：没有加载 `dc-vault` 就执行 `dc-vault` 或在 Browser `args` 里用 `vault://` 时，下一次请求带一条加载提醒，整个会话只提醒一次；用户停用该技能后不提醒。
4. **合并步骤**：Browser 工具说明要求先一次看全控件，再把可预料的步骤写进一段脚本。
5. **共用服务**：停止或重启不是本会话启动的 dsb 服务会报 `PROTECTED_BROWSER_SERVICE`；`--yolo` 且处于 bypass 模式时全部放行（含 `--force` 和 `wipe-profile`）。`dsb server restart --help` 在任何模式下都不拦。

### I65a. `--yolo` 下推送不再提问

改动范围：`crates/runtime/src/native_engine/tool_loop/setup.rs`。

1. 用 `dcl --yolo` 打开一个本地分支比上游多出几个旧提交的仓库，输入“提交并推送”。应直接推送当前分支，不弹选择题；最后的说明要提到一并推送的旧提交。
2. 不要求推送时，不得自行推送；没有明确要求时不得强制推送。
3. 普通权限模式的行为不变。

### I65b. 后台 Worker 中也能完成登录

改动范围：`tool_loop/vault.rs`、`tool_loop/turn.rs`、`tools/login_links.rs` 的调用方。

1. 数据目录已有 Vault，会话在 Worker 中运行。要求“登录某 CLI，邮箱在 dsb 的 X profile 里”。模型应运行 CLI 的登录命令、在 `Browser` 中打开授权页、从邮箱取验证码并填入，不得以“Worker 不能处理凭证”为由拒绝。
2. 验证码、链接和令牌不出现在回复中。只有 CAPTCHA、手机确认和未知密码才请用户处理。
3. `vault://` 引用和 `dc-vault` 在 Worker 中仍不可用，并给出原因。

### I65c. 远程项目中选择机器

改动范围：`tool_loop/remote.rs`、`remote_project/mod.rs`、`tools/browser/`。

1. 用 `dcl --ssh 主机:目录` 打开项目。`Read`、`Glob`、`Grep` 带 `host:"local"` 和绝对路径时读本机文件，不带时读远程文件；一次 `searches` 或 `files` 可同时查两台机器。
2. 远程找不到路径时，报错写明远程主机名。本机项目的工具定义中没有 `host`。
3. 远程装有 dsb 时，`Browser` 带 `host:"remote"` 能打开该主机的 `http://127.0.0.1:端口` 页面并返回截图，与该主机 Bash 中的 `dsb` 使用同一任务。
4. 带 `vault://`、`saveToVault` 或登录链接的远程调用被拒绝，脚本不发送。

### I65d. 提醒不随每条消息重复

改动范围：`tool_loop/todo_reminder.rs`、`tool_loop/vault.rs`、`tool_loop/rendering.rs`。

1. 让模型建立三项待办并只完成一项，再连发两条短消息。请求中不得出现 `Active session todo list`。
2. 每连续 12 次带工具调用的请求（可跨多条消息）没有更新待办，出现一次 `has not been updated for`。一次请求并行调用多个工具只算一次。
3. 在隔离的交互终端里用 `Browser` 打开本地测试页，记下 `/browser status` 和页面上的随机标记。让 `Read` 读入含 `Task binding:` 的文本，连发两条消息。请求中除读到的原文外不应有绑定提示。空闲超过 600 秒，再用 `ensure_page:false` 核对标记。通过 `/vault` 解锁空的测试库，下一条直接输入仍应读到原标记，不应抢锁、重开页面或把权限交给 Worker。
4. 已有 Vault 的 Worker 会话中，普通消息不带密码库提醒；模型调用 `dc-vault` 时才得到 `VAULT_WORKER_ROUTE`。
5. 执行 `/compact` 后再发一条消息，未完成的待办出现一次，不补发常规浏览器状态。另一进程确实持锁时，`/browser status` 应报告页面状态未知；调用报 `BROWSER_OWNED_ELSEWHERE`，不另发等待提醒，也不重放。

### I65e. Worker 中的密码库说明、同名 profile 与脚本记录

改动范围：`native_engine/skill_tool.rs`、`tools/browser/http.rs`、`native_engine/toolscript_bridge.rs`。

1. Worker 会话中让模型加载 `dc-vault`。只有本地终端直接提交且确认锁定或未配置时，分别提示 `VAULT_LOCKED` 或 `VAULT_NOT_CONFIGURED`。没有前台提示的 Worker 返回 `VAULT_UNAUTHORIZED_CONTEXT`，不要求解锁；三者都拿不到凭据。解锁后直接发“继续”，核对页面标记、凭据查询和提交次数，不重放。
2. 用 `Browser` 的 `profile:"NAME"` 打开页面后，再次带同一个 `profile` 调用应成功；换成另一个名字应被拒绝，页面保持打开。
3. 用 ToolScript 读取含随机密钥的文件并写到别处。写入内容完整，会话记录和界面中的内部调用只显示 `[REDACTED]`。
4. 隔离测试库中用内置 Browser 打开可信 HTTPS 模拟站，聚焦空的单个验证码框。空闲时输入 `/otp`，检查两个来源、掩码、Esc 取消、切换焦点后拒填、确认只填一次而不按回车。检查普通聊天、模型请求和历史不含测试码。HTTP、分格框、排队输入、`/otp 参数` 均不得填写。

### I66. `!` 命令边运行边显示输出

改动范围：`crates/cli/src/shell_mode.rs`、`crates/runtime/src/tools/brush_shell.rs`。

1. 在终端分别用 brush 和系统 bash 执行 `! echo https://example.org; sleep 600`。网址应立即显示，安静超过 1 秒后出现 `Running… Ctrl+C to stop`，有新输出时该提示消失。
2. 按 Ctrl+C 后显示 `Interrupted` 并回到输入框。已有输出保留在屏幕和会话中，会话里的 stderr 以 `[Interrupted by user]` 结尾，不残留 `sleep` 进程。
3. 没有换行的提示（如 `printf 'Code: '`）短暂停顿后也要显示。命令返回非 0 时显示 `Exit code N`。命令不设时限。

### I67. 只读 Shell 判断识别引号

改动范围：`crates/runtime/src/permissions/shell_read_only.rs`、`native_engine/tool_loop/dispatch.rs`。影响 explore、plan 等只读代理，ask 模式的免审批判断和并行执行判断。

1. 引号内的 `|`、`;`、`>`、`{}` 是普通文字：`ls src && rg -n "a|b" src -g "*.rs" | head` 判为只读。
2. 引号不能掩盖写入或执行：`$(…)`、反引号、`rg --pre`、`git -c`、`git diff --output`、`sort -o`、`uniq 输入 输出` 不算只读。
3. 拒绝时写明是哪一段命令不符合。
4. 只读代理可用 `codegraph explore/node/callers/callees/impact` 和相对路径 `--file` 查询现有索引；建索引、同步、指定其他项目、未知参数和管道写入仍拒绝。查询不改变普通会话的审批和并行判断。

### I68. 使用 Vault 的 Browser 脚本说明失败位置

改动范围：`crates/runtime/src/tools/browser/mod.rs`、`dc-vault` 技能，配合 dsb 的 `cause`、`failedStep.reason`。

1. 脚本失败时返回行号、方法名和固定说明，例如 `Failed: line 3, in press(), …` 或 `Failed: URL is not defined in scripts`。错误原文、调用栈、日志、截图和页面状态仍不返回，名称只在脚本原文中出现过时才返回。
2. 脚本成功时说明结果已隐藏，并提示另用一次不带 Vault 参数的调用检查页面。
3. 已有用命名 profile 打开的浏览器时，未绑定任务直接发送页面代码，应在该浏览器中打开页签，不报 `BROWSER_CONFIG_CONFLICT`。

### I69. 状态栏显示 Checkpoint

改动范围：`crates/cli/src/session_commands.rs`。

1. `/orchestration checkpoint` 后，状态栏的模型段立即变为 `Checkpoint Supervisor模型 [强度] Operator模型 [强度]`，Operator 没有单独设置时显示会话的模型和强度。重启并恢复会话后仍显示。
2. `/orchestration off` 后立即恢复为 `模型 [强度]`。`model` 与 `model-with-reasoning` 两种显示项都适用。

### I70. 运行中的调用用闪烁圆点表示

改动范围：`crates/cli/src/terminal/live.rs`。

1. 执行 `sleep 10`，标题前的灰色 `●` 约每 0.6 秒亮灭一次，文字和输入框不移动。完成后固定为绿色 `●`，失败为红色。
2. 紧凑全屏、普通模式和向上滚动的历史视图都会闪烁。圆点熄灭时点击标题仍能展开命令。
3. 保存的记录和复制的正文不受闪烁影响。
4. 点击 `(click to expand)` 展开完整命令，点击另一条或收起，切换 `click to show output`；

### I71. 登录时的邮箱验证由模型完成

改动范围：`dc-vault` 技能、`crates/runtime/src/prompt/persistent-mode.md`。

1. 用户已提供邮箱登录信息时，模型核对发件人、网站和时间后自己点击验证链接或填写邮件验证码，过期则重发一次，不请用户代点。
2. 验证器应用、短信、安全密钥和人机验证仍请用户处理。接受条款、付款等仍按已有授权判断。
3. 报名表要用户提供姓名、资格声明和条款同意时，先看完各步骤，合并成一次提问。已授权的步骤不再列入。

### I72. 中途发来的消息不会取代前一个问题

改动范围：`crates/runtime/src/native_engine/tool_loop/{rendering,openai,anthropic}.rs`。

1. 模型执行命令时再发一个问题。下一次请求在这条消息后附一段系统提醒，说明前一个请求还没答完，界面只显示用户原话。最终回答包含两个问题的答案。
2. 中途消息要求取消或改做别的事时，以新要求为准。
3. 提醒只出现一次。恢复会话后原样重放，之前发过的请求内容不变。回合结束后才执行的普通消息不带提醒。

### I74. 登录一次走到验证码，验证码自己处理

改动范围：`dc-vault` 技能、`crates/runtime/src/prompt/persistent-mode.md`、`crates/runtime/src/tools/browser/{mod.rs,sign_in.js}`，配合 dsb 技能。

1. 使用 Vault 的 Browser 调用在结果后附一行固定的 `Page now: …`，说明页面接下来要什么：账号、密码、验证码（邮箱、手机或验证器）、人机验证、登录信息被拒、操作过于频繁，或已没有登录框。网页文字、地址和输入值都不返回。读取失败时仍按原脚本的结果返回。
2. 被遮住的密码框不算可填；有弹窗时只看弹窗内的输入框。
3. 网站等邮件验证码且邮箱可用时，模型打开邮箱取码，不改用密码登录。
4. 用户在对话里发来一次性验证码时，模型立即填入当前页面，不要求重发、自己输入或存进 Vault。

### I75. 手机照片按原图接收

改动范围：`crates/runtime/src/runtime_user_content.rs`、`crates/app-server/src/lib.rs`、`crates/ocr-protocol/src/lib.rs`。

1. 用户消息中的 PNG、JPEG、WebP 每张最多 20 MiB，会话保存原图；发给模型的请求仍由 `image_context` 缩小。
2. GIF 不缩小，超过 5 MiB 时拒绝并说明原因。工具结果和 `Read` 的图片上限仍是 5 MiB。
3. app-server 收到不支持的输入类型时返回错误，不丢掉该项后继续执行。
4. 手工：向 `dcl app-server` 发送约 6 MiB 的照片，请求记录中的图片长边不超过 1568 像素，会话库中仍是原图。

### I76. 历史会话按原顺序返回思考

改动范围：`crates/headless/src/lib.rs`、`crates/cli/src/headless.rs`、`crates/{app-server,acp}/src/lib.rs`。

1. app-server 的 `thread/read`、`thread/turns/list`、`thread/resume` 和 ACP 的会话回放按每次模型请求拆分思考，放在它引出的工具调用之前；最后一次请求的思考放在正文之前。
2. 顺序取自会话库已有的请求记录，不新增字段。没有请求记录的消息仍返回一整块思考。

### I77. 离开会话后可以再次打开

改动范围：`crates/app-server/src/lib.rs`、`crates/runtime/src/db/{transcript.rs,session_store/conversations.rs}`。

1. `thread/unsubscribe` 后发 `thread/closed`；有回合在运行时，回合结束后再发。未加载的线程返回 `notLoaded`。ds-harness-remote 0.6.6 起会等这个通知，收不到就一直拒绝打开该会话。
2. 关闭后线程状态为 `notLoaded`，再次打开时保留模型、审批和沙箱设置；子进程仍按空闲时间关闭。
3. app-server 和 ACP 读取历史时不加载请求快照，打开长会话不会占用数百 MB 内存。

### I78. Checkpoint 的 session model 是会话原来的模型

改动范围：`crates/cli/src/{orchestration_panel.rs,session_commands.rs}`、`crates/runtime/src/orchestration/checkpoint/{config.rs,run.rs}`。

1. 启用 Checkpoint 时会话换成 Supervisor 的模型，同时记住原来的模型和强度。Operator 设为 `session model` 时使用原来的模型，状态栏显示的与实际请求一致。
2. 再次启用或改换 Supervisor 时，记住的仍是最初的模型。关闭 Checkpoint 后恢复原来的模型和强度。

### I79. app-server 的目标（goal）

改动范围：`crates/app-server/src/lib.rs`、`crates/headless/src/lib.rs`、`crates/cli/src/{headless.rs,sdk.rs,sdk_input.rs,session_commands.rs,session.rs}`、`crates/runtime/src/services/session_goals.rs`。

1. `thread/goal/set` 设目标后，空闲的线程立即开始一个回合；有回合在运行时，该回合结束后按新目标检查。目标与终端里的 `/goal` 是同一份数据。
2. 每个回合完成后检查目标。没达成就自动开始下一回合，达成或受阻就停下。状态变化发 `thread/goal/updated`，清除发 `thread/goal/cleared`。
3. 暂停、中断或回合失败后不再续跑，状态为 `paused`；`status: active` 继续。检查期间发来的消息先执行。连续 8 次检查仍未达成时自动暂停。
4. 自动续跑的回合不显示用户消息。

### I80. Checkpoint 的编号和角色

改动范围：`crates/cli/src/terminal/{live.rs,tool_view.rs}`、`crates/cli/src/{repl,session,worker_frontend}.rs`、`crates/cli/src/repl/default_history.rs`。

1. 调用按先后顺序共用一个序号，编号后写角色，例如 `#12 Supervisor OperatorStart`、`#13 Operator Bash`。思考显示为 `Operator thought for 3s`。
2. 重新打开会话后编号和角色相同。没有启用 Checkpoint 的回合不显示角色。
3. `stream-json` 在每轮开始和每次切换时输出 `{"type":"checkpoint_role","role":"operator"}` 或 `"supervisor"`。

### I81. Checkpoint 的两个模型共用一个上下文

改动范围：`crates/runtime/src/orchestration/checkpoint/`、`crates/runtime/src/native_engine/{engine_core,delegation,history_replay}.rs`、`crates/runtime/src/native_engine/tool_loop/`、`crates/runtime/src/services/compaction/native.rs`。

1. 两个模型的系统提示词和工具表逐字相同，后一个请求的消息以前一个请求的消息开头。Supervisor 读过的内容 Operator 直接可见，反之亦然。
2. `OperatorStart`、`OperatorCheck` 的继续和纠偏结论在下一次模型请求前切换到 Operator。用完约定次数，或 Operator 停下报告时，加一条带改动摘要的说明并切回 Supervisor。Operator 调用这两个工具会被拒绝。
3. `Check every` 设为 `off`（`callsPerCheck: null`）时中途不检查，只在 Operator 停下或用完预算时切回 Supervisor。
4. 两个模型可以用不同协议。推理强度、输出上限各按自己的设置，上下文窗口取较小值。
5. 压缩只产生文字摘要，不用只有一个模型能读的原生压缩。压缩后补发任务和当前角色。
6. 回合中断时保存已用次数，下一轮由 Supervisor 接手。子代理的提示词不含两个角色的说明。
7. 新会话的编辑工具按 Operator 的模型选择。

### I82. 连接中断后目标自动重试

改动范围：`crates/cli/src/session/turn_loop.rs`、`crates/cli/src/session_commands.rs`。

1. Vault 已解锁（回合在终端进程内运行）时设一个目标，用本地服务让一次请求在输出正文后断开且重连也失败。终端应提示 `Goal still active: transient connection failure. Retrying in …s (1/3)`，到时自动继续，不停在 `Goal paused`。
2. 等待期间输入的文字应出现在下一次输入框中；按 Esc 或 Ctrl+C 立即结束等待，并提示 `Goal paused`。
3. 管道输入和读屏模式仍直接暂停。

## 本机仓库列表（2026-12-18）

改动范围：`crates/runtime/src/tools/repositories.rs`、`crates/runtime/src/prompt/repositories.md`、`crates/cli/src/repository_commands.rs`。列表存于 `<data_dir>/data/repositories.sqlite`，只有路径和去掉凭据的远程地址；分支、远程和是否存在都在显示时重新读磁盘。

1. `dc-repos TEXT` 在内置 Brush 和系统 shell 中结果相同，可按名称、路径或 clone 地址查找，SSH 与 HTTPS 地址视为同一仓库。找不到时先扫描最多 5 秒，仍没有则退出码为 1。
2. 已有本地仓库时，`git clone` 或 `gh repo clone` 第一次不执行，并返回本地路径；同一会话再次执行则放行。引号、here-document、`ssh` 参数里的 `git clone` 和克隆到临时目录的命令不受影响。
3. Bash 结束后记录当前目录、命令中 `cd DIR` 与 `git -C DIR` 指向的仓库，以及新克隆的仓库。距上次扫描超过 6 小时才在后台重扫；临时数据目录不扫描。
4. 远程地址中的用户名、密码和查询参数不写入数据库，也不显示。
5. `/repos` 列出仓库；`scan`、`add DIR`、`ignore DIR`、`forget DIR` 分别扫描、添加目录、忽略目录和取消选择。更靠近仓库的选择优先。
6. `/config` 的 Repository index 默认开启；关闭后提示词没有 `# Local repositories`，`dc-repos` 报告已关闭，`git clone` 不再拦截。

## Vault 与 SSH、部署记录提醒、模型提示（2026-12-18）

改动范围：`crates/vault/src/references.rs`、`crates/runtime/src/tools/ssh.rs`、`crates/runtime/src/tools/ssh/shared.rs`、`crates/runtime/src/native_engine/tool_loop/deploy_record.rs`、`crates/runtime/src/services/model_tips.rs`。

1. 引用 `username`、`user`、`login`、`email`、`host`、`port` 字段后，输出不遮盖这些值；`password`、`token` 等其他字段仍显示为 `[REDACTED]`。
2. `SSH` 的 `save` 接受 `vault://name/field` 作为用户名和密码，只存引用，列表的 `auth` 显示引用。`run` 时才解析；没有 Vault 权限时不执行，并提示用 `/vault` 解锁。
3. Linux 和 macOS 上，同一登录的连续或并行命令只登录一次，闲置 120 秒后断开。登录被拒绝时只尝试一次。`new_connection: true` 重新登录。控制套接字所在目录权限为 0700，文件名不含密码信息。
4. 一轮中在远程主机装了软件，或在任一主机启用、部署了服务，而没有写 `memory/deploy/` 时，收尾前提醒一次。只查看状态、单独重启、本机安装软件包不提醒。关闭 Deployment memory 后不提醒。
5. `model_tips` 只出现在名单内模型的第一条消息中。`/model-tips` 和 `dcl config set model_tips.enabled|models` 可修改。
6. 替换已安装的 `dcl` 后 Vault 自动锁定，这是有意的设计。此时前台查询报告没有权限，并说明更新或重启电脑后需要重新解锁。

## Node 加载 Playwright（2026-12-18）

改动范围：`crates/runtime/src/tools/node.rs`、`crates/runtime/src/tools/node/playwright.rs`。

1. `Node` 能加载这个 Node.js 的全局包，排在项目自己的包之后。
2. 加载 `playwright-core`、`playwright` 或 `@playwright/test` 失败时，结果的 `hint` 给出安装命令，以及本机 Chrome 或 Chromium 的路径。其他模块缺失时没有 `hint`。
3. 工具说明不写本机是否已安装，只要求直接 `require`。

## 流畅度（2026-12-19）

| 行为 | 测试 |
| --- | --- |

手工检查：用本地模拟服务每 20 ms 发一个词，屏幕更新间隔的中位数应在 30 ms 以内；第二轮起，按下回车到发出请求应在 200 ms 以内。

## Ctrl+R 提示词搜索

修改 `crates/cli/src/terminal/prompt_search.rs`、`terminal/editor.rs` 或 `terminal/live.rs` 的 `Ctrl+R`，或会话库的 `sent_prompts`、`sessions_in`、`glance` 后：

- 手动：在有数百个会话的数据目录按 `Ctrl+R`，面板应立即出现，标题在读完前显示 `loading…`；改变终端宽度，不足 100 列时不显示右侧预览。

## app-server 的思考强度与权限模式

改动范围：`crates/app-server/src/lib.rs`、`crates/headless/src/lib.rs`、`crates/cli/src/headless.rs`、`crates/cli/src/config.rs`。

1. `model/list` 中每个模型只列自己支持的思考强度；关闭思考的模型为空列表。默认强度换算成该模型支持的级别。
2. 新线程没有指定强度时使用保存的默认强度，模型请求中也是这个值；之后修改默认值，已有线程不变。只改强度、不同时改模型也要生效，服务重启后保留，传 `default` 换回默认值。
3. `permissionMode/list` 列出六种模式。`permissionMode` 可在新建、恢复、复制线程、修改设置和开始回合时传入，响应和 `thread/settings/updated` 返回实际生效的模式。未知模式报错且不改设置。
4. 手工：以 `plan` 模式让模型写计划并批准，`thread/resume` 返回批准后的模式，下一轮可以修改文件。

自动回归：`app_server_offers_efforts_and_modes_and_applies_the_chosen_ones`、`each_model_lists_its_own_efforts`、`planning_tools_report_the_mode_they_leave_behind`、`catalog_lists_enabled_text_models_of_enabled_providers`。

## 终端语音对话（`/voice`）

需要麦克风、扬声器，以及已启用的 OpenAI 或 DeepSeek 官方接口供应商。真实服务会产生费用。

- `/voice`：状态栏出现 `voice on`。说一句话，停顿后文字进入会话，回答逐句朗读，代码块不朗读。
- 不戴耳机时让 dcl 朗读较长的回答：它的声音不会被当作您说的话，也不会自己打断自己。
- 朗读时开口说话：立即停声，新的话得到回答。按 `Esc` 同样停声。
- 工具运行中说话：内容在当前步骤后送达。需要审批时仍用键盘确认。
- `/voice cedar` 换声音，重启后 `/voice` 仍使用它；`/voice off` 后麦克风指示消失。
- 拔下正在使用的耳机：改用默认设备，或显示原因并关闭。
- 系统禁止访问麦克风：几秒后提示检查隐私设置。
