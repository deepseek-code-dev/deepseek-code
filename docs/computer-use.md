# 原生 Rust Computer Use 与按需 JS REPL 架构

DeepSeek Code 内置两套职责分明的桌面自动化 crate，均默认作为**按需加载（`on-demand`）**工具，避免在普通编码会话中占用模型工具上下文：

| 组件 | Crate | 模型可见工具 | 定位与特点 |
| --- | --- | --- | --- |
| **Computer Use（推荐）** | `crates/computer-use` + `crates/toolscript` | `cua_js`、`cua_js_reset` | 纯 Rust 跨平台 **Accessibility 优先、非抢占式** 桌面自动化，内嵌 QuickJS 持久 REPL 编排多步操作，零 Node.js 依赖、天然沙箱。 |
| **Computer Control（旧版保留）** | `crates/computer-control` | `computer_control` | 基于全局坐标 `enigo` 键鼠输入与全屏截图的传统桌面控制，供明确需要全局屏幕级输入时使用。macOS 上 Helper 在线时（含 SSH 会话）由它执行，见第 1.1 节。 |

---

## 1. 跨平台后端能力矩阵（`crates/computer-use`）

| 平台 | 实现技术 | 核心能力 | 当前验证状态 |
| --- | --- | --- | --- |
| **Windows** | Win32 + COM `IUIAutomation` + `PrintWindow(PW_RENDERFULLCONTENT)` + UIPI 完整性检查 + `CreateDesktopW` 独立后台桌面 | `list_apps`、`list_windows`、`get_app_state`（含 `include_ax` / `include_screenshot`）、`click`、`perform_secondary_action`、`scroll`、`drag`、`type_text`、`press_key`（支持单键与 `Ctrl+S`/`Ctrl+Shift+Z`/`Alt+F4`/`Win+R` 等组合键）、`set_value`（写后 600ms 校验）、`create_desktop`/`launch_in_desktop`/`close_desktop` | 已在本机 Windows 编译并通过跨平台契约单测 + 独立后台桌面真机实测。 |
| **Linux** | `zbus`（AT-SPI2 D-Bus）+ `x11rb`（本地 X11、EWMH、Composite、XTEST） | 支持按 PID、`list_windows` 和 `window_id` 选窗、AX（含文本框和终端的文字）、窗口截图、控件操作、受限的指针与键盘输入和 Vault 密码填写。不支持原生 Wayland。 | 隔离桌面验收见 [cua_linux_x11.rs](../crates/runtime/tests/cua_linux_x11.rs)。 |
| **macOS** | `ApplicationServices`（`AXUIElement` FFI）+ `CoreGraphics`（`CGWindowListCopyWindowInfo`、`CGWindowListCreateImage`、`CGEvent::post_to_pid`）+ `CGVirtualDisplay` Objective-C shim | 核心 10 工具（`press_key` 支持 `Cmd+C`/`Ctrl+Shift+Z` 等组合键）+ 虚拟显示器独立后台桌面 | 跨平台契约与会话逻辑已验证；**未在 macOS 14+ 真机实测**。 |

---

### 1.1 macOS：通过 Helper 执行全局操作

`computer_control` 的截图和键鼠操作转给 Helper 的 `global_control`，权限归 Helper，所以 SSH 会话也能用。

- 只有 Helper 未运行时才在本进程执行。旧版 Helper 不支持时报错并提示更新，不会退回本机执行。
- Helper 按逻辑分辨率截图，截图像素就是鼠标坐标。大图发给模型前会缩小，所以 `computer_control` 的坐标以模型看到的最近一张全屏图为准，由工具换算；没有截过图时拒绝带坐标的操作。
- `cua_js` 的 `screenshot_size` 同样是模型看到的尺寸，`clickScreenshot` 默认按它换算。
- 锁屏时拒绝。输入需要辅助功能权限，截图需要屏幕录制权限。点击位置最前面的窗口或当前应用是密码管理器时拒绝输入。
- 输入只发送一次。结果不明时返回 `uncertain_delivery`，先看画面再决定是否重试。
- `listApps()` / `listWindows()` 也列出系统授权弹窗等非普通窗口，带 `layer` 字段；同名时优先匹配普通窗口。

## 2. 在 `dcl` 中通过按需内部工具使用（`cua_js` / `cua_js_reset`）

`cua_js` 与 `cua_js_reset` 默认配置为 `ToolLoading { enabled: false, on_demand: true }`，且列在 `DANGEROUS_TOOLS` 中，遵循统一权限审批。Plan 不把它们当作只读工具；Auto 下直接放行，显式 Ask/Deny 规则仍然优先。

模型通过 `ToolLoad({"names": ["cua_js", "cua_js_reset"]})` 加载后，可在持久 QuickJS 会话中编写异步 JS：

```js
// 第一轮：列出应用、绑定目标窗口、仅读取 Accessibility 树（不截屏，低延迟）
var apps = await cua.listApps();
var app = await cua.getApp('Notepad');
var state = await app.getAXState({fallbackScreenshot: false});
nodeRepl.write(state.rendered_tree);
```

```js
// 第二轮：直接复用上一轮的 `app` 变量与缓存的 element_index
await app.setValue(0, 'Hello from DeepSeek Code');
// 支持单键与组合键（如 Enter、Ctrl+S、Ctrl+Shift+Z、Alt+F4、Win+R、Cmd+C）
await app.pressKey('Ctrl+S');
await app.waitForSettledState({ settleMs: 150 });
// 仅在需要视觉确认时抓取窗口截图（自动作为图像块附给模型）
await app.getScreenshot();
```

每次调用都要等一次模型往返。能预见的步骤应写进一次调用。有控件时优先等结果出现，而不是反复截图。例如在已绑定窗口中：

```js
const batch = await app.findMany(['保存', '取消'], {profile:true}); // 同一次读取
if (!batch.complete) throw Error(`${batch.status}: ${batch.scanned}`);
nodeRepl.write(batch.results.map(r => [r.query, r.matches.length]));
```

`findElements` 仍返回数组，读取不完整时另给提示。`findElementsDetailed` 返回 `matches` 和完整性信息；`strict:true` 时不完整就报错。`app.snapshot()` 返回可在脚本里多次 `find(query)` 的同一份快照。查询默认不补截图；`profile:true` 显示本次观测的耗时（毫秒）、截图请求次数和读取的节点数，不含模型等待。重新观测后不要再使用旧索引。

`/status` 的 `Recorded sums` 分别累计本会话已记录的模型请求时间、其中首个内容到达前的等待时间，以及顶层工具执行时间。并行调用可能重叠，不能直接相加当作实际经过的时间；未测量的项显示 `n/a`。

Linux X11 下，已知操作前后的控件名称和角色时，可一次完成点击和验证：

```js
return await app.clickAndWait({
  target: {name:'隐藏侧边栏', role:'push button'},
  expect: {name:'显示侧边栏', role:'push button'},
  timeoutMs:1500, intervalMs:80
});
```

只对完整树中唯一、启用且有主动作的精确目标点击一次。预期结果已存在时不点击。`delivered:true` 但 `verified:false` 时先检查界面，不能重放。其他条件用 `waitForAX`；读取控件树也计入等待预算。

弹窗切换时，`waitForAX` 如果读到暂时不完整的控件树，会在原时限内对这次读取最多补读两次，只把完整树交给判断函数。达到节点或深度上限时不补读。进程、窗口或根节点身份改变时停止等待。直接调用 `getAXTree()` 仍会拒绝不完整的树。

需要看画面时用 `settle`，不要猜 `cua.sleep` 的时长：

```js
await app.getScreenshot();
await app.clickScreenshot([120, 40]);
// keep：除最后一张外，也附上这张（每次调用最多 5 张）
await app.getScreenshot({ settle: true, keep: true });
await app.clickScreenshot([240, 40]);
var shot = await app.getScreenshot({ settle: true });
nodeRepl.write(shot.settled); // false 表示到 timeoutMs 时画面仍在变
```

`settle` 先等画面与上一张截图不同（最多 `changeMs`，默认 300 毫秒），再等它停止变化（最多 `timeoutMs`，默认 2000 毫秒）。没有内容的字段直接省略，不返回 `null`。

如需清空 JS 变量和已缓存的 `element_index` 快照，调用 `cua_js_reset` 即可。

> **TUI 与模型输出格式**：`dcl` 终端中 `cua_js` 折叠标题会预览执行代码（`● #N cua_js(code…) (click to expand)`），点击展开后完整显示多行代码与格式化后的纯文本输出；发送给大模型的 `function_call_output` 也自动转换为干净纯文本（去除 `fresh_vm`、`mime_type: null`、`screenshot_path: null`、`tool_calls` 等冗余元数据字段）。

### 输入后的反馈

一段脚本以点击、打字、按键、滚动、拖动或 `setValue` 结束，且没有自己再观察窗口时，`cua_js` 的结果会附上最后一次输入后的状态（`after_input`）：

- 窗口有控件树：先读控件，不截图；超过 4000 字符时只提示用 `findMany` 或 `getAXState` 查看。
- 没有控件树：截图存到数据目录，给出路径和画面有没有变化，图片不发给模型。模型需要时自己用 `Read` 打开。
- Linux X11：输入已投递但回读时找不到绑定窗口，工具会按 PID 重新列窗。只有确认原 `window_id` 已消失，才会报告 `window_closed`。这不代表应用已退出或操作已成功，不要据此重发输入。
- `cua.fillFromVault()` 之后，直到模型主动观察窗口前，不自动截图或读取控件。唯一的例外：Linux 上按下 Enter 后，结果附上窗口标题、各级标题和字段名称（最多等 5 秒），不含字段内容；含有所填值的文字整条略去。

Linux 按 PID、标题和位置在 AT-SPI 中找窗口。用 AccessKit 的程序（如 egui）不给窗口命名，也没有 `GetRoleName`：此时只接受唯一一个位置吻合的窗口，角色按标准编号取名。

### Linux：键盘输入

`typeText` 和 `pressKey` 先把目标窗口切到前台，每个按键前在锁住 X 服务器的情况下核对焦点、修饰键和键盘占用，再用 XTEST 发送。中途失去焦点就停，并报告已输入几个字符。键盘布局里没有的字符（如中文）临时借用空闲键码，用完恢复。一次最多 2000 个字符，`\n` 是回车，`\t` 是 Tab。属于桌面的组合键（`Super+…`、`Alt+Tab`、`Ctrl+Alt+F1` 等）会被拒绝。它不使用 `computer_control`：后者向当前焦点全局输入，不核对窗口。

### Linux：选择可信的本机 X11

`display` 是 `cua_js` 顶层参数，不是 `getApp` 选项。首次省略时使用进程的 `DISPLAY`，之后省略沿用当前选择。仅接受本机 `:N` 或 `:N.screen`，只走 Unix socket，不搜索或回退。切换会丢弃 JS 变量、截图缓存、AX 索引和 diff；`cua_js_reset` 恢复初始选择。不会设置环境变量或代办授权，进程仍需有该显示的 Xauthority 和对应的会话 D-Bus 访问权。

```json
{"display":":77","code":"return await cua.diagnostics()"}
```

`ready` 表示可连接并枚举 X11，`atspi_bus` 表示能否读取 AX 注册表，不保证某窗口暴露控件。先用 `cua.listApps()` 找 PID，再用 `cua.listWindows(String(pid))` 核对标题与边界。多个候选不会自动选择。将返回的 `window_id` 原样传给 `cua.getApp(String(pid), {windowId: chosen.window_id})`；它包含显示、PID 与 XID，切换后重新枚举。

Linux 上 `cua.openBrowser({profile,url})` 打开没有调试端口的普通 Chrome，与 Browser 工具共用 profile；`app.getByRole/getByLabel/getByText`、`goto`、`waitForURL` 是控件树上的 Playwright 式定位（实现见 `crates/runtime/src/tools/cua_repl/locators.js`）。Chrome 窗口不需要焦点：控件点击走 AX，按键用 `XSendEvent` 直接发给该窗口，所以同一 profile 的多个窗口可以各自操作；窗口本来就有焦点时仍用 XTEST。坐标点击、滚动、拖动和 Vault 填写会激活窗口。实机测试：`crates/runtime/tests/fixtures/cua_browser.py`，文件开头有运行命令。

macOS 同样支持 `cua.openBrowser()` 和这些定位（`crates/computer-use/src/platform/macos/page.rs`）。窗口在后台时，点击走 AXPress，`fill` 写 AXValue；`goto` 通过 ScriptingBridge 按进程号把网址交给 Chrome，不能按名称或 bundle 寻址，否则会发给另一个正在运行的 Chrome。Chrome 会抬起收到网址的窗口；若键盘原在同一 Chrome 的另一个窗口，随后立即切回。Chrome 会丢弃发给后台窗口的按键，系统却报告成功，所以 `typeText`、`pressKey` 在窗口没有键盘时直接报错。Chrome 的气泡（如 “Can't update Chrome”）也是独立窗口，以有无工具栏区分。首次打开网址需要用户在 Mac 上允许 helper 控制 Chrome（自动化权限）。实机测试：`crates/runtime/tests/fixtures/cua_macos.py`；新 helper 须在 Mac 的终端里签名，SSH 会话的钥匙串是锁定的。

`await app.diagnostics()` 不截图。`status` 可区分总线不可用（`bus_unavailable`）、进程未注册（`target_not_registered`）、窗口无法唯一匹配（`window_not_matched`）、无控件（`no_controls`）及读取不完整（`truncated`）。`ax_ready` 只表示读到了节点；`complete:false` 时空结果不代表控件不存在。检查 `notes` 和目标应用与 CUA 是否共用 AT-SPI 总线。`getAXState()` 默认在空树时附截图，可接着用 `clickScreenshot()`。同一窗口连续截图会短暂复用 X11 重定向，首次或重映射后仍等待重绘。坐标相对客户区；XTEST 会移动鼠标。指针操作先请窗口管理器激活目标窗口（`_NET_ACTIVE_WINDOW`），最多等 1.5 秒；未获焦或操作点仍被遮挡时拒绝。元素动作失败不会自动补点。

Linux 的 `cua.fillFromVault()` 由宿主执行，`target` 为 `{app, pid, window_id, exe}`，显示取自 `window_id`。它按 X 服务器记录的客户端 PID（XRes，不信 `_NET_WM_PID`）核对 `/proc/PID/exe`，激活窗口后向当前焦点输入一次：

- 有控件树时，焦点是普通文本框则拒绝；没有控件树时照常输入，并在结果中注明无法确认是密码框。
- 输入期间锁定 X 服务器，焦点不会变化。Caps Lock、按住的修饰键、其他键盘布局、键盘被占用，或当前布局缺少某个字符时，一个字符也不输入。
- 输入已开始但无法确认时报告结果未知，不重试。

### 独立后台桌面（不打扰主桌面：Windows & macOS）

- **Windows**：通过 Win32 `CreateDesktopW` + `SetThreadDesktop` + `CreateProcessW(lpDesktop)` 创建完全隔离的后台桌面，所有 Win32 / Electron / Chromium 应用都在该后台桌面运行、读写 UIA 树与 `PrintWindow` 截图，**不抢占主桌面（`Desktop 1`）焦点或鼠标**。
- **macOS**：通过内置 Objective-C shim（`crates/computer-use/src/platform/macos_virtual_display.m`）创建 `CGVirtualDisplay` 独立虚拟显示器，并通过 `open -g -a` 后台拉起目标应用（不抢前台），关闭时自动销毁虚拟显示器（*注：macOS 需在 macOS 14+ 真机环境实测*）。

```js
// 1. 创建并切换到独立后台桌面
await cua.createDesktop();
// 2. 在独立后台桌面启动应用（如画图、记事本或浏览器）
await cua.launchInDesktop('mspaint.exe');
// 3. 正常枚举、操作与截图（全部在后台桌面执行）
var apps = await cua.listApps();
var paint = await cua.getApp('mspaint');
await paint.getAXState();
await paint.drag(300, 300, 600, 300);
await paint.getScreenshot();
// 4. 关闭独立后台桌面并清理其内启动的进程（返回主桌面）
await cua.closeDesktop({ terminateProcesses: true });
```

> 边界提示：UWP / Store 应用（如新版 Windows 11 计算器）依赖主桌面的 `ApplicationFrameHost` 壳层，需在主桌面会话中操作，不适合在独立 Win32 桌面上启动。

---

## 3. 对外接口：供 Codex `node_repl` 或其他 MCP 客户端调用

`dcl` 提供了两个零配置子命令，直接暴露 `crates/computer-use` 的原生能力：

```powershell
# 1. 启动标准 stdio MCP 服务（暴露 10 个核心工具，支持 MCP text + image 块）
dcl cua mcp

# 2. 单次 CLI 调用（输出 JSON）
dcl cua call list_apps
dcl cua call get_app_state --args '{"app":"Notepad","include_screenshot":false}'
```

### macOS Helper：只升级 CLI 时如何复用旧服务

CLI、QuickJS、MCP 和 Desktop 的普通会话共用 `CuaSession::dispatch_tool`。在 Unix 上，客户端连接 `DEEPSEEK_CODE_CUA_SOCKET` 指定的 socket，默认是数据目录下的 `state/cua-helper.sock`。`DEEPSEEK_CODE_CUA_FORCE_LOCAL=1`、严格本地会话、首次连接时 socket 不存在或拒绝连接，仍使用本地后端。**连上以后探测失败不会改走本地**。升级 CLI 不需要为了版本号不同而重装、重签或重启已兼容的 Helper。

每次连接先发 `ping`，在同一连接上完成必要的诊断和工具分派，不跨连接缓存。旧客户端仍能直接发送 JSONL `dispatch` 和 `reset`。新 Helper 保留 `ping.value` 的 `alive/pid/platform/socket`，追加 `protocol_version: 1`、构建版本 `helper_version` 和字符串数组 `capabilities`。协议号只在破坏兼容时递增；构建版本仅用于排查。客户端忽略未知能力和附加字段。

- 只有无版本的旧 `ping` 才走 `legacy`：读取同一 Helper 的 `diagnostics`，把 `supports_element_query=true` 映射为 `element_query`。协议 1 以能力列表为准。
- 缺少 `element_query` 仍可使用完整 AX 文本。`findElements` 从 `rendered_tree` 匹配，不推断 `enabled/actions`；诊断会提示在操作前刷新 AX，旧版可用 `getAXStateAndScreenshot()` 一起观察。缺少这项可选能力并不要求重装。
- 未知协议、畸形响应、身份不符或超时会阻止分派。探测的连接、ping 和必要诊断共用 2 秒时限，单帧最多 64 KiB，不限制正常截图大小。输入发出后丢失或损坏回执会报告 `UncertainDelivery`，绝不自动重发；先重新观察状态。

`dcl cua helper status` 只读探测指定 socket，不通过普通会话查询本地权限。它校验 `via_helper=true`、`helper_pid == ping.pid`、`helper_socket == ping.socket == 指定路径`；PID 变化或路径换绑时最多重做一次只读探测。命令仍输出单份 JSON，探测失败也正常退出。`running` 表示收到了有效的存活响应，并不等于兼容或已获授权；`ping`、`diagnostics` 保留原含义，无法确认来源的诊断不返回为有效报告。`compatibility` 为 `current`、`legacy`、`incompatible` 或 `unknown`；成功时 `capabilities` 列出识别到的能力，失败看 `reason` 和 `error`。`diagnostics.ready` 只反映后端的权限与锁屏等状态。

### macOS Helper：检查就绪状态与恢复服务

`dcl cua helper status` 只读，不改变服务。`dcl cua helper ensure` 只恢复已经安装的当前用户 Aqua 服务，不安装、不签名、不请求权限。它在标准输出写一份 JSON，沿用 `status` 的探测字段，增加 `state`、实际尝试过的 `actions`、`missing_permissions` 和 `next_step`。只有 `state=ready` 时退出码为 0：须确认服务归属、协议兼容、Helper 自身报告就绪、辅助功能和屏幕录制均获准且未锁屏。仅 `running=true` 不够。

- `ready`：兼容的无版本旧 Helper 也直接复用。连续检查健康实例时 `actions=[]`，不创建锁文件、不重启。SSH 连接本身不阻止使用；`no_gui` 表示应先登录 macOS 图形桌面。
- `unmanaged`：自定义 `DEEPSEEK_CODE_CUA_SOCKET` 只读探测指定路径；强制本地或数据目录错配时不接管默认服务。已加载的程序路径、参数、socket 或 PID 不匹配时同样不接管。`not_installed` / `repair_required` 需检查 App、plist、签名或未完成的安装事务，按提示显式处理，`ensure` 不代为回滚。
- `incompatible`、`diagnostics_failed`、`connection_failed` 分别表示协议不兼容、诊断未证实就绪或连接未确认。查看 `reason`、`error`（如有）和 `next_step`。身份或协议不明时不强制重启，也不用本地进程的权限代替 Helper。
- `needs_permission`：只对列出的缺项运行 `dcl cua setup`。`screen_locked`：先解锁桌面。两者都不是服务损坏，`ensure` 不会为此启动授权、重签或重装。

[服务恢复](../crates/cli/src/cua_commands/macos/ensure.rs)和 `install` / `stop` 共用用户级锁，持锁后重新核对安装、签名、服务和 IPC。未加载时执行 `bootstrap`，已加载但无 PID 时执行 `kickstart`。即使返回错误 5 也按实际进程和 IPC 复验，不重复加载。给启动中的进程留出就绪时间，确认目标持续无响应时至多一次 `kickstart -k`，并要求新 PID 与 Helper 自身的诊断一致。等待锁、系统命令和探测共用 15 秒恢复时限。`start_failed`、`restart_failed`、`timeout` 或 `cancelled` 后先查 `status`，不要循环重启。

macOS 的 `setup` 只向核实过的 Helper 请求尚未授予的权限，不回退到本地。打开设置或返回 `opened=true` 不代表授权成功。交互终端可等待权限生效；已手动批准但 Helper 仍读到旧状态时，明确回答 `y` / `yes` 才允许对同一 Helper 重启一次并复验。`--no-wait` 或非交互调用不代表确认。**重启后重新读取 AX 树和控件索引**；对可能已送达的输入先观察，不重放。恢复 Helper 不重置其他会话，也不是重启 QuickJS Worker。

### macOS Helper：显式安装与升级保护

只有明确要安装或替换本地开发版 Helper 时才用 `dcl cua helper install`。它会复制当前 CLI 到 `~/Applications/DeepSeek Computer Use.app/Contents/MacOS/dcl-cua-helper`，Bundle ID 和当前用户 Aqua LaunchAgent 的 label 都是 `ai.deepseek.code.computer-use`。普通调用和 `status` 不会安装、签名或重启。单纯升级 CLI 不必迁移已兼容的 ad-hoc Helper。

- 有固定本地身份时，用 `dcl cua helper install --signing-identity "<完整证书名称或 40 位 SHA-1>"`。必须唯一匹配有效代码签名身份，并能实际签署候选 App。身份缺失、重名、私钥不可用（例如 SSH 会话钥匙串锁定）都在停服前失败，不回退 ad-hoc，不创建证书或更改信任。
- 无证书的首次开发安装仍可省略参数使用 ad-hoc。再次替换 ad-hoc 或显式迁移到固定身份，macOS 都可能要求重新授权。已有稳定签名时必须显式指定原身份：除严格验签和核对 Bundle ID 外，还用签名要求核对新旧 App 内嵌的叶证书，并要求候选满足旧版的指定要求（Designated Requirement，DR）。不凭显示名或 Team ID 放行换签。**验签成功不证明继承了辅助功能和屏幕录制权限。**
- 正式分发仍依赖受控发布环境交付由同一团队 Developer ID Application 签好的完整 App、可验证的来源和固定发布身份。现有 CLI/桌面打包不能替代这一产物；本地安装不是正式分发方案，不提供下载、导入任意签名 App 或替用户保管私钥的入口。

`install` 和 `stop` 共用 `~/Library/LaunchAgents/.ai.deepseek.code.computer-use.lock`，不随数据目录改变。持锁后核对磁盘 plist、已加载程序及参数、socket 和实际 PID。指定 `--data-dir` 时，请保证 `DEEPSEEK_CODE_DATA_DIR` 与之相符；强制本地、客户端 socket 与数据目录不一致或发现其他实例时拒绝接管。**换数据目录不会隔离 App 或 LaunchAgent。**

[安装实现](../crates/cli/src/cua_commands/macos/mod.rs)在 App 和 plist 各自的父目录内准备候选，先验签、校验 plist 并复查目标，再记录原文件及服务的加载、运行状态。确认旧进程和 socket 已退出后才改名切换。只发一次候选 `bootstrap`，即使返回错误 5 也先查加载状态、进程、协议和来自同一 PID 的诊断。等待有时限；权限未齐或锁屏不会触发重装或回滚。

激活失败或取消会回滚；原来未加载的服务不会被启动，原来运行的服务须恢复可达。首次安装失败只清理本次创建的内容。进程异常退出后，下一次在**原数据目录**执行 `install` 或 `stop` 会先处理 `.ai.deepseek.code.computer-use.transaction`，恢复后以非零退出，不接着执行新请求。先查 `status` 再决定是否重试。恢复未成功时保留记录和备份，按错误中列出的 App、plist 及各自 `.dcl-cua-…/previous` 路径检查，不要删除事务文件或覆盖冲突文件。

### 在 Codex `node_repl` 中调用 DeepSeek Code 的 Computer Use

仓库内置零依赖 ESM 客户端 [integrations/codex-node-repl/cua_client.mjs](../integrations/codex-node-repl/cua_client.mjs)，可在 Codex 的 `node_repl` 中直接拉起 `dcl cua mcp` 并将返回的 PNG 字节送入 `nodeRepl.emitImage`：

```js
var { createDclCua } = await import('file:///D:/code/project/project-harven/deepseek-code/integrations/codex-node-repl/cua_client.mjs');
var cua = await createDclCua({ dclPath: 'dcl' });

var apps = await cua.listApps();
nodeRepl.write(JSON.stringify(apps.data));

var state = await cua.getAppState({ app: 'Notepad', include_ax: true, include_screenshot: true });
nodeRepl.write(state.data.rendered_tree);
if (state.imageBytes) {
  await nodeRepl.emitImage({ bytes: state.imageBytes, mimeType: state.mimeType });
}

await cua.close();
```

---

## 4. 安全与校验约定

- **密码管理器拒绝列表**：内置屏蔽 1Password、Bitwarden、KeePass/KeePassXC、LastPass、Dashlane、Enpass、Keychain Access 等，既不出现在 `list_apps` 中，也拒绝观测与操作。
- **选择性观测与索引作废**：`get_app_state` 要求 `include_ax` 与 `include_screenshot` 至少一项为 `true`；仅截屏（`include_ax: false`）会主动使该应用之前的 `element_index` 失效，避免误点。
- **元素身份校验**：Windows 元素动作前核对 RuntimeId、角色、AutomationId 与完整名称 SHA-256 摘要，变化即报 `StaleElement`。
- **UIPI 权限边界（Windows）**：目标窗口进程完整性级别高于当前进程时拒绝投递输入。
- **超时与死循环恢复**：QuickJS 持久 REPL 通过中断钩子捕获同步死循环；超时或取消后自动销毁并重建干净 VM。
