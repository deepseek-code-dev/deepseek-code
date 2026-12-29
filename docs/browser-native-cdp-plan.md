# DeepSeek Code 原生 Browser：QuickJS → Rust → CDP → Chrome

> **Historical record (v1, Dec 28, 2026).** Since 2026-12-29 the dsb backend is removed and the
> native Browser is the default: `DEEPSEEK_CODE_BROWSER_BACKEND` is no longer needed. Current
> behaviour: [browser-tool.md](browser-tool.md); v2 work: [v2-progress.md](browser-native/v2-progress.md).

**交给 Claude Code 的实施任务，尚未实现。** 在 `deepseek-code` 仓库内开发，首个交付物是 Linux 上能从真实 `dcl` 调用的原生 Browser。不是另写一个独立演示程序，也不是重写 `deepseek-browser-use`。

## 1. 执行指令与范围

先读根目录 `AGENTS.md`、[现有 Browser 契约](browser-tool.md)、[CLI 工作入口](cli-remaining-work.md) 和[回归清单](cli-regression-tests.md)。检查当前工作区，保留无关改动，不清理、不暂存。核对下文列出的符号，以执行时源码为准。**默认按 A → B → C → D 实施，完成一个阶段、验证一个阶段；D 通过即交付首版。** 不要停在分析或脚手架。E 是后续兼容性工作，T 是独立的 Tauri 任务，不在首版顺手实现。

- 首版开关拟定为 `DEEPSEEK_CODE_BROWSER_BACKEND=native`。在这个模式下，整个 Browser 调用链**不启动、不探测、不连接 dsb、Java、Node.js、Playwright driver、Python、MCP 浏览器服务或 Desktop Bridge**。Chrome 自身的多进程和 V8 是正常的。此约束针对浏览器控制链路，不是删除仓库中所有 Node 工具或前端构建依赖。
- 仍只注册一个 `Browser`。模型发送一次 `code`，可使用 `await`、条件、循环、异常和返回值。不能让模型改写 Rust、提交 JSON 动作列表，或每次点击都重新请求模型。
- `native` 失败时明确报错，不自动调用旧后端、换浏览器或重放代码。`dsb` 值显式选旧路径；首版未设置时保持现有默认，其他值拒绝。开关来自受信宿主配置，不接受模型参数、页面或项目脚本替用户切换。不要修改用户全局环境、替换正式 `dcl`、停止共享服务、提交或推送，除非另有授权。
- 先在本任务记录建立第 6 节的验收表。每阶段补上命令、用例名、实际数量、结果、证据路径和待验证项。真实阻塞要留下最小复现及下一步，不放宽权限或伪造通过。

## 2. 调用链与代码落点

```text
模型 → Browser({code, args, ...}) → 现有加载策略、审批、Hook、会话及恢复检查
                                  ├─ dsb：原 HTTP 实现，保持兼容
                                  └─ native：同一 Rust 宿主内
                                      QuickJS（每次脚本一个受限上下文）
                                        ↓ 仅允许约定的浏览器操作和有界 JSON
                                      Rust 会话控制器（跨调用复用页面）
                                        ↓ Rustwright 原生 Rust API
                                      CDP / 本机 WebSocket ↔ Chrome
```

**区分两个 JavaScript 环境。** 外层代码在 QuickJS 中运行，拿到的是 Rust 提供的 `page` 等代理，不是 DOM。只有 `page.evaluate(fn, arg)` 中的函数在 Chrome 页面执行，能读 `document`，不能访问 QuickJS、宿主函数或外层闭包。不要把整段脚本交给 Chrome，也不要给每个脚本再起一个解释器进程。

| 入口（相对仓库根目录） | 已有行为与改造要求 |
|---|---|
| `crates/core/src/tools/browser/{mod,http,binding,output,save}.rs`、`save.js` | 当前 `Backend` 是 HTTP 客户端，`run` 将校验、启动、Vault 和发送混在一起。抽出共用入参校验，在任何 dsb 发现或凭据展开之前分流。保留原 HTTP 测试和旧绑定格式。 |
| `crates/core/src/native_engine/tool_loop/{builtins,setup,catalog,rendering,recovery}.rs` | 沿用 `Browser` 分发和 `vault::scope`。保留动态绑定提示、`Busy`、`OutcomeUnknown` 与只读检查，不用文本猜错误类型。 |
| `crates/core/src/native_engine/{engine_core,toolscript_job}.rs`、`crates/core/src/tools/mod.rs` | 覆盖默认常驻探测、按需 `ToolLoad`、压缩/恢复时重建、独立 ToolScript worker；不能只替换 `execute()`。`None` 现在可能意味着稍后 `Backend::discover()`，不等于选择 dsb。 |
| `crates/toolscript/src/{lib.rs,engine.rs,runtime.js,boundary.rs,host.rs}` | 复用 `rquickjs` 的资源限制、中断、异步回调及 JSON 边界。现有 `runtime.js` 还暴露通用工具和部分 Node 兼容 API，不能直接作为 Browser 环境。 |
| `Cargo.toml`、`crates/core/Cargo.toml`、`crates/cli/Cargo.toml` | 建议建 `crates/browser-native/`（包名 `deepseek-code-browser-native`），封装驱动、会话和脚本代理；core 负责权限、绑定、结果和 Vault。禁止底层反向依赖 core/Tauri。更新锁文件，检查 CLI 非 desktop 构建和不支持平台的依赖隔离。 |

以上新路径、配置名及新增测试名是**拟定接口**，不是仓库现有能力。模块内优先用简单枚举/小接口；首版只维护一个原生驱动，不同时引入多个 CDP 库。

## 3. 分阶段实施

### A. 验证原生驱动，先证明不需要 Node

1. 首选 [Rustwright 原生 Rust crate](https://github.com/Skyvern-AI/rustwright/blob/main/rust-native/README.md)，不是 npm、Python、CLI 或 MCP 绑定。查实际发布版本、许可证、依赖树、构建脚本、默认特性、遥测及启动参数，锁定通过测试的版本。不能把 Python API 等同于 Rust API。禁用遥测并验证无额外上报；不能依赖用户为运行 Browser 安装其他语言运行时或全局设置变量。
2. 用已安装的 Chrome/Chromium、独立非默认 `user-data-dir` 和临时调试端口。仅允许本机回环连接，校验最终 WebSocket 地址；不经代理、不跟随远端重定向、不开放公网调试、不加 `--no-sandbox`。可由 Rust 启动 Chrome 后用 `connect_over_cdp` 接入；区分“谁启动并拥有进程”与“库以何种方式连接”。不扫描或接管个人 Chrome、共享 dsb 的标签和资料。模型不能提供二进制路径、启动参数、CDP 地址或任意 CDP 方法。
3. 原生 API 有同步调用，放到专用受控线程，通过有界通道传递请求、截止时间和取消信号；不要阻塞 Tokio 执行器或在其上嵌套 `block_on`。验证库的超时、取消、断开及释放行为，不把丢弃 Rust future 当成撤销已发出的浏览器操作。
4. 使用本地 Rust 测试站点，跑真实导航、标题、参数化 `evaluate`、中文输入、点击、截图、第二次读取、关闭。证明无 Node/Java，记录实际进程树及连接。验证测试进程外的 Chrome 不受影响。

**决策点：** 如果 Rustwright 在实测版本上无法安全启动/取消、无法关闭遥测、依赖额外运行时或缺少首版必需操作，先记录具体版本、失败用例和证据。优先在同一小接口后换成 [chromiumoxide](https://github.com/mattsse/chromiumoxide) 并重跑 A；不保留双原生栈，不用 Node 兜底。若仍不满足硬条件，停止扩展并报告。仅缺 `getByRole` 等高层 API 不阻塞 A。

### B. 接入受限 QuickJS，跑通一段完整代码

- 建 Browser 专用初始化路径，共用 QuickJS 引擎基础，不改变普通 ToolScript 的行为。受信初始化脚本和用户源码分开求值，初始化后移除底层桥。禁止暴露 `tools.call`、`require`、文件、宿主网络、进程、环境变量、原始 CDP、任意命令转发或 Vault 解密入口。Rust 端再次校验操作名、参数、句柄归属及大小，不能仅靠隐藏 JS 属性。此限制不等于阻断网页自身的网络能力。
- QuickJS 上下文及其 future 不跨线程移动；按现有模型在专用线程运行，不能 `unsafe impl Send/Sync`。每次调用新建脚本上下文，只复用 Rust 持有的浏览器状态。限制堆、栈、累计调用、并发、日志及返回大小。Browser 源码上限为 1 MiB，现有 ToolScript 默认是 256 KiB，单独配置。`timeout_ms` 默认 300000，范围 1..900000，所有步骤共享剩余预算。同步死循环用 QuickJS interrupt 中止，异步等待和驱动也必须收到取消。
- 实测当前 QuickJS 能否可靠取得普通函数、箭头和 async 函数源码。`evaluate` 只传函数源码与独立 JSON 参数，禁止把参数拼成 JS；拒绝不可序列化值，明确闭包不可用。不能用正则切割用户脚本。跨环境异常、导航销毁上下文、页面 Promise 超时都要有界返回。
- 同一脚本的页面动作顺序执行。未 `await` 的调用、脚本抛错、取消或结束后，停止派发排队动作；已发送却无回执的操作按第 4 节处理。所有权、未知状态等关键错误不能被脚本 `catch` 吞掉后伪装成成功。

**首版最小脚本契约**（不宣称完整 Playwright 兼容）：

| 接口 | 行为 |
|---|---|
| `browserUse.args`、`browserUse.help()`、`browserUse.close({})` | 传 JSON 参数、列出真正支持的方法、只释放本任务拥有的资源；拒绝 `closeBrowser:true` 和服务管理。 |
| `page.goto(url)`、`page.title()`、`page.url()`、`page.evaluate(fn, arg?)` | 支持 `http:`、`https:`、`about:blank` 的明确导航，不允许把本地文件或浏览器特权页当作脚本目标。 |
| `page.fill(css, value)`、`page.click(css)`、`page.locator(css)` | Locator 至少有 `fill`、`click`、`count`、`textContent`、`waitFor`。操作前重新定位，单目标动作歧义报错，按动作等待可见、可用、可编辑、无遮挡；用浏览器输入事件，不以 DOM `.click()` 假冒真实点击。只重试观察，不重复已发送的输入。 |
| `page.screenshot()`、`state:true` | 截图由宿主存入受控产物目录，返回引用及尺寸，不允许模型任意写路径或返回整段 base64。状态仅含本任务有界摘要，说明字段，避免输出 URL 中凭据和敏感查询串。 |

验收脚本示例。`args.url` 由测试站点生成，页面插入延迟出现的输入框，提交后服务端计数并显示确认内容：

```js
await page.goto(browserUse.args.url);
const name = page.locator('#name');
await name.fill(browserUse.args.name);
await page.click('#submit');
await page.locator('#receipt').waitFor({ state: 'visible' });
return {
  title: await page.title(),
  receipt: await page.evaluate(id => document.getElementById(id).textContent, 'receipt')
};
```

要求服务端仅收到一次提交，值与包含中文、引号和换行的测试数据一致（使用 `textarea`）。下一次 `Browser` 只读同一页面，不能重载或重新提交。另测页面有两个按钮、遮挡、禁用、动态替换、无匹配、异常、死循环、超时和取消。未支持的 API 必须明确失败，不静默忽略参数或触发旧后端。

### C. 接入真实 `Browser`、会话与权限

1. 将“选择哪种后端”和“工具是否常驻”分开。原生模式只做有界本机可用性检查，不启动 Chrome、不写绑定、不读取 dsb 配置或探测其端口。显式禁用、按需加载、子代理限制、审批和 Hook 仍有效。工具定义按后端准确列出支持的 API，不能继续提示 `dsb -e` 或推荐未实现的 `expect`。同一会话工具定义稳定，任务号只进结果或动态提醒，不污染缓存前缀。
2. 保留输入 `code`、`args`、`description`、`timeout_ms`、`state`、`ensure_page`、`task_id` 及旧输入校验。`description` 只展示，不运行。先校验再启动；`ensure_page` 默认 true，首次获批才打开可见 Chrome，以后复用。无显示环境时明确提示；无头只在显式测试配置下使用，不能代替可见验收。`ensure_page:false` 绝不自动建页，无页时帮助和安全关闭可用，页面动作报错。
3. 使用数据根目录、会话、后端和任务 ID 确定归属。原生绑定与旧 `{base,id}` 文件分开，原子创建，禁止隐式迁移、覆盖或凭任务号接管；首版只接受匹配本会话已有原生绑定的显式 ID。原生任务只允许一个控制器，同时调用返回 `Busy`。跨进程用持有期锁或等效机制，不能只用进程内 `Mutex`。明确保留“有绑定 ≠ 有活页”。
4. 控制器寿命跨工具调用和模型轮次，不随单次 executor 销毁。首版不新建常驻服务；原宿主退出时清理自有 Chrome 和临时资料，恢复会话时可复用逻辑 ID，但不得假装原页面或登录态仍在。原页面失效要提示；只有确认旧实例已结束且允许建页时才能新建。关闭、崩溃、陈旧锁、第二进程竞争均须有测试。不按进程名杀浏览器，不删除不明目录或锁文件。
5. 独立 ToolScript worker 如果无法安全共享原生页面，首版明确拒绝该嵌套调用且零副作用，不暗中切 dsb 或另起同 ID 的浏览器；测试覆盖并在说明中标明。旧 dsb 嵌套调用继续工作。普通前台调用不得绕过原 `Browser` 的权限和恢复逻辑。
6. 复用 `output::render` 的显示语义：状态、绑定、结果、日志、失败步骤、产物，普通长输出预览 4000 字符并按原规则落盘。保持 CLI 可审阅代码、不展开参数值。单独处理敏感操作，不把敏感结果交给普通渲染或缓存。

### D. 真机验收、对比和交付

按第 5、6 节跑完原生与旧版回归。在 [browser-tool.md](browser-tool.md) 记录启用方式、示例、已支持 API、已知不兼容项、数据生命周期和切回办法；补充 [cli-regression-tests.md](cli-regression-tests.md) 中的原生场景。用本次构建的真实 `dcl`，不要误测系统安装版。**退出原生测试会话后，在新会话显式选 `dsb` 或取消开关即可回退；不迁移资料，不因切换重放旧操作。**

## 4. 不可降低的安全和失败语义

- **结果未知绝不重放。** Rust 控制器独立记录是否已派发可能产生副作用的动作（包括任意 `evaluate`）。断线、取消、超时、回执丢失或部分脚本完成后无法确认结果，返回可信的 `BrowserFailure::OutcomeUnknown`；停止余下动作，阻挡同批次的下一次提交。不要根据脚本、页面或日志打印的 `ok` / `errorCode` 判断。明确未派发的校验失败与 `Busy` 分开。
- 保留 `recovery.rs` 允许的精确检查：`{"code":"return await page.evaluate(() => location.origin)","ensure_page":false}`。只能检查同一已绑定活页，不新建页面、泄露完整地址或把新的空白页当恢复成功。只读检查不证明业务已成功，仍须核对服务端或页面回执。测试模拟“服务端已计数、浏览器回执丢失”，计数必须始终为 1。
- **首版 native 对凭据默认拒绝。** 对 `args` 中任何层级的 `vault://`、代码或键中的非法引用、固定 `browserUse.saveToVault()` 及尚不能安全实现的敏感模式，在解析原值、启动 Chrome 或运行脚本前报明确错误。原 dsb 授权、遮罩及保存逻辑不变。不要复制 `expand_args` 后将明文塞进通用 QuickJS、截图、日志或缓存。原生凭据能力放到 E 单独验收。
- 原生控制器只操作本任务拥有的目标。对调试地址、端口、profile、句柄和路径做宿主侧校验。不要把 CDP WebSocket 地址、Cookie、认证头或页面私密内容写到调试日志。测试只使用隔离数据目录、临时 profile、本机站点和假数据。禁止用共享服务或个人已登录浏览器做破坏性测试。

## 5. 如何验证

**新增自动化测试**：分别覆盖驱动、QuickJS、core 分发和真实 CLI。Linux 先按仓库当前回归文档初始化构建环境；Cargo 串行执行。以下为定位用命令，新增包和测试按最终命名同步更新。不能用筛选命中 0 条、全 ignored 或 mock 通过冒充真机通过。

```bash
cargo tree --locked -p deepseek-code-browser-native -e features
cargo test --locked -p deepseek-code-browser-native
cargo test --locked -p deepseek-code-core --lib -- tools::browser:: tool_loop::recovery:: browser_branch_and_denied_call_share_normal_dispatch
cargo test --locked -p deepseek-code-cli --test sessions_misc -- sdk::responses_offline_browser_loads_with_binding_hint sdk::responses_browser_exposes_binding_and_sends_code sdk::toolscript_approval::sdk_resident_browser_reaches_toolscript_worker
cargo test --locked -p deepseek-code-cli --test diagnostics -- stable_prefix::
cargo test --locked -p deepseek-code-cli --bin dcl -- browser_shows_description_references_and_code_without_argument_values
cargo check --locked -p deepseek-code-cli --all-targets
git diff --check
```

旧 dsb 用例在旧模式隔离运行。以上不替代仓库要求的相关必跑项；触及 Desktop 时另读 [desktop-regression-tests.md](desktop-regression-tests.md)。现有 `tools::browser::tests::live_owned_blank_page` 依赖独立 dsb 测试端口，**不是**原生证据。新增真实 Chrome 用例 `tools::browser::tests::live_native_owned_page`，并另用本地模拟模型驱动 `dcl` 完整完成发现、审批、执行、复用、拒绝、恢复和关闭。模拟模型不模拟 Chrome。

交付后应能这样复验（拟新增的两个可见浏览器用例需显式执行，测试自行隔离数据目录和端口）：

```bash
DEEPSEEK_CODE_BROWSER_BACKEND=native cargo test --locked -p deepseek-code-core --lib -- tools::browser::tests::live_native_owned_page --ignored --exact --nocapture
DEEPSEEK_CODE_BROWSER_BACKEND=native cargo test --locked -p deepseek-code-cli --test sessions_misc -- sdk::live_native_browser_without_dsb --ignored --exact --nocapture
```

每条都应实际运行 1 个指定测试。CLI 测试用当前构建的 `dcl`，显式传递后端选择到实际执行工具的进程，不能只给测试进程设置变量。

**零 Node 的反证测试**：在隔离的测试进程环境中让 `node`、`java`、`dsb`、`python` 不可用或替换为记录并失败的测试桩，不改系统程序；配置本地计数哨兵作为 `DSB_BASE_URL`，从 CLI 冷启动前开始观察直到退出。检查进程创建事件（包括短命程序及绝对路径）、本机连接、哨兵请求数和页面业务回执。分别验证常驻、按需、拒绝、失败、压缩/恢复和嵌套路径。只看某一时刻 `ps`、依赖树或后台已有服务是否在运行均不足以证明。不给真实业务会话做进程跟踪。

**性能对照**：用相同 Release 构建、Chrome 版本、可见模式、机器、本地页面和脚本，分别启用独立的 dsb 和 native。冷启动各至少 5 次，热操作预热后各至少 30 次，交替执行，报告样本数、成功率、冷启动中位数、热操作 p50/p95；分别测空调用、读取标题、表单提交与回执、截图。冷启动从获批派发到首次拿到标题，排除模型生成和人工审批。Linux 分列空闲/峰值内存：① dcl 相对同构建无 Browser 的增量，② 外部控制进程（旧版 JVM、Node 等），③ Chrome 进程树，④ 总计。优先 PSS（`smaps_rollup`），只能拿 RSS 时标明共享页重复计数；Swap 单列。未能取得可比基线时只报实测绝对值，不引用上游倍数，不宣称一定更快。若原生控制层没有省内存或明显变慢，定位原因，暂不建议切默认。

## 6. 需求 → 验收证据（开工时复制到任务记录）

| ID | 交付要求 | 最小可复核证据 |
|---|---|---|
| N1 | 全链路不依赖 Java/Node/dsb | A 的版本与依赖审计 + D 的进程事件、连接与哨兵 0 次，真实 Chrome 完成操作；失败时也无回退。 |
| N2 | 一次 JS 脚本完成业务 | B 的验收脚本、输入与回执一致、提交计数 1、截图可读；第二次调用读回同页。 |
| N3 | 受限 VM | 禁用接口不可达；带引号参数不变；死循环、永不解决的 Promise、内存上限、取消与未等待动作均可控，下一次脚本正常。 |
| N4 | 所有权与生命周期 | 两会话互不可见，跨进程竞争只一个成功；拒绝、仅加载和无页只读不启动；关闭、崩溃、恢复后无误接管。 |
| N5 | 不重放 | 注入回执丢失和脚本伪造错误；检查同批拦截、精确只读检查、无页不解锁，服务端仅计数一次。 |
| N6 | 权限与凭据 | 真实 CLI 批准/拒绝、Hook、嵌套限制、假 Vault 引用预拒绝，检查模型请求、历史、日志、截图及缓存无原值。 |
| N7 | 兼容与回退 | 原 dsb 测试、工具定义与前缀稳定、长输出、旧绑定未改、显式切回实测。 |
| N8 | 内存与延迟 | 两组原始样本、统计口径、成功率、分进程内存；未验证的系统和场景单列。 |

报告格式：`ID | 实现位置 | 命令/场景 | 实际结果与数量 | 证据路径 | 未验证/风险`。保留可复用证据到仓库规范指定的相邻 `dev-support/deepseek-code`，截图进其 `assets/`，一次性文件放 `./temp/`。不要把原始敏感数据或大日志提交仓库。N1–N7 中任一关键项失败，不能称首版可用；N8 缺基线不能声称提速或节省比例。

## 7. 后续独立任务（不阻塞首版）

**E：生产兼容与默认切换。** 先统计真实非敏感脚本所需能力，按使用频率补 `getByRole`、`getByLabel`、`expect`、`context.pages()`、多标签、iframe、上传下载、具名资料与安全恢复。定位按可访问名称、角色及严格匹配定义测试，不能把文本搜索当完整角色定位。独立完成 worker 跨进程所有权及 Vault：仅授权本机前台、目标来源核实、凭据只进受限填写路径、无原值回显；保存复用 `save.js` 的同次 HTTPS 来源校验、唯一可见元素、页内加密和宿主认证解密。验证拒绝、篡改、过期、失焦/导航、失败不重放与全链路无泄漏。覆盖真实工作流与各目标平台后，另行决定是否将新会话默认改为 native，不自动迁移旧会话。

**T：控制 Tauri 自身的 WebView。** 与“让 Desktop 调用原生 Browser 控制外部 Chrome”是两件事。Windows WebView2 可在隔离测试应用中显式开启回环 CDP，验证 Rust 附加现有目标并仅断开、不关闭宿主；Linux WebKitGTK、macOS WKWebView 不能假设支持 Chromium CDP。对自有应用另评估仅测试构建启用、可认证且按窗口限定的 `eval` + IPC，或平台 WebDriver；原生对话框沿用 Computer Use。禁止在正式构建默认开放调试端口或通用脚本入口。

### 供执行者核对的上游资料

- [Rustwright 原生 Rust 接口与限制](https://github.com/Skyvern-AI/rustwright/blob/main/rust-native/README.md)
- [Rustwright Chromium：启动与 CDP 连接](https://docs.rs/rustwright/latest/rustwright/struct.Chromium.html)
- [Rustwright Browser：页面枚举与关闭语义](https://docs.rs/rustwright/latest/rustwright/struct.Browser.html)
- [Rustwright Page：核对实际可用方法](https://docs.rs/rustwright/latest/rustwright/struct.Page.html)
- [Playwright 官方：WebView2 通过 CDP 连接](https://playwright.dev/docs/webview2)
- [Tauri 各平台 WebView 内核](https://v2.tauri.app/reference/webview-versions/)
- [Tauri WebDriver 方案及平台差异](https://v2.tauri.app/develop/tests/webdriver/)
