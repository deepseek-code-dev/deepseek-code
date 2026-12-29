---
name: dc-browser-use-docs
description: Browser 工具和 browser-use 命令使用指南。dcl 内置原生浏览器（QuickJS + CDP，不需要 dsb、Node.js 或任何服务）：页面快照和 @引用、iframe 与 Shadow DOM、多条件等待和页面差异、一次调用完成多步、Vault 登录、人机验证、结果未知时的恢复、持久 profile 和 Chrome 扩展、页面事件、截图、连接本机或远程已有浏览器，以及独立 browser-use 命令（含 ZeroOmega 代理配置案例）。
---

# Browser

`Browser` 是 dcl 的内置工具，直接调用即可：不要先运行 dsb、不要手动启动服务，也不要用 Bash 探测浏览器。每次调用运行一段异步 JavaScript（`code` 是函数体，顶层 `await`，用 `return` 返回需要的字段）。参数放 `args`，脚本里用 `browserUse.args` 读取，不要拼进代码。第一次调用会自己打开一个 Chrome 页面，之后同一会话一直用这个页面。

不确定写法时运行 `{"code":"return browserUse.help('topics')","ensure_page":false}`，再看具体主题，例如 `browserUse.help('snapshot')`。

## 推荐流程：快照、引用、一次做完

```json
{"code":"await page.goto(browserUse.args.url); return await browserUse.snapshot();","args":{"url":"https://example.test/login"}}
```

快照列出页面上能操作的元素，每个带 `@数字` 引用、角色、名称和状态，跨域 iframe、Shadow DOM 和弹出的对话框也在里面。下一次调用直接用引用：

```json
{"code":"await page.fill('@1', browserUse.args.account); return await page.clickAndObserve('@2');","args":{"account":"demo"},"ensure_page":false}
```

- 引用在元素存在期间不变；元素或页面被替换后用旧引用会报 `STALE_REF`，什么也不做，重新拿一次快照。
- `browserUse.snapshot({mode: 'diff'})` 或 `browserUse.observe()` 只返回和上次快照相比的变化；没变化时只有 `OK · unchanged`。
- `page.clickAndObserve(目标)` 点击一次并返回点击后的变化，表单校验拦下提交时会直接说明。
- 能预期的步骤写在一次调用里：打开、填写、提交、等待结果、读取回执。
- 只返回需要的字段，不要返回整页 HTML。默认输出很短：成功又没有返回值时只有 `OK`。需要更多信息时加 `"output":"normal"` 或 `"debug"`。

## 等待页面变化

- 不要用固定延时。等一个结果用 `locator.waitFor()`；结果可能有几种时用 `page.waitForAny([...])`，返回先出现的那个：

```js
await page.click('#next');
return await page.waitForAny([
  { type: 'password' }, { type: 'verification-code' }, { type: 'error' },
  { type: 'navigation' }, { text: '已登录', as: 'signed-in' },
], { timeout: 10000 });
```

- `browserUse.observe({until: 'stable'})` 等页面稳定后返回变化。
- 网络：先创建等待，再做触发它的操作，最后 await：`const r = page.waitForResponse('**/api/items*'); await page.click('#load'); const res = await r; return await res.json();`。`page.waitForRequest` 同理。
- 下载：`const d = page.waitForDownload(); await page.click('#export'); return await d;` 得到保存路径。
- 已经发生的事用 `browserUse.events({types, since})` 读：console、pageerror、request、response、requestfailed、dialog、download，按时间排序，地址已脱敏，不含请求头、正文和 cookie。把返回的 `next` 作为下次的 `since` 只取新事件。不支持 `page.on` 和 `waitForEvent`。

## 定位与操作

| 对象 | 方法 |
|---|---|
| 定位 | `@引用`、`page.locator(css)`、`getByRole(role, {name})`、`getByText`、`getByLabel`、`getByPlaceholder`、`getByTestId`、`getByAltText`、`getByTitle`，可链式缩小，`nth(i)`、`first()`、`last()` |
| 操作 | `fill`、`clear`、`click`、`dblclick`、`hover`、`press(键或组合键)`、`type`、`check`、`uncheck`、`selectOption`、`setInputFiles`、`dragTo`、`scrollIntoViewIfNeeded`、`screenshot()` |
| 读取 | `textContent`、`innerText`、`getAttribute`、`inputValue`、`isVisible`、`isEnabled`、`isChecked`、`count`、`evaluate(fn(el, arg))` |
| 断言 | `expect(locator).toBeVisible()`、`toHaveText`、`toHaveValue`、`toHaveCount` 等，`expect(page).toHaveURL/toHaveTitle`，支持 `.not` |
| `page` | `goto`、`goBack`、`goForward`、`reload`、`title()`、`url()`、`content()`、`evaluate(fn, arg)`、`frameLocator(css)`、`frames()`、`waitForURL`、`waitForLoadState`、`keyboard.press/type`、`handleDialogs`、`dialogs()`、`waitForPopup()`、`pdf()` |
| `browserUse` | `args`、`help`、`snapshot`、`observe`、`events`、`frames`、`signInState`、`getBrowserState`、`status`、`newTab`、`targets`、`attach`、`closeTab`、`detach`、`close`、`extensions`、`openExtensionPage`、`resumeAfterVerification` |

- 定位必须正好匹配一个元素。匹配到多个会报 `AMBIGUOUS` 并列出候选（带引用），选其中一个再做。
- `click`、`fill` 默认最多等 6.5 秒，直到元素可见、可用、没有被遮挡，然后发送真实的鼠标和键盘输入。失败会说明原因：`not_found`、`disabled`、`covered`、`not_editable`、`not_visible`。
- `page.evaluate` 的函数在页面里运行，看不到脚本里的变量，要用的值作为第二个参数传入。
- 调用不存在的方法会直接报 `unsupported`，不会静默返回 `undefined`。

## iframe 和 Shadow DOM

- 快照已经包含所有 iframe（同域、跨域、独立进程的都算）和打开的 Shadow DOM，直接用引用最简单。
- 也可以 `page.frameLocator('#pay').getByLabel('卡号').fill(…)`，嵌套 iframe 就链式写多层。`browserUse.frames()` 列出所有 frame（地址脱敏、所属进程、是否被遮挡）。
- 被页面上打开的模态框挡住的 iframe 不能操作，会报 `covered`，先处理对话框。
- 普通 CSS 和 `getBy*` 会穿透打开的 Shadow DOM；封闭的 Shadow DOM 读不到。

## 标签页和弹窗

- 页面打开新标签（含 OAuth 登录弹窗）时：`const p = page.waitForPopup(); await page.click('#connect'); await p;` 之后的 `page` 就是新标签。弹窗自己关掉后，下一次读取会回到剩下的标签并提示；这时的操作不会发出，先看页面再做。
- `browserUse.newTab(url)` 在这个任务自己的浏览器里开新标签；`browserUse.targets()` 列出标签，另一次调用里 `browserUse.attach({targetId})` 切过去。
- 对话框：alert 总是确认；confirm、prompt、beforeunload 默认取消，要确认先 `page.handleDialogs({confirm: 'accept'})`。

## 结果未知与恢复

- 校验错误（参数、选择器、不支持的方法）在发送任何操作之前就会拒绝，报 `NOT_DISPATCHED` 或 `NOT_RUN`，改正后可以重试。
- 报 `OUTCOME_UNKNOWN` 说明某个可能改变页面的操作已经发出、结果不知道。绝不重放同一段脚本。先做只读检查，例如 `{"code":"return await page.evaluate(() => location.origin)","ensure_page":false}`，再在页面或服务端核对业务结果。
- 脚本自己 `catch` 掉错误再返回成功，结果仍然算未知。
- `Busy` 表示同一会话的另一次调用正在运行。等它结束，不要强制重启。
- 页面所在的浏览器退出后，`ensure_page:false` 不会新开页面；省略它会开新页面，临时 profile 的登录状态不会带过来。

## Vault 登录

- 凭据写成 `args` 里的 `vault://名称/字段`，脚本用 `browserUse.args` 取值。这次调用的结果、日志、报错和对话框都不回传，只说成功或第几步失败，并附一行固定的 `Sign-in state:` 说明页面接下来要什么。之后用不带 Vault 参数的调用查看页面。
- `page.url()` 是异步调用，填写前用 `(await page.url()).startsWith('https://example.com/')` 核对实际可信来源，跳转后重新核对。CSS 选择器末尾的 `:visible` 在严格匹配和 `nth()` 之前过滤隐藏元素，不排除遮挡。多种可能结果用 `page.waitForAny()`，不是 `locator.or()`。
- `browserUse.signInState()` 返回固定词（如 `password_required`、`verification_required`、`credentials_rejected`），不返回页面文字。`browser_rejected` 表示网站拒绝当前浏览器，不是密码错误。停止重试，请用户用受支持的普通浏览器（不启用远程调试）手动登录，不要修改安全设置或自动关闭用户窗口。
- `browserUse.saveToVault()` 和 `browserUse.openLoginLink()` 只能在 HTTPS 页面上、由用户直接发起的调用里用，详见 dc-vault。
- ToolScript、子代理和远程主机（`host:"remote"`）里不能用 Vault。浏览器里有用户没信任的扩展时会报 `VAULT_EXTENSIONS`。

## 人机验证

- 页面要求证明“你是人”时，`goto` 会报 `human_verification`。不要点击、绕过或破解验证，告诉用户在打开的 Chrome 窗口里自己完成。
- 用户说完成后，新的一次调用里执行 `return await browserUse.resumeAfterVerification()`，它只等待验证消失，不发送任何输入。

## 地址和隐私

- 结果里的地址会隐去敏感参数（令牌、code、state、签名、密码等），普通业务参数和 `#/路由` 保留。被隐去的值显示成 `{browser.env.名字}`，原样传回 `page.goto()` 就能用，值本身不会出现在对话里。
- 不要返回 cookie、token 或整页内容。

## Profile 和生命周期

- DCL 交互命令：`/browser status` 查看连接，`/browser connect 名字` 接管正在运行的本机 CLI 会话，`/browser disconnect` 归还控制。`/browser display :N` 在已确认的桌面启动 Chrome，`/browser close` 结束本任务启动的浏览器。无需重启 DCL。
- 默认是临时 profile，关闭后删除。要保留登录状态，在调用里传 `"profile":"名字"`（和 `code` 并列，不写在代码里）。同一个 profile 一次只能被一个任务用，否则报 `PROFILE_BUSY`；已有页面用的是别的 profile 时报 `PROFILE_MISMATCH`，先 `browserUse.close({})`。
- `browserUse.status()` 说明当前用的 profile、浏览器和标签。`browserUse.close({})` 结束这个任务启动的浏览器（持久 profile 保留）；`closeTab()` 只关这个任务能关的标签；`detach()` 断开接管的别人的标签，不关闭它。
- 持久 profile 和独立命令 `browser-use start --session 名字` 共用 `~/.local/state/browsers/profiles/名字`（设置了 `XDG_STATE_HOME` 时为其下的 `browsers/profiles/名字`，`BROWSER_USE_HOME` 优先，使用其下的 `profiles/名字`）。另起浏览器前先关闭原浏览器。独立命令默认 `default`，内置工具仍默认临时。
- 接管用户授权的本机 CLI 会话（Unix）：先传 `{"session":"名字","code":"return await browserUse.status()"}`，不传 `profile` 或 `display`。任务有绑定不代表有页面。确认标签页和 HTTPS 来源后，后续调用省略 `session`，需要 Vault 时另发前台调用，设 `ensure_page:false`。接管期间 CLI `run` 报 `BUSY`，结束时 `await browserUse.detach()` 释放控制权、保留原标签页。切换前先断开，不能替换其他任务的页面。
- SSH 下接管已有会话不需要 `DISPLAY`。新启动可见 Chrome 时，只在用户确认的 Linux 本地 X11 桌面上，首次普通调用传 `display`（格式 `:N`，N 为已核实的编号）。不要猜测显示器或在代码中传调试地址。
- 用户在终端里管理：`dcl browser profiles`、`browser-use profiles`。`dcl browser delete-profile 名字 --yes` 和独立命令的 `stop --delete-profile` 删除的是同一份资料。不要替用户删除 profile。

## Chrome 扩展

- 扩展只装在持久 profile 上，由用户在终端设置，脚本不能安装：`dcl browser extensions add --profile 名字 解压目录`，还有 `list`、`remove`、`enable`、`disable`、`trust`（允许它和 Vault 同在）、`on`（让这个 profile 保留用户从 Chrome 网上应用店装的扩展）、`off`。临时 profile 没有扩展。
- 脚本里：`browserUse.extensions()` 列出扩展和它们的 options/popup 页；`browserUse.openExtensionPage({id, page: 'options'})` 打开选项页，之后像普通页面一样操作。扩展和设置在浏览器重启后都还在，不同 profile 互不影响。
- 完整案例：[ZeroOmega 安装与自动切换](references/cases/zeroomega-proxy-setup.md)。

## 截图、上传、下载

- 优先用快照。`page.screenshot({fullPage})` 和 `locator.screenshot()` 把图片存到受控目录并返回路径；调用里加 `"attach_images":true` 会把这次调用最后两张截图附给你看（带 Vault 参数的调用不行）。
- `locator.setInputFiles('/路径/a.jpg')` 可以上传本机任何文件，敏感文件除外（SSH/GPG 密钥、证书、`.env`、云凭据、密码库、浏览器 profile 等，报 `sensitive_file`）。

## ToolScript、远程项目、已有浏览器

- ToolScript 里的 `tools.call('Browser', …)` 由当前会话执行，用的是同一个页面，但不能用 Vault 和登录链接。
- 远程项目（`dcl --ssh`）里 Browser 默认在用户自己的电脑上运行；要访问只有远程主机能到的页面或调试端口，传 `host:"remote"`，那台主机上需要有 Chrome。
- 连接已有浏览器由运行 dcl 的人配置，模型不能在脚本里指定地址：`DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT=http://127.0.0.1:9222`（远程地址还要 `DEEPSEEK_CODE_BROWSER_CDP_ALLOW_REMOTE=1`，最好走 SSH 隧道）。连接后默认新开一个标签，只控制它；要操作对方已打开的页面先 `browserUse.targets()`，再 `browserUse.attach({targetId})`。

## 独立 browser-use 命令

给其他程序或 agent 用，和内置 Browser 是同一个引擎：

```bash
browser-use start [--headless] [--extension 解压目录]
browser-use <<'JS'
await page.goto('https://example.com');
return await browserUse.snapshot();
JS
browser-use snapshot | profiles | extensions | doctor | status | stop
```

- `run` 和省略 `run` 的调用默认 `compact`。解析完整回复（含 `targetId` 或 `--state`）必须显式传 `--json`；`--debug` 缩进显示。支持 `--output compact|json|debug`。`serve` 始终是一行一个 JSON 的请求和回复。用 `browser-use 子命令 --help` 查参数。
- `start --extension` 会记住扩展，之后 `start` 自动带上；`--no-extensions` 不带。`doctor` 检查 Chrome、用户、显示器和会话状态。
- Linux 迁移 profile 时保留原密码存储方式；使用系统密钥环的 profile 需保留 `.use-system-keyring`。`doctor --session 名字` 只检查当前桌面总线默认密钥环锁定状态，不读取凭据，也不能证明网站仍登录。
- CLI 不接受 Vault 引用。
