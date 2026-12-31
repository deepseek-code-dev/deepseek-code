# dcd 回归测试清单

修改 `src/`、`src-tauri/` 后，agent 必须读取本文，确认改动没有影响其他功能。改到共用的 `crates/core` 或 `crates/runtime` 时，同时执行 `docs/cli-regression-tests.md`。

## 必跑命令

```bash
git diff --check
npx tsc --noEmit
npm run test:run
cargo check --locked -p deepseek-code-desktop --all-targets
```

## 启动真实应用

没有显示器的 Linux 上，用 Xvnc 提供虚拟显示，再用独立的主目录启动，不影响真实数据：

```bash
Xvnc :19 -geometry 1400x900 -depth 24 -SecurityTypes None -localhost &
export DISPLAY=:19 HOME=<测试目录>/home RUSTUP_HOME=<原 rustup 目录> CARGO_HOME=<原 cargo 目录>
npm run tauri -- dev
```

就绪标志是 `http://127.0.0.1:30085/api/system-status` 返回 JSON。之后可以用 deepseek-browser-use 打开 `http://127.0.0.1:5200` 操作页面，开发模式的请求由同源代理转发到 Bridge。没有 Bridge 替代接口的原生文件操作仍需在桌面窗口验证，详见 `deepseek-code-docs` 的“浏览器调试”。

Vite 默认只绑定 `127.0.0.1`。需要从另一台机器打开界面时，用 `TAURI_DEV_HOST=<本机局域网 IP> npm run dev`（PowerShell 先 `$env:TAURI_DEV_HOST='<IP>'`），或 `npm run dev -- --host <IP>`；也可以绑定 `0.0.0.0`，再用实际 IP 访问。HMR 跟随页面主机，远程页面应能看到热更新；绑定 `0.0.0.0` 时不要把它写成 HMR 主机。`/api` 代理会注入本机 Bridge 的密钥，守卫只接受回环地址和 IP 直连（拒绝域名 Host，防止 DNS rebinding），因此只在自己信任的网络上开放该端口。Windows 防火墙首次会询问，需放行 5200 与 5201。

## 场景

### 头像菜单、等待状态与轨迹

1. 在头像 → Usage 连续切换 7、30、90 天，比较加载前、加载中、加载后的弹窗与三个按钮边界；位置和尺寸均不变，旧响应不覆盖新选择。统计按 UTC 含今天的 N 天，今日卡等于当天上报的输入加输出；无工具、错误上报时不显示为零。
2. 在头像 → Settings → Customize 打开 Prompts，再直接切换到 General。设置导航始终可用，不离开设置路由；独立自定义入口仍能返回。
3. 让本地模型不发推理，延迟首字，调用工具后再延迟输出正文。聊天和阅读模式发送后及工具等待时，小 Logo 连续旋转；开启系统“减少动态效果”时，每半秒转一格。对照不同帧确认角度变化。正文开始后不重复显示等待文字，完成、停止或失败后清除；有实际推理时才显示思考状态。
4. 在有记忆和 Git 的项目对照本地模型请求与 Trajectory：初始系统提示、首个 user/assistant、真实问题前的记忆与 Git 属于启动上下文，标明缓存还原，不算作对话轮次。刷新后结果一致。再检查空 Git 缓存、切换会话、同题首次失败后重发及 WebSearch 搜索模型请求；后者有独立指标但不是新一轮。

### 远程文件夹（SSH）

自动检查：`npx vitest run src/features/project/FolderPicker.test.tsx`；`cargo test --locked -p deepseek-code-runtime --lib -- remote_project::`。以下需要一台已安装 `dcl` 的真实 Linux 主机：

1. 新建项目，点“远程文件夹（SSH）”。打开后光标就在主机输入框，可只用键盘完成连接。未登录过的主机先显示密钥，关闭窗口不登录；接受后列出主目录，可进入子目录、返回上一级、显示隐藏文件夹。主机不可达或登录失败时显示原因，窗口不关闭。
2. 选中后项目里显示 `主机:/目录`，信任对话框也显示它而不是本机目录；编辑项目时仍显示远程名称。首页的输入框上方显示主机名，不显示“本地”、分支和 worktree 选项；对话页同样显示主机名，菜单里的文件管理器和系统终端禁用。侧栏的项目卡片显示 `主机:/目录`，不能打开本机空目录。
3. 发送让模型运行 `hostname` 的消息，结果来自远程。文件树、文件预览、全文搜索和 Git 更改与远程一致；双击文件只显示内容，没有报错；“打开”及其菜单全部禁用，不打开本机空目录。
4. 右侧“终端”标签直接打开远程目录里的登录 Shell，标签名为 `主机: 目录`；`hostname; pwd` 来自远程。关闭标签后主机上不留该 Shell。本机项目的终端仍在本机。
5. 远程没有 `dcl` 时提示先安装，不会上传 Desktop 自己的程序。多账号服务器的账号请求 `/api/filesystem/remote` 返回 403。

### 每个对话的权限模式

自动检查：`npx vitest run src/components/PermissionModeSelector.test.tsx src/components/ComposerAccessibleNames.test.tsx`；`cargo test --locked -p deepseek-code-runtime --lib -- session_permission_mode permissions::`；`cargo test --locked -p deepseek-code-server --lib -- permission_mode`。

1. 对话甲选“询问权限”，对话乙保持“自动权限”。来回切换，各自显示自己的模式；重启应用后仍然如此，甲运行 `echo x > a.txt` 时会询问，乙不受影响。
2. 新对话使用设置里的默认模式；发送前改动只影响这个新对话。从侧栏或项目页直接新建的对话总是用默认模式，不沿用当前打开的对话。已有对话保存过的模式优先于启动参数，包括 `--dangerously-skip-permissions`；定时任务从应用的默认模式开始。
3. 甲正在等待确认时切到乙并修改乙的模式，甲的确认仍然有效。后台对话批准计划后，当前显示的对话模式不变。
4. 拒绝一条命令：记录显示灰色的“已被你拒绝”，不显示红点，也不计入失败数；真正执行失败的命令仍显示红色“失败”。

### 思考强度与 Windows 黑窗口

1. 自动检查：`npx vitest run src/features/model-catalog/effort.test.ts`；`cargo test --locked -p deepseek-code-runtime --lib -- effort::`。目录里没有的 GPT-6 新版本（如 `gpt-6.3-astra`）按同系列处理，思考强度为“关闭”时发送 `low` 而不是 `none`，不返回 400。
2. 自动检查：`cargo test --locked -p deepseek-code-runtime --test hidden_windows`，它检查源码里在 Windows 上启动的后台程序都隐藏了窗口。仍需在真实 Windows 上看一遍：打开 Git 项目、新建对话、发送消息、运行命令、启动 stdio MCP 服务，全程没有黑窗口闪现。
3. 对话空闲时每 30 秒刷新一次 Git 状态，运行中每 5 秒一次；回合结束或窗口重新获得焦点时立即刷新。

### 不使用子进程

1. 自动检查：`npx vitest run src/features/rightSidebar`。
2. 用 `DEEPSEEK_CODE_NO_SUBPROCESS=1` 启动 Desktop（iOS 上固定如此）：右侧栏没有终端，项目对话没有 Git 栏和 Git 设置，也没有反复出现的 Git 错误；让模型新建一个文件，能正常写入；让它用 Bash 运行 `ls | wc -l`，正常得到结果；运行 `git status`，返回找不到命令。去掉变量重启后终端和 Git 栏恢复。

### iOS

改动 `src-tauri/`、移动端入口、`crates/embedded-python`、`scripts/embed-ios-python.sh`、`crates/runtime/src/tools/{brush_shell,shell_commands}` 或 Tauri 版本后，在 Mac 上执行：

1. 准备：`rustup target add aarch64-apple-ios aarch64-apple-ios-sim`、`rustup component add llvm-tools`（Xcode 27 需要，缺少时链接报 Swift 符号未定义）、`npm ci`、`npx tauri ios init --ci --skip-targets-install`。生成的 `src-tauri/gen/apple` 不提交；`npx tauri icon src-tauri/icons/icon.png` 会顺带改写其他平台的图标，这些改动也不要提交。`src-tauri/ios-project.yml` 是 Tauri 自带的工程模板加上“Embed Python”步骤，升级 Tauri CLI 时要对照新版模板；它只在 `ios init` 时读取，已有的 `gen/apple` 要删掉重新生成。首次构建会下载 Python，下载慢时可用 `PYTHON_IOS_URL` 指定镜像。
2. 编译：`cargo check --locked -p deepseek-code-desktop --lib --target aarch64-apple-ios`；`npx tauri ios build --debug --target aarch64-sim --ci`。
3. 在模拟器安装并启动，用本地模拟模型新建项目对话，批准后依次运行：带管道、循环、函数和 `$(...)` 的脚本；`while :; do echo y; done | head -n 2`（应用不能退出）；`curl` 访问 Mac 上的本地服务；`sed -i` 修改文件并 `rm -r` 目录（结果末尾列出改动的文件）；`git status` 和 `/bin/ls`（报错，应用继续运行）。
   Python：`python3 --version`；运行一个读取文件、带参数并以 3 退出的脚本；`seq 1 5 | python3 -c '…'`；导入 `sqlite3`、`ssl`、`ctypes`、`lzma`、`decimal`（确认扩展模块能加载）；用 `urllib` 访问 HTTPS；`python3 -m pip install requests` 后导入；取消一个死循环后还能再运行；`subprocess` 报错但应用继续运行。电脑上的自动检查见 `crates/embedded-python/tests/run.rs` 开头。
4. 再安装一次同一个应用：系统会更换应用目录，原项目仍在且可以继续对话。自动检查：`cargo test --locked -p deepseek-code-runtime --lib -- container::`。
5. 在带刘海的机型上看首页、展开的侧边栏和设置页：标题栏完整显示在状态栏下方，左上角的菜单按钮能点开侧边栏，底部内容不被主屏幕横条遮挡。首页和对话以外的页面在菜单按钮旁有返回按钮。设置先显示列表，点一项进入单独的页面；供应商再分列表和编辑两页。每次返回只退一级：编辑 → 供应商 → 设置列表 → 进入设置前的页面。标题栏与内容区同底色、没有分隔线，左右两个侧边栏按钮大小一致。侧栏默认没有「首页 / 代码」切换，直接是代码模式；在 设置 → 通用 打开「显示首页」后出现，关闭后回到代码模式，原有首页对话保留。全新安装的手机已有一个可直接使用的「My Project」。
6. 真机另需签名。系统的后台限制、键盘和安全区只能在真机上确认。

### 界面外观

浅色、深色各看一遍，再用中文看一遍：主内容是浮在灰色外壳上的一张面板；桌面首页标题居中，代码模式在标志两侧显示分支线。主机、项目、分支在输入框上方；对话页同样有这一条。输入框聚焦时有清楚的蓝色边框。快捷任务在聊天区宽度至少 680px 时分两列，打开 Files 缩窄聊天区后改为单列；点击只填入草稿，不自动发送。手机标题栏不重复显示标志。深色下 worktree 复选框不是白块。联网搜索提醒只在首页出现，关闭后不再出现。窗口宽 800px 时没有内容被截断或重叠。Windows 和 macOS 的窗口按钮不被面板遮挡。

工具结果：内置的 Read、Glob、Grep、WebSearch、WebFetch、TodoWrite 显示和复制纯文本，不显示 JSON（`npx vitest run src/features/trajectory/toolText.test.tsx`）。让本地模型各调用一次并读一个不存在的文件：工作明细和轨迹都显示正文或失败原因，刷新页面后不变；MCP 工具的结果保持原样。

工具参数：对话里每个工具调用在名称后显示主要参数（`npx vitest run src/features/trajectory/toolArguments.test.tsx`）。让本地模型依次调用 `WebFetch`、批量 `Read`、`Grep`、`ApplyPatch` 和一个 MCP 工具：运行中和完成后该行都显示网址与提示词、文件与行号、搜索内容、被修改的文件；没有参数的工具只显示名称，不出现 `{}`。展开后按名称列出主要参数，复制按钮给出完整参数，“详细”级别另外显示完整 JSON。名称像密码或令牌的 MCP 参数不出现在主要参数里。工具运行中刷新页面，完成后参数仍在。

标题栏：Linux 和 Windows 没有系统标题栏，最小化、最大化、关闭与工具栏在同一行（`npx vitest run src/components/AppTitleBar.test.tsx`）。在真实窗口里拖动空白处可移动，双击空白处最大化再还原，拖边缘可改大小，三个按钮有效，提示文字跟随界面语言；登录页同样有这三个按钮。

空白对话：选中项目后新建对话，中间显示带项目名的欢迎语和建议，点建议会填入输入框；打开有消息的对话时欢迎语不会闪现。

小屏幕：自动检查 `npx vitest run src/__tests__/tauriWindow.test.ts`。在 1280×720 和 1024×600 的屏幕上启动，窗口连同标题栏完整落在任务栏以外的区域，首页可滚动到底，左下角账号可见；在 1920×1080 上仍为 1150×700。

### A. 记忆

1. 侧边栏打开记忆（Memory）：没有会话或可信项目时提示选择范围；选择后列出当前范围的记忆文件和搜索框。
   - 没有会话时可在页面上直接选择项目；“共享记忆”只读列出关于你、所有项目和部署三组，与 `dcl` 使用的文件一致，已在设置中关闭的组有标注。
   - 设置里的 IM 集成先列出全部内置渠道（微信、飞书、Lark、钉钉、Telegram、Slack、Discord、QQ、HuLa）的账号与状态；由其他程序负责时注明程序名。Discord 未配置时显示 `dcl im login discord`，登录后显示账号名，不显示令牌。
   - `dcd`、`dc-server`、`dcl im run` 使用同一数据目录并以任意顺序启动：同一时刻只有一个连接 IM 账号，`dcl im run` 优先；负责的程序退出或被强制结束后，几秒内由另一个接手，不丢失会话绑定。定时任务同样只执行一次。自动检查：`cargo test --locked -p deepseek-code-im --lib -- ownership state`、`cargo test --locked -p deepseek-code-runtime --lib scheduler`。
   - 新会话和已有会话的输入框里按 `/`：菜单贴着输入框弹出，焦点不离开输入框；↑/↓ 移动，Enter/Tab 选中，Esc 关闭，技能列在命令之后。输入完整命令后按 Enter 直接发送。
2. 新建一条记忆，列表出现；编辑后内容更新，版本冲突时提示刷新。
3. 删除前出现确认；取消不删除，确认后消失。
4. 打开“Legacy archive / remote settings”后，旧归档的统计、列表、搜索、编辑和导入导出正常。
5. `dcl memory files --project ID list` 与面板显示一致（同一数据目录时）。
6. 在归档的“记忆设置”里取消“启用长期记忆”，或在终端运行 `dcl config memory off`，两者作用于同一开关：新请求不再包含 `<memory_guidance>` 和 MEMORY.md 索引，memory 目录写入被拒绝；重新开启后恢复。

### B. 提示词与工具（自定义页的两个入口）

待批工具的审批框可用 **Cancel turn** 停止整个回合。用先用 `ToolLoad({"names":["Write"]})` 再调用 `Write` 的本地 mock 验证：
取消后审批框和运行状态结束、目标文件不创建、没有新的模型请求；失败时保留审批框并显示错误。
重启后打开已加载工具的同一会话，直接调用该工具；从真实请求确认加载资格恢复，随后双关该工具并再次强制调用，必须拒绝。
保存成功和保存错误提示都不能随切页进入另一入口，未保存草稿继续保留。
异步反例：在工具页/提示词页保存后保持请求未返回，切到另一页，再分别返回成功/失败；
两种反馈都不能出现在当前页。切走再返回原页也不能复活旧请求反馈；成功保存仍更新负责的配置半区，另一页草稿不丢失。
组件回归在 `AgentCustomization.test.tsx` 使用可控 Promise 覆盖上述 8 种组合，不能用“请求先结束再切页”代替。

1. 自定义页显示六个入口：Skills、MCP、Connectors、Plugins、提示词、工具；概览卡片顺序一致，点击进入对应页面。
2. 提示词页：切换为“完全替换”时编辑框从内置内容开始；清空后不能保存；“恢复为内置内容”可用；页面不显示工具列表。
3. 工具页：内置工具列表完整，“保存”不可用，直到有修改；页面不显示提示词设置。
4. 关闭一个内置工具的“启用”并保存，重新打开页面仍是关闭状态；只关“启用”时模型仍可通过 ToolLoad 加载它。
5. 修改工具说明显示“已修改”，“恢复默认说明”后标记消失。
6. 每个内置工具有“启用”和“按需加载”两个独立开关，改动一个不影响另一个；核心工具显示“默认核心”，但开关可以修改。
7. 只开“按需加载”的非核心工具默认不出现在请求里，模型用 ToolLoad 加载后从下一次请求起可调用；两个都关的工具不能加载或调用。
8. 关闭 `ToolLoad` 的“启用”后出现建议提示，页面不会自动重新打开它。
9. 旧配置：只在 `disabled_tools` 中关闭的内置工具显示为“启用关、按需加载开”；**只在工具页保存**后文件写入 `tool_loading` 并移除该内置名称。只保存提示词时文件里的旧条目不变；非内置条目始终保留。
10. 热变更：模型拿到常驻工具后，在一轮回答进行中把它改为“仅按需加载”，该轮内的后续调用要求先加载；改为两个都关则立即拒绝。
11. 恢复：重开会话后重新发起请求，之前成功加载过的工具仍在请求里；被重复使用或已被消费的调用 ID、出错的结果都不应让工具恢复；被改成两个都关的工具不再出现。
12. 添加自定义工具：Schema 不是 JSON 时报错；与内置工具重名时，保存失败并显示原因。
13. 让模型调用自定义工具：`ask` 模式出现审批，允许后结果来自命令的标准输出，命令失败时错误交给模型。
14. 替换后的提示词生效；恢复内置后回到默认行为。通过使用同一数据目录的 `dcl config set assistant_name "星河 助手"` 改名并重开提示词页，内置预览和下一轮请求应以 `You are 星河 助手,` 开头；已保存的完整替换文本不随改名而改变。
15. 界面语言切换为英文后，入口名称、按钮和表单标签同步变为英文。
16. `customization.json` 损坏时，发消息明确报错。
17. 跨页隔离（两个入口共用一个组件实例，必须连续切换验证）：
   - 提示词页改内容不保存 → 切到工具页关一个工具并保存 → 文件里的 `system_prompt` 仍是原值。
   - 工具页关一个工具不保存 → 切到提示词页保存 → 文件里没有 `tool_loading` 的新条目。
   - 提示词页切到“完全替换”并清空 → 提示词页“保存”不可用，工具页仍可保存。
   - 回到未保存那一页，草稿仍在；保存提示只出现在执行保存的页面。
18. 离开自定义页后重新进入，并关闭测试 Desktop 进程后重新启动：提示词和工具读回各自已保存的值；未保存的工具改动不应落盘。草稿保留仅指提示词与工具入口之间连续切换，不保证离开自定义页或重启后保留。
19. 按需加载后的权限：先加载一个需要审批的工具，拒绝审批时工具不执行且无副作用；审批等待期间取消本轮不会继续请求。
20. 以上 1–19 项须用**本次构建**的 Desktop 与 Bridge 在真实 WebView2 中执行。旧单开关界面的历史验证结果只作为历史记录保留，不能替代本项。
21. Skills 入口的示例技能 skill-creator 显示后端返回的文件树：`SKILL.md`、`scripts/`、`references/`、`license.txt`、`NOTICE.md`；展开 `scripts` 有 `init_skill.py` 和 `quick_validate.py`，打开文件能看到内容。不得出现旧占位或硬编码的 `agents/`、`eval-viewer/` 等不存在的文件。旧数据目录中未修改的占位会被移除，改动过的副本原样保留。
22. 在工作明细和轨迹打开一次 `ToolLoad` 调用。验证其显示为 `ToolLoad(Read, Grep)`，名称较多时显示省略号。对包含 CJK、emoji 或组合字符的被拒绝名称，检查长名称仅在字素边界截断，窄窗中保留右括号并可换行。调用原始参数和结果可查看。组件覆盖见 `trajectory.test.tsx`。

2026-11-07 在 Windows 的真实 Tauri WebView2 中完成 B11、B12（**当时编号**：单开关工具页时代的自定义工具与提示词项，不等同于本清单现在的编号，也不构成双开关页面与加载策略的验收证据）。使用现有 `target/debug/dcd.exe`、当前 Vite 前端源码和独立数据目录，通过 dsb 鼠标点击保存、原生选择框及输入控件操作；同时核对真实后端生成的 `customization.json`。两个方向的隔离、空替换提示词不阻塞工具保存、草稿保留、提示隔离、页面重开和进程重启读回均通过。相关两个组件测试文件共 16 项通过，`npx tsc --noEmit` 通过。本轮未重新构建或替换可执行文件，也未验证模型调用或其他平台。详细记录与 dsb 脚本原位于 `dev-support/deepseek-code/customize-native-20261107/`，已在 2026-11-10 的开发支持目录清理中删除，本轮结论只保留在此处。

### C. 定时任务（设置页，Desktop 或浏览器）

回归 `cargo test --locked -p deepseek-code-runtime --lib task::cron::tests`：周五 9 点之后，周一和工作日预设都应跳过周末。另核对月初、星期日（0 或 7）、两个受限日期字段取并集、`*/2` 与另一日期条件取交集。

1. 创建每分钟运行的 Send Prompt 任务：下一次时间按本地时区显示。
2. 一分钟内任务运行，记录里是模型的真实回答，不是占位文字。
3. 没有可用模型时显示失败和原因，不显示成功。
4. 在 Desktop 或使用服务器所有者令牌时，Webhook 和 System Command 按时真实执行；受工作区限制的账号不能创建这两类任务。
5. 关闭应用错过时间后重新打开：补运行一次，下一次时间回到时间表。
6. 禁用的任务不运行；“立即执行”的结果与定时运行一致。
7. 按 E 节用独立数据目录启动 `dc-server`，从浏览器登录，打开「设置 → 定时任务」。创建每分钟运行的任务，关闭网页但保持服务器运行；再次打开后应看到上次执行状态。编辑名称、禁用、刷新，确认修改仍在；立即执行应更新记录，删除后刷新应不再列出。时间表按服务器本地时区解释。账号模式下，账号的调度器在该账号的数据首次打开时启动。

### D. 基础流程

1. 启动、新建会话、发送消息、流式显示回答。
   - macOS：从 Finder 双击 Release 版 `dcd.app`，不预设可写工作目录。确认窗口保持打开，日志在数据目录的 `diagnostics/logs`；日志目录不可用时用 `desktop_logging_is_optional_when_directory_is_blocked` 验证降级。
   - Home 不选项目，按 Enter 发送首问，直接继续输入追问。长回答生成时跟随到末尾；向上阅读时停留，点「跳到最新消息」恢复。打开 Files、关闭再打开，确认显示会话私有目录而非只读错误；聊天列宽约 318px 时模型、语音和发送同排，模型菜单不越界。
   - HTTP 400 折叠时显示本地化标题和状态码，展开、复制详情再收起，已有回答不丢失。切换中英文复测。
2. 工具审批、中断、恢复会话。审批时只出现一个对话框；在浏览器和手机上点击“允许”后工具照常执行。
   `AskUserQuestion` 的 `multiSelect: true` 提问应显示复选框：先勾选 C、再勾选 A，提交后模型收到 `A, C`；只勾 A 并补充 `also D` 得到 `A, also D`。用空格和 Enter 取消所有勾选，清空补充文字，得到 `The user submitted no choices.`；普通单选题仍只提交最后点击的一项。组件回归：`npm run test:run -- src/features/chat/AskUserDialog.test.tsx`。
3. 项目和工作区切换、文件面板。
   - 桌面窗口：侧栏通顶，Recents 在 Projects 上方；展开、折叠和同时收起两组，标题不应被挤到窗口底部。切到 Code 再返回 Home，从 Recents 重开刚有回复的会话，标题和项目应跟随选中的会话。
   - macOS 原生窗口：红黄绿按钮与侧栏开关垂直居中，展开和收起时都不遮挡；Windows 保留右上角窗口控制。窗口宽 800px 时会话标题、视图切换和右栏标签共用标题行，聊天区没有重复的终端、文件、浏览器按钮。拖动空白处可移动窗口，点击按钮不拖动。
   - 打开右侧栏并拖动分隔条，标签与面板左边界对齐。聊天列宽 460px 时，用户和助手的正文列、页脚相对输入框左右边缘各缩进 12px。进入全视图，分隔条和聊天隐藏；用按钮或 Esc 退出，宽度、聊天草稿和标签不变。关闭右栏或切换会话不保留全视图。
   - 侧栏收起后仍能打开 Tools → Agent worktrees；账户菜单可打开用量和帮助。设置里能打开自定义、IM 集成和 Computer Use。桌面会话标题菜单中的 H5 远程访问直接打开当前会话的对话框，关闭再切换会话不保留旧链接。
4. 模型设置和供应商设置保存。配置里没有写 `supports_vision`/`context_window` 时，供应商页的 Input types 与上下文按内置目录（`src/data/providerCatalog.json`、`src/data/opencodeModels.json`）显示；在页面取消 Image 并保存后，配置写入显式的 `supports_vision:false`，之后不再回退目录值。
5. Skills、MCP、插件页面可以打开和切换。
6. 让模型连续执行 3 条命令、写一句话、再执行 2 条命令：显示 `Ran commands · 3`、正文、`Ran commands · 2`，完成后都收起；执行中的分组展开并实时更新；展开后按顺序列出每次调用，点击行可看输出；深色主题同样清晰。
7. 排队后续消息：回合进行中排队一条消息，回合结束后该消息自动开始执行，队列未进入暂停状态（不出现 409 或“Queued turn failed admission”）。
8. Tauri 原生文件框选图片和文本，分别排队、插话，核对消息中名称、大小、解码后字节与原件相同。登记后删除未缓存的文件应提示失败并保留草稿，不应提交空附件。

### D2. 请求失败诊断（共享 core 路径）

使用本机故障服务配一个独立数据目录，不使用真实密钥。原 `api-failure-audit-20261107/desktop/fixture.py` 已在 2026-11-10 的开发支持目录清理中删除，执行本节前需参考 `crates/cli/tests/diagnostics/api_failure_diagnostics.rs` 与 `crates/runtime/tests/engine_failure/api_failure_*_probe.rs` 中的同类本地 HTTP 场景重建服务。

1. 连接在发送阶段被断开：错误卡片显示失败阶段、类别与实际尝试次数，服务端收到的请求数与之相同；URL 只保留协议、主机和端口。
2. 服务端返回 401 并在正文中回显 `Bearer`、多项 `Cookie`、`Basic` 凭据：卡片只显示认证失败与状态码，页面全文不含这些值，且只发出 1 次请求。
3. Desktop 自身数据库中的请求快照阶段、状态码与次数和卡片一致。
4. 已输出部分正文后断流：已显示内容只出现一次，不重复写入历史；卡片显示流式中断、HTTP 200 与实际尝试次数。
5. 服务端把用户提问回显到 `error.message`：卡片只显示类别与已知错误标识，页面全文不含提问内容。

Desktop D2 验收增加：本地可信 TLS 服务在握手阶段和握手后分别首次返回 BadRecordMac、第二次成功时只显示一份回答；持续失败的卡片与快照次数一致（握手失败为 connect，握手后为 send）；证书失败只尝试一次。已有内容后告警不得重复输出。core 单测不替代这一窗口验收。

### D3. 共享压缩逻辑（与 CLI 相同的 core 路径）

Desktop 的自动压缩、手动压缩和局部摘要都调用 `crates/runtime` 的同一套摘要实现，不需要单独一套断言。改动 `native_engine/generation.rs`、`services/compaction*` 时，先按 `cli-regression-tests.md` 跑回归，并做 `cli-manual-checks.md` 的 L 节，再在桌面窗口确认：

1. 超长会话在轮次开始前自动压缩，界面的进度行依次显示分段、合并层和最终摘要；压缩完成后原请求只继续一次，回答基于摘要而不是整段原文。
2. 手动压缩（输入框上方的压缩入口）显示同一套进度；压缩完成后历史记录仍可回看。
3. 摘要失败时不写入压缩边界：会话保持原样，界面显示失败阶段、预算和“原始历史保留”，重新发送不会重复执行已完成的工具调用。
4. 恢复期间取消（停止当前回复）后历史不变；再次压缩时已完成的分段直接复用，进度显示复用计数。
5. 在隔离数据目录里用本地 mock 保存带唯一值的 Read 结果，再生成省略该值的摘要并继续。新会话请求的工具目录可发现 `ContextSearch`。同一会话压缩后，即使 Desktop 发出的请求没有边界元数据，应用已保存边界后也会提示通过 `ToolLoad` 加载。核对该值首次出现在检索结果里，引用的消息和工具调用 ID 与压缩前的 SQLite 记录一致。关闭两个工具开关后复验提示和调用均不可用。

用 `cargo test --locked -p deepseek-code-desktop --test conversation_generation_bridge` 检查手动压缩接口返回的摘要和计数、进行中回合的 409，以及提供商失败后历史保持原样。用 `npm run test:run -- src/features/compact/manualCompact.test.tsx` 检查对话框与 `/compact` 的焦点参数、刷新及错误提示。 Bridge 测试还覆盖同模型切换提供商、带编码的提供商 ID 与 [1m]、共用准入检查和拼错的请求字段。用 `npm run test:run -- src/components/review-navigation.test.tsx` 检查切换对话或卸载后，旧请求返回的历史、标题、上下文和错误不会覆盖当前对话。

用 `cargo test --locked -p deepseek-code-desktop --test compact_provider_binding_bridge` 验证首次聊天将提供商与模型一起保存、旧会话只使用最近完成回合的提供商。选定的提供商不可用或会话没有可用的绑定记录时，检查接口返回 409，两个提供商都没有收到新的请求。分别通过 CLI 新建、CLI 切换、HTTP 首次聊天和桌面模型选择器建会话，覆盖普通模型 ID 及含 `::` 的原始 ID。检查数据库两列、请求目的地与实际模型 ID，并验证旧格式的前缀与最近回合不一致、有歧义或没有回合证据时的处理。

### D4. 技能目录（共享 core 路径）

Desktop 的模型技能列表和 `Skill` 工具与 CLI 共用 `crates/runtime` 的发现入口，改动 `skills/discovery.rs`、`native_engine/engine_core.rs` 的技能列表或 `native_engine/skill_tool.rs` 时，除 `docs/cli-manual-checks.md` 的 N 节外，在桌面窗口确认：

1. 用独立数据目录启动 Desktop，只在 `<数据目录>/skills/<名称>/SKILL.md` 放一个技能，发送普通请求：模型的 `Available skills` 含该名称。
2. 让模型调用 `Skill`：工具成功，说明中的技能目录是数据目录下的真实路径，引用 `references/...` 可读取。
3. 同名技能放在工作区 `.agents/skills`、`.claude/skills` 和数据目录：按 `.agents` > `.claude` > 数据目录选择，模型列表只出现一项，技能面板/斜杠名称一致；`~/.claude` 不参与发现。
4. `enabled: false` 与 `disable-model-invocation` 的显示和调用行为与 CLI 一致。
5. `<数据目录>/skills/bundled`、`mcp` 中的同名副本不覆盖内置工作流。

运行 `cargo test --locked -p deepseek-code-desktop --test skills_bridge -- --exact superpowers_survive_publication` 验证安装与编辑。离线包安装到空的个人技能目录后，首次发布内置技能应保留原文件。通过 Bridge 安装、编辑并停用该技能，再把内置版本标记改为过期；重新读取时应返回个人技能的修改内容和停用状态。

### D5. 会话分库与 CLI 导出

1. 用独立数据目录启动 Desktop，创建两个会话，各发送不同的消息。核对侧边栏标题、项目和归档状态与 `global.db` 的已发布目录一致，分别打开会话时，历史来自对应的 `sessions/<storage_key>/session.db`。
2. 对同一数据目录运行 `dcl --data-dir <目录> sessions export <id> --output <file>`。逐行解析 JSONL，核对头部会话 ID、incarnation、消息顺序、审批、附件路径和轨迹中的请求。归档后重复导出。流式回答期间导出时，核对已提交片段和运行状态；随后收到的片段应出现在下一次导出。
3. 运行 `cargo test --locked -p deepseek-code-desktop --test conversation_generation_bridge --test input_queue_bridge --test trajectory_persistence` 覆盖 Bridge 的生成、排队和轨迹。运行 `cargo test --locked -p deepseek-code-cli --test sessions_misc session_export::` 校验导出末行计数、SHA-256、文件名冲突和旧库三个文件的哨兵。

### D5a. 内置资源监控（resource_alert）

Desktop 与 CLI 共用 `crates/runtime` 的监控服务。Bridge 在 `src-tauri/src/bridge/routes/chat.rs` 把引擎事件转成 SSE：`{"type":"resource_alert","kind":"cpu|memory|disk","summary":"...","details":"..."}`。前端由 `src/api.ts`、`src/api/chat.ts`、`src/api/conversations.ts` 转发到 `onSystem('resource_alert', summary, parsed)`；`src/features/streaming/createStreamCallbacks.ts` 的 `onSystemEvents` 与 `onSystemEventsLight` 调用 `onResourceAlert`，`MainContent` 以底部警告 toast 显示 `System resource warning: <summary>`（8 秒后自动消失），不改写流式正文、工具步骤或加载状态。

1. 在隔离数据目录压低阈值（配置见 `cli-manual-checks.md` 的 I43），用真实 Desktop 窗口发送消息：Bridge SSE 出现 `resource_alert`，界面显示非阻塞警告；连续告警不打断回答，空或缺失 `summary` 不显示。
2. 恢复会话、EnterWorktree/ExitWorktree 后再次触发磁盘告警：`details` 中的目标工作区跟随当前工作区，恢复前已过期的告警不再显示。
3. 自动检查：

   ```bash
   npx tsc --noEmit
   npm run test:run
   cargo check --locked -p deepseek-code-desktop --all-targets
   ```

   `src/features/streaming/resourceAlert.test.ts` 覆盖两条 `onSystemEvents` 路径的告警分发、空/缺失 `summary`、非活动会话，以及流式正文和工具状态保持不变。本轮的 Desktop/WebView 手工场景未运行。

### D5b. 自动压缩告警

`npm run test:run -- src/api/streaming-order.test.ts src/features/streaming/resourceAlert.test.ts` 分别检查实时和重连续流的 `compaction_notice`。两套客户端都只转发一次；两种回调都更新压缩提示并保留聊天正文。在真实 Desktop 窗口中，可用本地网关持续返回压缩错误，检查页面显示提示后仍接收剩余内容。

### E. 浏览器和手机（dcd-server）

用独立数据目录启动：`DEEPSEEK_CODE_DATA_DIR=<测试目录>/data target/debug/dc-server --no-accounts --port 30185 --web-dir dist`（先 `npm run build` 和 `cargo build --locked -p deepseek-code-server --bin dc-server`）。这里用令牌登录；验证多用户时去掉 `--no-accounts`。

1. 用 deepseek-browser-use 打开 `http://127.0.0.1:30185`：出现令牌登录页；错误令牌提示不正确；正确令牌进入应用，刷新后仍保持登录。
2. 发送消息，回答逐步显示；让模型调用 Bash，审批后显示结果。
3. 新建项目：点击“浏览文件夹”，在选择框中逐级进入服务器上的目录（也可输入路径后点“打开”），点“使用此文件夹”后路径出现在列表中；选择框显示在创建对话框之上，在选择框内按 Esc 只关闭选择框。信任后出现在项目列表。在侧边栏编辑项目时同样添加文件夹，编辑面板不被关闭。
4. 视口 390×844：侧边栏默认收起，打开后点选会话自动收起；会话头部不挤压标题。
5. `curl -H "Origin: https://evil.example"` 带令牌请求 `/api/conversations` 返回 403；不带令牌返回 401。
6. `--host 0.0.0.0` 不带 HTTPS 参数时拒绝启动；带自签名证书时 `https://` 可访问，登录 Cookie 带 `Secure`。用 deepseek-browser-use（Chrome 走 HTTP/2）打开 `https://<局域网 IP>:<端口>`，页面不白屏，`/assets/*` 不返回 403，登录后能对话；`curl -sk` 带同源 `Origin` 请求 `/assets/` 下的文件返回 200，带 `https://evil.example` 返回 403。`--host 0.0.0.0 --allow-http` 启动时打印明文警告；`http://<局域网 IP>:<端口>` 能登录、对话，登录 Cookie 不带 `Secure`；点击消息的复制按钮能复制；点击麦克风弹出“需要 HTTPS”说明框，不打开录音面板。
7. Android：`npx tauri android build --apk --debug --target x86_64`，在模拟器安装。首次打开直接进入应用（本机模式），添加供应商后对话；等待 Ubuntu 环境安装完成（数据目录出现 `linux/rootfs/.deepseek-ready`），让模型用 Bash 执行 `head -2 /etc/os-release` 应显示 Ubuntu，再用 `apt-get install -y git` 安装后 `git --version` 可用；通知栏显示“正在本机运行”。顶部不被状态栏遮挡，键盘弹出时输入框可见。
8. Android 用户菜单“连接服务器”：填写 `http://10.0.2.2:30185` 和令牌后能对话；从远程会话内“在本机运行”切回后进入新聊天页，原本机会话仍可从历史打开，不沿用远程会话地址，也不出现“对话模型与当前模式不匹配”的提示。换服务器同样回到新聊天页；在同一服务器重新认证时保留当前会话地址。
9. Desktop（`npm run tauri -- dev`）仍直接进入应用，不出现登录页；在会话页刷新后不出现模型模式不匹配的提示。
10. 直接运行构建产物（不经过 Cargo，环境中没有 `RUST_MIN_STACK`）：`env -u RUST_MIN_STACK target/debug/dcd-server ...`，让模型调用 Bash 工具。服务器不崩溃，回答正常显示。
11. 请求数量（弱网）：在页面中用 `performance.getEntriesByType('resource')` 统计。首页加载后空闲 60 秒内没有新请求；会话页空闲 60 秒内 `queue` 和 `pending-questions` 各不超过 3 次，会话详情只请求 1 次；页面切到后台后停止轮询。`curl -H 'Accept-Encoding: gzip'` 请求 `/assets/` 下的 JS，返回 `Content-Encoding: gzip` 和 `Cache-Control: public, max-age=31536000, immutable`；首页返回 `no-cache`。没有对 `fonts.googleapis.com` 的请求。
12. 断网提示：dsb `set_offline` 断网后发送消息，底部提示“无法连接服务器……”（警告图标），输入框保留原文，上一轮回答不变；恢复网络后点发送，正常回答。运行中断网时，回答区显示同样的提示，不出现 `Failed to fetch` 或 `network error`。
13. 带 `?snapshot_parts=1` 请求会话详情，响应含 `snapshotParts`，快照中的 `systemPrompt`、`tools` 换成 `systemPromptRef`、`toolsRef`；页面的轨迹视图与不带参数时一致。
14. 指标端点默认关闭：`curl -i http://127.0.0.1:30185/metrics` 返回 404（带令牌也只返回 404），且响应体不是 SPA 的 `index.html`；不加令牌仍返回 401。加 `--enable-metrics`（或 `DEEPSEEK_CODE_ENABLE_METRICS=1`）重启后，带令牌请求返回 200、`Content-Type: text/plain; version=0.0.4`，正文含 `# HELP http_requests_total`、`# TYPE http_requests_total counter` 与 `http_request_duration_seconds_bucket{le="+Inf"}`。Desktop 本地回环同样默认 404；`DEEPSEEK_CODE_ENABLE_METRICS=1 npm run tauri -- dev` 后返回 200。
15. 远程 MCP 端点（`--enable-mcp-server`）：自动回归 `cargo test --locked -p deepseek-code-runtime --lib mcp::server`（OAuth 存储、会话协议、模式工具集合、工作区工具）、`cargo test --locked -p deepseek-code-desktop --test mcp_endpoint_bridge`（未开开关时不提供；401 带 `resource_metadata`；授权页、拒绝回跳、错误令牌、PKCE 换码、码只能用一次、令牌绑定模式、服务器访问令牌不能调用、会话 ID、Read 与 `get_project_context`、刷新轮换）、`--lib bridge::routes::mcp_endpoint` 与 `--bin dcd-server`。手工：`dcd-server --enable-mcp-server --mcp-public-url <隧道地址>` 配合 `cloudflared tunnel --url http://127.0.0.1:<端口>`，在 Gemini 网页版 Developer Mode 新建连接（URL `https://<隧道地址>/api/mcp/code/gemini`，名称不要与已有应用重名，填 `--print-mcp-client` 的 Client ID/secret），完成授权页后 Tool schemas 列出工具、只读工具有 Read-only 标记；让 Gemini 读文件、调用 `get_project_context`、`workspace_create`/`workspace_switch`；`auto` 下需要确认的 Bash 返回拒绝说明。用 Auto 或 Task 模式让 Gemini 完成“切换工作区 → Read → Edit → Bash `git diff`”，最终回复展示 diff；改过工具 schema 后在 Tool schemas 页点 Sync schema。

16. 知识库：在浏览器登录 `dc-server`，打开「工具 → 知识库」并切到列表。新建笔记、填写唯一标题并保存，搜索该标题应只显示匹配项。粘贴 Markdown 导入后刷新仍能看到内容；删除测试笔记，再搜索应无匹配项。

## Shell 配置与终端

1. 用独立数据目录启动 Desktop，通过 dsb 连接真实 WebView2；在通用设置保存 Bash 绝对路径，关闭设置后重新打开确认读回；取消文件选择不清空原路径。
2. 输入无效路径，保存失败且原配置不变。环境变量覆盖时检查页面来源提示。
3. 新建终端验证 Bash 语法、中文路径、非零退出码；原有终端保持原 Shell。
   - 桌面右侧栏默认显示文件、浏览器和终端标签，选择终端前不启动 Shell。选中后标签显示工作目录名，下面直接是终端。用「+」再开一个终端，切换系统明暗主题后两个终端前景和背景都应跟随，输出保留。全视图下切换、退出、隐藏再打开，验证输入正常，关闭单个终端时取消不丢失、确认不影响另一个。
4. WSL 发行版必须手动选择；在专用测试发行版验证输入、尺寸调整、退出码和关闭终端后的 Linux 子进程清理，不使用 Docker 发行版。
5. 与 dcl 指向同一测试数据目录，确认 `config show`、模型 Bash 工具和 `!` 使用相同保存值。普通浏览器页面不能代替原生文件选择器验证。
6. Android 真机等待 Ubuntu 就绪后，从右侧面板新建终端：`head -2 /etc/os-release` 显示 Ubuntu，`pwd` 对应当前工作区；交互输入、多终端切换、旋转与键盘弹出后尺寸调整正常。连续快速输入长命令，字符顺序与输出一致；执行 `sleep 60` 后点击手机键盘栏的 `Ctrl+C` 能回到提示符，Tab 和方向键可用。关闭确认取消时保留进程，确认后清理进程；Ubuntu 尚未就绪时可使用 Android 系统 Shell。
7. 手机宽度下，会话标题和视图标签分行，模型菜单与发送按钮都在屏幕内；侧边栏可通过关闭按钮或遮罩收起，设置分类横向滚动且内容独立纵向滚动。右侧终端、文件与预览面板覆盖聊天区的可用宽度，隐藏后原会话保留。返回桌面宽度后保留原横向布局。
8. 侧边栏「工具」菜单只列当前环境能用的项：引擎不能启动子进程时（iPhone）没有「终端」和「工作树」；不在 Desktop 应用里时（手机、浏览器）没有 GitHub 和 App Studio。Android 有本机终端，仍显示「终端」。
9. 手机宽度下标题栏中间不留空：首页显示标志和名称，设置、记忆、对话、项目等页显示页名（页内不再重复），会话显示标题。左右按钮与内容同底色、没有分隔线。
10. 项目目录不是 Git 仓库，或引擎不能启动子进程时，输入框上方不显示分支、worktree 和 PR 按钮；消息仍能发送。
11. iPhone 真机（模拟器没有同样的目录限制）：首次启动后 My Project 已信任，不出现「信任文件夹」；新建项目时能信任应用目录里的文件夹；记忆页能保存一条记忆。
12. iPhone 真机：打开设置→供应商，填到一半切到别的应用并锁屏 30 秒以上，再回来点「添加」，能保存，不出现 “Load failed”。
13. 手机：设置各页点输入框和下拉框，页面不放大、不能左右拖动，整页没有回弹。开关为横向圆角形，勾选框约 20px。
14. 设置→自定义→技能：手机上概览、列表、详情逐级打开，各占整页，标题栏的返回键每次回到上一级；长说明和正文能一直滚到底；宽屏上列表可以收起和展开。连接器相同。
15. 网页和手机上新建项目：对话框只有名称，创建后直接选中，不询问是否信任；重名时文件夹加编号。手机本机模式下，项目栏和编辑项目里没有添加文件夹的入口。桌面端仍需选文件夹并确认信任。引擎不能启动子进程时（iOS，或 `DEEPSEEK_CODE_NO_SUBPROCESS=1`），不显示 SSH 文件夹和 SSH 远程操作。
16. 手机弹出键盘：标题栏和返回键留在原位，页面缩到键盘上方，内容可滚动，正在输入的框可见；收起键盘后恢复整屏。设置各页、对话框和聊天输入框都要看。
17. 手机上添加一个 ID 已存在的供应商：页面自动滚到顶部的错误提示，写明 ID 已存在。
18. 以 320px、390px 宽度打开对话，底栏可切换对话、项目、新建、运行中、设置；运行中按当前客户端正在流式接收的会话过滤，结束后计数消失。打开键盘、终端或文件预览时不挤占输入空间。模型和工具审批从底部展开，长命令、拒绝和允许均可触达。切到代码页打开文件，文件树和编辑器一次显示一个，往返保留草稿。Git 改动占满聊天区，关闭回到原会话。恢复宽屏后无底栏，文件树与编辑器可并排。

真实 PTY 自动化：`cargo test --locked -p deepseek-code-runtime --lib configured_bash_and_wsl -- --ignored --test-threads=1`，需要 Git Bash 和已安装的 `dcl-linux-test`。

## 本地语音识别

在 Desktop「服务与团队」勾选本地，手机本地引擎直接选择模型和语言。新本地设置默认 TinyASR（约 75 MB），旧 Whisper Small（约 190 MB）保持原模型。切换下拉框不联网；点下载并保存才安装，失败不应改掉原设置。两引擎分别验证 `auto`、中文及 English，重开设置确认持久化。断网重启后录制中英文，停止后可编辑，点使用文本才填入输入框。检查拒绝麦克风、取消转写、录音中切换本地/远程或本地模型、语言时都不上传本地音频或插入迟到结果。Android、iOS 分别检查系统授权和实际录音格式。网页和连接远程服务器时不可调用本地录音或安装命令。组件测试：`npm run test:run -- src/components/ServicesSettings.test.tsx src/components/VoiceInput.test.tsx`。

## 会话 Bash 授权与工具结果

1. Ask 模式触发普通 Bash 审批：只显示一份弹窗，提供 `Allow for Session`；选择后，同一会话下一条普通 Bash 不再弹窗。
2. 用无害的 `eval 'echo test'` 命中危险规则：仍弹出单次允许/拒绝，不能选择会话授权。
3. 权限菜单显示当前会话 Bash 授权状态；点击撤销后读回未授权。其他会话和应用冷启动不继承授权。
4. 审批接口失败时保留弹窗并显示错误，不提前关闭，也不误写入会话授权。
5. Bash 完成长输出后展开工具详情，结果区显示完整输出文本，复制输出也为文本；原始工具输入仍可检查。
6. 创建带名称的后台任务，模型用 `TaskGet`（`block:true`）等待时已显示 `TaskGet(任务名称)`，完成后和重新打开历史后保持名称。

2026-11-06 使用隔离数据目录、实际 Tauri WebView2 和本地模型 fixture 完成 Shell 路径保存/无效路径拒绝，以及上述 1、2、3、5、6 的运行中展示。文件选择器的系统对话框、历史重开和跨平台界面尚未在本轮手工验收；对应组件/回放测试不能代替这些系统界面检查。

## 按改动范围选择场景

- `MemoryPanel`、`api/memory`、Bridge 的 memory 路由、core 的 memory 模块：A
- `KnowledgePanel`、`kb_*` Web 适配器、Bridge 的 knowledge 路由：E16
- `AgentCustomization`、`api/customization`、`routes/customization.rs`、`services/customization.rs`、`prompt/`：B
- `scheduler/`、`task/cron.rs`、`TaskList`、`NewTaskModal`、Desktop 入口 `main.rs` 的调度部分：C
- `CustomizePage`：B、D5
- 内置资源监控（`services/resource_monitor.rs`、`bridge/routes/chat.rs`、`api.ts`/`api/chat.ts`/`api/conversations.ts`、`features/streaming/`、`MainContent`）：I43、D5a
- `services/bridgeConnection.ts`、`features/server/`、`platform/native.ts`、`bridge/server_mode.rs`、`bin/dcd-server.rs`、`lib.rs` 的移动端入口、`gen/android/`：E、D1
- 远程 MCP 端点（`bridge/routes/mcp_endpoint.rs`、core 的 `mcp/server/`、`native_engine/mcp_host.rs`）：E15
- 指标端点（`bridge/routes/system.rs` 的 `/metrics`、`api/routes/health.rs`、`crates/runtime/src/metrics/`）：E14，以及 `cargo test -p deepseek-code-desktop --lib bridge::server_mode` 与 `--test server_mode_bridge`
- `features/project/FolderPicker.tsx`、`FolderFields.tsx`、`routes/filesystem.rs`、core 的 `fs/directories.rs`、`components/ui/Modal.tsx`：E3、D3
- 轮询与请求合并（`QueueDock`、`PlanApprovalController`、`useVisiblePolling`、`utils/inflight.ts`）、压缩与缓存（`bridge/mod.rs` 的静态文件）、`routes/conversations.rs` 的快照共享：E11、E13、D1、D2
- `utils/networkError.ts`、`utils/chatErrors.ts`、`MainContent` 的发送失败处理：E12、D1
- `lib.rs` 的运行时（`build_runtime`）、Desktop 和 dcd-server 入口：E10、D1、D2
- `crates/runtime` 的摘要实现（`native_engine/generation.rs`、`services/compaction*`）：D3，以及 `cli-manual-checks.md` 的 L 节
- 语音输入（`VoiceInput`、`peripheral.rs` 的 `voice_transcribe`）：Desktop 中配置音频转写后端，录音 5 秒后停止并转写，文本正确；录音以二进制传给后端（无 JSON 数字数组）。浏览器的 HTTP 和 HTTPS 页面点击麦克风都提示需要桌面应用，不请求录音权限；网页的服务设置仍能保存转写配置。
- `features/trajectory/`（工具调用分组）：D6
- `ToolPermissionPrompt`、`ToolDiffView`、`features/trajectory/WorkDetails` 的 Python 和 Node 分支：D1、D6，以及下方两种工具的审批与展示
- `crates/runtime` 的技能发现、模型技能列表和 `Skill` 工具：D4，以及 `cli-manual-checks.md` 的 N 节
- 其他范围：至少跑 D1

### WebFetch 明文 HTTP 审批

在隔离的 Desktop 数据目录用本地模型 fixture 触发 `WebFetchHttp`。检查弹窗显示准确的 origin（含非默认端口）、请求 URL 和明文风险；`local: true` 时额外提示所选范围也允许访问该 origin 的本地/私有网络目的地，`reason` 非空时按纯文本显示 HTTPS 升级失败原因。对新的待批请求分别选择仅本次、此会话、此项目、此用户；在 `/permission` 请求中核对 `behavior` 分别为 `http_once`、`http_session`、`http_project`、`http_user`，并检查请求和工具 ID。Deny 只拒绝本次调用；Cancel turn 停止回合，不发送授权。以上四档是原生引擎 Bridge 的 `behavior`，不是 SDK 的 `allow` + `httpScope`。旧外部进程后端对四档值应返回 HTTP 501，不得回退为普通 `allow`。

运行 `npm run test:run -- src/components/ToolPermissionPrompt.test.tsx` 检查组件。另用真实 Desktop 和本地服务按不同路径计数：批准前、拒绝或取消后均不应收到目标请求；项目授权在同项目的新会话可复用，换项目应重新询问。组件测试不代替 Bridge、WebView 或授权持久化验收。

### ToolScript 内层审批来源

复用 `ToolPermissionPrompt` 和已有权限响应路由。模型经 ToolLoad 加载 ToolScript 后，ask 模式中的内层 Write 应展示实际输入以及 ToolScript 父调用 ID，允许/拒绝与普通工具一致；取消或 TaskStop 后提示消失，旧回复不能执行工具。`ToolPermissionPrompt.test.tsx` 覆盖来源文字与既有按钮行为；真实 Desktop/WebView 和私有 worker 的全链路需另行运行，不以 SDK 测试代替。

### 文件记忆模式补充（2026-11-13）

A 节旧流程适用于显式 Legacy archive 入口；默认 Project memories 面板改为当前会话/可信项目的 Markdown 记忆：

1. 无会话/项目时不查询全局记忆；选择项目后显示文件 name、description、type。与同 data_dir、同 Git common-dir 的 `dcl memory files list` 对照。
2. 新增带 frontmatter 的文件；编辑正文保留 metadata，feedback/project 缺 Why 或 How to apply 应报错。删除取消不变，确认后索引同步删除。
3. 两个窗口读同版本，窗口一保存后窗口二保存报 409；第二窗口草稿保留，刷新后重读。切换 scope 时旧请求返回不能显示前一项目内容。
4. 缺 scope 的旧 `/api/memory/ingest`、缺版本更新/删除明确失败；Legacy archive 下的导出/导入继续保留旧数据，默认项目召回不使用它们。
5. 在临时 data-dir 中为各 scope 的 `MEMORY.md` 和正文写不同标记。对照 Desktop 实际模型请求：首条用户消息在项目指令之后依次是 global、可选 team、project、仅子代理的 subagent、当前 session；各有路径，无自动附加的正文，也无父 session 泄漏。编辑两份索引后，下次请求仅新增一条合并提醒，冻结首条不变；重复发送不新增提醒。手动 compact 后索引各一次，无边界前提醒；关闭重开会话比较相同历史前缀，再改一个索引确认仅它产生新提醒。构建检查不等于此 WebView 场景通过。
6. Plan Read 成功，Write/Edit/ApplyPatch 删除拒绝；Router/Coder 门禁、显式 deny/ask 与 hooks 不被目录免确认绕过。禁用记忆后不注入，配置远程 HTTP 后只有远程工具可加载；本地工具目录不得残留 memory_search/ingest。
7. 自动化组件覆盖文件编辑、CAS 参数、冲突草稿、删除取消和显式旧归档入口；这不代表原生 Desktop/WebView2、Windows reparse 和服务器/手机操作已验证。

## Node 工具审批与展示

```bash
npx tsc --noEmit
npm run test:run -- src/components/ToolPermissionPrompt.test.tsx src/components/NodeToolDisplay.test.tsx src/features/trajectory/trajectory.test.tsx src/features/trajectory/toolGroups.test.tsx src/locales/keys.test.ts src/locales/languages.test.ts
```

用独立数据目录和本地模型 fixture 在真实 Desktop/WebView 中另行检查，组件测试不代替 Bridge 和窗口操作：

1. 在工具设置切换 Node 的启用和按需加载。默认先 `ToolLoad`，下一轮才调用；两项关闭后新会话不再列出。Plan 下不得执行。
2. ask 模式给出多行代码、描述、`cwd`、`env`、解释器、超时、后台意图和已有的 `save_name`。核对审批显示完整输入和 `<工作区>/temp/<save_name>` 绝对路径，无整会话放行。分别选择拒绝、取消回合和允许一次，对照 Bridge 事件和目标文件；只有批准才覆盖，再次调用仍询问。
3. 检查回复轨迹、Work Details、展开的代码块和恢复后的记录。区分 stdout、stderr、空输出、非零退出及后台任务；折叠不丢失多行源码或保存路径。记录真实平台、截图和 Bridge 证据，Windows WebView2 单列。

## Python 工具审批与展示

自动检查：

```bash
npx tsc --noEmit
npm run test:run -- src/components/ToolPermissionPrompt.test.tsx
```

在真实 Desktop/WebView 中：

1. 用 `ToolLoad` 加载 `Python`，在 ask 模式触发调用。审批框标题为 “Python code”，显示完整代码、描述、`env` 的 `KEY=value`、`cwd`、`interpreter` 或 `conda`，以及 `Will write: <当前项目工作区>/temp/<save_name>` 的绝对路径；不显示 “Allow for Session”。
2. 选择 Allow 后，工具调用摘要显示 “Run Python” 和 `description | 首行代码或保存路径`；展开详情能看到代码、运行参数和输出。`ToolDiffView` 的 Python 视图显示代码块、运行参数和 stdout/stderr。
3. 选择 **Cancel turn** 终止整个回合；选择 **Deny** 只拒绝当前调用，模型继续回答。审批接口报错时弹窗保留并显示原因。
4. 计划模式发起 Python 调用被拒绝；切出 Plan 模式后可正常审批。
5. 开启沙箱（Linux/macOS）后 Python 仍被包装；Windows 上显示明确的“不支持沙箱”错误，不静默在沙箱外执行。
6. `save_name` 的目标已存在时审批仍显示同一路径；批准后文件被覆盖，结果为 `script_saved:true` 且 `script_path` 是绝对路径。目标为符号链接时工具报错，不写入。
7. 后台 Python 调用完成后，`TaskGet` 的结果和 `/tasks` 中的任务名使用描述或保存名，不包含整段代码。

### Experience 索引（2026-11-25）

1. 在项目工作区根与 `docs/.agents/experience/` 各放一个条目，新建会话；首条用户消息在 MEMORY.md 索引之后、前端说明之前出现 Experience 块，索引行是 `- 相对路径 | 名称: 描述`，不含正文，也不含 `docs/sub/.agents/experience/` 的三级条目。
2. 同一会话让模型新增一个条目：下一轮只出现一次 `New experience:`，首条消息不变；再次请求不重复。
3. 手动压缩上下文：Experience 块重新附在剩余的第一条用户消息上，只出现一次。
4. 无项目会话（内部草稿工作区）不出现 Experience 块。
5. 在 `/config` 关闭 Experience 后新建会话不出现；重新打开后新会话恢复。
6. 删除一个条目：下一轮出现一次 `Removed experience: <name>`。

本机（macOS）只执行了 core/CLI 自动化；Desktop WebView、Windows 与真实 Tauri 窗口的上述步骤尚未在本轮验证。

## 供应商与模型

自动检查：`npx vitest run src/__tests__/ProviderSettings.test.tsx src/__tests__/ModelSettings.test.tsx src/utils/providerProtocol.test.ts`，`cargo test --locked -p deepseek-code-server --lib -- provider`。

1. 设置里“供应商”在“模型”上方。供应商页的字段顺序与 CLI 的 `/provider` 一致：名称、API、协议、地址、密钥。模型页列出全部已启用的模型，点一项跳到它在供应商页的配置。
2. 内置 DeepSeek 默认 OpenAI Responses。把供应商改成 Chat Completions，保存后重开仍是 Chat Completions，请求发往 `/chat/completions`。
3. 只改一个模型的 API：其他模型不变，供应商处列出两种协议；用两个模型各发一条消息，请求分别使用各自的协议。

## models.dev 第三方供应商目录

1. 在隔离数据目录启动 Desktop，打开设置 → 供应商 → 加号。内置供应商选择框下方的“已知第三方供应商”默认收起，此时不请求目录。展开时检查加载提示；每行显示名称、协议、主机、模型数，不应出现与内置或已保存供应商同 ID 或同主机的条目。
2. 每页最多 8 项。用上一页、下一页及列表获得焦点时的 ←/→ 翻页，核对页码和首尾按钮；在非首页按名称、ID 或主机搜索，检查回到第一页、无匹配提示、清空后恢复全部结果。搜索框中的左右键只移动光标。
3. 选择一项，确认进入自定义表单，名称、URL、API/协议、上下文、最大输出和图片输入均来自目录。密钥为空，有环境变量名时只显示提示。取消不新增；重新选择、填入测试密钥并保存，重开设置确认模型参数保留，目录不再列出该供应商。
4. 在过期缓存且无法联网时展开，检查显示缓存日期；在没有缓存且无法联网时检查错误和“重试”。恢复网络后重试应显示列表。至少验证中英文布局。

自动检查：`cargo test --locked -p deepseek-code-server --test third_party_providers`（本地缓存、排除项、刷新标志）；`npm run test:run -- src/__tests__/ThirdPartyProviders.test.tsx`（组件交互与保存参数）。这些测试不代替真实 WebView 验收。

## 模型图片能力与本地 OCR（2026-11-28）

自动检查：

```bash
npx tsc --noEmit
npm run test:run -- src/__tests__/ProviderSettings.test.tsx src/utils/modelCapabilities.test.ts
cargo test --locked -p deepseek-code-runtime --lib provider_manager::
cargo test --locked -p deepseek-code-runtime --lib ocr::
cargo test --locked -p deepseek-code-ocr-worker
cargo test --locked -p deepseek-code-desktop --test conversation_images_bridge
cargo check --locked -p deepseek-code-desktop --all-targets
```

`conversation_images_bridge` 用改名为 `.bin` 的 WAV 让编码后的 JSON 超过 2 MiB。普通发送应到达模拟模型，历史和忙时队列应只保存相同的 `media_ref`，不重复存储 base64。

在真实 Desktop/WebView 中：

1. 打开设置 → 模型设置，核对自动模式按目录显示文字、图片、PDF、音频、视频；没有声明时显示“未知”，不能当作已知纯文字。显式多选和 PDF 纯文字选项保存后重开，刷新目录仍保留选择；恢复自动后再跟随目录。中英文各做一次。
   分别用选择文件、拖入和粘贴发送 PDF、音频和视频；普通发送与忙时排队都检查请求。将 WAV 改成 `.bin` 后仍按字节识别。原生对话框选择 24 MiB 视频应返回 `media_ref`，删源后也能发送采样；浏览器无本地路径时应在上传前提示 16 MiB 限制。未知模型能收到页面图和帧；不支持音频时界面应有文件名和原因，每个附件一行。重开会话并切换纯文字模型，检查 PDF 文字和音视频说明，不应重复保存附件字节。组件回归包含 `src/features/chat/submitBusyMessage.test.ts`。
2. 每个模型有“图片处理”：自动（纯文本模型用本地 OCR）/ 总是发送原图 / 总是发送 OCR 文字。保存后重新打开设置保持选择；旧配置中模型遗留的 `supports_vision:false` 不再阻止发图。
3. 用纯文本模型（例如 `deepseek-v4-pro`）在自动模式下粘贴含 `Error E0425` 的截图并发送：请求只带 OCR 文字说明块，不含 base64 图片；回复能读到 `E0425`。切到视觉模型发送同一图片，请求带原图，且不启动 `dc-ocr-worker.exe`。
4. 把模型显式设为“总是发送原图”时，纯文本模型也收到原图（由服务端报错），不做静默替换；显式“总是发送 OCR 文字”时视觉模型也只收到文字。
5. 删除 OCR 包（`ocr/` 目录与 `dc-ocr-worker.exe`）后重试：界面/回复明确说明本地 OCR 不可用，原图未被发送，应用不崩溃；`Read` 图片和文字 PDF 仍正常。
6. 忙时发送（queue/steer）与重放：OCR 替换只影响发送副本；会话重开后原始图片仍在，删除源文件后历史图片仍可重放。
7. 安装包安装到干净目录：`dc-ocr-worker.exe`、`ocr/models/`、`ocr/runtime/onnxruntime.dll` 就位后无需环境变量即可识别；当前安装包尚未打入这些文件，需单独验证。

### 原图路径与按需 `OcrImage`（2026-11-29）

1. 纯文本模型自动 OCR 后，请求副本中的文字块应包含“Original image saved locally: …”与“Recognition can be inaccurate…”；原图文件位于 `<data dir>/data/pasted-images`（与 CLI 粘贴图同目录，`<data dir>` 默认 `~/.deepseek-code` 并遵循 `DEEPSEEK_CODE_DATA_DIR`，或 `DC_OCR_CACHE_DIR`），同名文件只保留一份。
2. 在同一个会话中让模型 `ToolLoad(names:["OcrImage"])`，再调用 `OcrImage(path, region, scale:2)`：只返回该区域文字；`region` 坐标以原图像素为准，`quad` 也在原图像素坐标系；越界起点或零宽高返回明确错误，越界路径（非工作区、非缓存目录）被拒绝。
3. 关闭并重开 Desktop 后，缓存路径仍可被 `OcrImage` 读取；删除缓存文件后返回可读错误，不影响其他工具。
4. 视觉模型（`preserve`）请求中不出现 `OcrImage` 的自动调用，也不生成缓存文件。

## 实时 OCR 进度条（2026-11-29）

自动检查：

```bash
npx tsc --noEmit
npm run test:run
cargo test --locked -p deepseek-code-cli --bin dcl ocr_progress_serializes_every_field
cargo check --locked -p deepseek-code-desktop --all-targets
```

在真实 Desktop/WebView 中：

1. 用纯文本模型（自动或“总是发送 OCR 文字”）粘贴一张大截图发送：底部出现“本地 OCR”横幅，阶段文案随 `detecting`/`recognizing` 变化，计数为 `current/total`，右侧显示实际后端（如 `CPU`、`DirectML`）。识别结束后横幅立即消失，模型回复照常出现。
2. 让模型 `ToolLoad` 后调用 `OcrImage`：同一横幅显示 `ocr_tool` 阶段；工具报错（例如路径不存在）时横幅也消失，错误作为工具结果返回。
3. 只发送纯文字消息：整个过程不出现 OCR 横幅，Bridge SSE 中没有 `ocr_progress` 事件。
4. 识别进行中切到另一个会话：该会话不显示前一个会话的横幅；切回后若原请求仍在运行，横幅恢复显示。请求完成、出错或中断后再次切换，不残留进度条。
5. 强制结束 OCR worker（任务管理器中结束 `dc-ocr-worker.exe`）后发送图片：横幅在失败后消失，聊天显示 OCR 失败说明，应用不崩溃。
6. 至少检查英文与中文界面：横幅阶段文案来自 `ocr.stage.*`，不得出现原始键名；同时运行 `src/locales/languages.test.ts` 确认新增键在所有语言中齐全。

## 扫描 PDF 混合 OCR（2026-11-30）

1. 在 Desktop 中让模型 `Read` 一个含扫描页的 PDF：底部「本地 OCR」横幅显示 `PDF page N: …` 与 `current/total`，后端标签正确；文字层页不产生横幅。
2. 超过批次上限（Low 3 / Standard 5 / Accelerated 8 个未缓存扫描页）时，工具结果出现 `(OCR deferred)` 与 `deferred_ocr_pages`，模型按提示继续读取下一页段后秒回缓存页。
3. 识别过程中切换会话再切回：该会话的 PDF 进度仍然显示，其他会话不显示；取消/结束请求后横幅消失。
4. 删除 `ocr-package/runtime/pdfium.dll` 后读取扫描 PDF：文字层页保留，扫描页显示 `(OCR failed)` 安装提示，应用不崩溃；普通截图 OCR 仍正常。
