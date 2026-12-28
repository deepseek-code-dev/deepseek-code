---
name: dc-browser-use-docs
description: Browser 工具和 browser-use 命令使用指南。写一次完成业务的页面脚本，选择器与等待，读取页面状态和截图，处理失败、结果未知和人机验证；说明原生后端（QuickJS + CDP）与 dsb 后端的差别、连接本机或远程 Windows/Linux 上已有浏览器的配置，以及宿主开启的扩展页面和文件上传（含 ZeroOmega 代理配置案例）。
---

# Browser

`Browser` 每次运行一段异步 JavaScript（`code` 是函数体，顶层 `await`，用 `return` 返回需要的字段）。参数放 `args`，脚本里用 `browserUse.args` 读取，不要拼进代码。一次调用里把可预期的步骤写完：打开、填写、提交、等待回执、读取结果。

```json
{"code":"await page.goto(browserUse.args.url); await page.fill('#q', browserUse.args.q); await page.click('#go'); await page.locator('#result').waitFor(); return await page.locator('#result').textContent();","args":{"url":"https://example.test/search","q":"关键词"},"state":true,"description":"搜索并读取结果"}
```

先看工具说明里写的是哪种后端。说明里有 `native backend` 的是原生后端，否则是 dsb 后端。不确定时运行 `{"code":"return browserUse.help()","ensure_page":false}`。

## 原生后端能用的 API

| 对象 | 方法 |
|---|---|
| `page` | `goto(url)`（只限 http、https、about:blank，以及宿主开启的扩展页面）、`frameLocator(css)`、`waitForResponse`、`waitForRequest`、`waitForDownload`、`waitForPopup()`、`handleDialogs()`、`dialogs()`、`pdf()`、`dragAndDrop(a, b)`、`goBack()`、`goForward()`、`reload()`、`title()`、`url()`、`content()`、`evaluate(fn, arg)`、`waitForURL(网址、通配符或正则)`、`waitForLoadState()`、`waitForTimeout(ms)`、`keyboard.press/type`、`screenshot({fullPage})`，以及按 CSS 直接操作的 `fill`、`click`、`press`、`selectOption` 等 |
| 定位 | `page.locator(css)`、`getByRole(role, {name})`、`getByText`、`getByLabel`、`getByPlaceholder`、`getByTestId`、`getByAltText`、`getByTitle`，可以链式缩小范围，可用 `nth(i)`、`first()`、`last()` |
| locator 操作 | `fill`、`clear`、`click`、`dblclick`、`hover`、`press(key 或组合键)`、`type(text)`、`check`、`uncheck`、`selectOption(value)`、`setInputFiles(路径或路径数组)`、`dragTo(locator)`、`scrollIntoViewIfNeeded`、`screenshot()` |
| locator 读取 | `textContent`、`innerText`、`innerHTML`、`getAttribute`、`inputValue`、`isVisible`、`isEnabled`、`isChecked`、`boundingBox`、`count`、`waitFor({state})`、`evaluate(fn(el, arg))` |
| 断言 | `expect(locator)` 的 `toBeVisible`、`toBeHidden`、`toBeEnabled`、`toBeDisabled`、`toBeChecked`、`toHaveText`、`toContainText`、`toHaveValue`、`toHaveCount`、`toHaveAttribute`、`toHaveClass` 等，`expect(page)` 的 `toHaveURL`、`toHaveTitle`，都支持 `.not`，默认重试 5 秒，只观察不操作 |
| `browserUse` | `args`、`help()`、`getBrowserState({includeElements:true})`、`close({})`、`targets()`、`attach({targetId})`、`resumeAfterVerification({timeout})` |

`press` 按一个键或组合键：Enter、Tab、Escape、Backspace、Delete、Insert、方向键、Home、End、PageUp、PageDown、Space、F1 到 F12 或单个字符，前面可以加 `Control+`、`Shift+`、`Alt+`、`Meta+`、`ControlOrMeta+`，例如 `Control+A`、`Shift+Tab`。`<select>` 用 `selectOption`，按 value 或可见文字选择，`fill` 对它会立即报 `not_editable`。

调用不存在的方法会直接报 `unsupported`，不会静默返回 `undefined`。原生后端没有按索引点击、`page.on`、`waitForEvent`、跨进程的跨域 iframe、命名 profile 和 `attach_images`，也不会替人完成人机验证。`page.route` 和 `context` 的 cookie 接口要宿主开启才能用。

## 等待、弹窗、iframe、下载

- **等网络：** 先创建等待，再做触发它的操作，最后 await：`const r = page.waitForResponse('**/api/items*'); await page.click('#load'); const res = await r; return await res.json();`。也有 `res.status()`、`res.ok()`、`res.text()` 和 `page.waitForRequest`。
- **下载：** 同样先 `const d = page.waitForDownload()`，点击后 `await d`，得到保存路径和网站给的文件名。只在 browser-use 自己启动的 Chrome（或宿主给了下载目录）里可用。
- **新标签：** 页面打开新标签后，`await page.waitForPopup()` 会切过去，之后的 `page` 就是新标签。
- **对话框：** alert 总是确认；confirm、prompt、beforeunload 默认取消。要确认就先 `await page.handleDialogs({confirm: 'accept', prompt: 'accept', promptText: '内容'})`，`page.dialogs()` 能看到最近的对话框。
- **iframe：** `page.frameLocator('#frame').getByLabel('姓名').fill('…')`。跨域且在独立进程里的 iframe 会报 `cross_origin_frame`，这时直接打开它的地址，或用 `targets()`、`attach()`。
- **拖拽：** `await page.locator('#a').dragTo(page.locator('#b'))`。
- **PDF：** `await page.pdf()` 返回保存路径。
- **请求拦截和 cookie：** 宿主开启后才能用。`page.route('**/api/*', {fulfill: {json: {...}}})`、`{abort: true}`、`{continue: {headers}}`，`page.unroute()` 取消；`context.cookies()`、`context.addCookies([...])`、`context.clearCookies({name})`。

## Vault（dcl 原生后端）

- 和 dsb 后端一样：凭据写成 `args` 里的 `vault://名称/字段`，脚本用 `browserUse.args` 取值。这次调用的结果、日志、报错和对话框都不回传，只说成功或第几步失败；之后用不带 Vault 参数的调用查看页面。
- `browserUse.saveToVault()` 和 `browserUse.openLoginLink()` 的写法、参数和限制与 dsb 后端相同，只能在 HTTPS 页面上用。独立的 browser-use 命令不接受 Vault 引用。

## 选择器与等待

- 优先用 `getByRole`、`getByLabel`、`getByText` 这类按用户所见来定位的写法，比长 CSS 路径更稳。名字和文字默认不区分大小写、按包含匹配，要精确匹配传 `{exact: true}`，也可以传正则。
- 定位必须正好匹配一个元素。匹配到多个会报 `several_matches`：换更精确的 CSS，或者确实要第几个时用 `nth(i)`、`first()`、`last()`（负数从末尾数）。
- 不知道选什么时，先读状态：`return await browserUse.getBrowserState({includeElements:true})`。每个可操作元素带角色、名称和一个已验证唯一的 `selector`，下一步直接用这个选择器。不要按索引操作，索引在导航后会失效。
- `click`、`fill` 默认最多等 6.5 秒，直到元素可见、可用、没有被遮挡，然后发送真实的鼠标和键盘输入。超时会说明原因：`not_found`、`disabled`、`covered`、`not_editable`、`not_visible`。可以传 `{timeout: 毫秒}`。
- 用 `locator(css).waitFor()` 等待结果出现，不要用固定延时。
- 每次调用最多 200 个页面步骤，总时长由 `timeout_ms` 控制（默认 300000）。

## page.evaluate

函数在页面里运行，看不到脚本里的变量。要用的值作为第二个参数传入，必须能转成 JSON：

```js
const id = browserUse.args.id;
return await page.evaluate(id => document.getElementById(id).textContent, id);
```

写成 `page.evaluate(() => document.getElementById(id))` 会在页面里报 `id is not defined`。没有限时的页面调用 90 秒后按结果未知处理。

## 结果、截图与状态

- 只返回需要的字段，不要返回整页 HTML。
- `state:true` 会附上最终 URL（去掉查询串）和标题，适合点击、填写或导航之后。
- `page.screenshot()` 不接受参数，宿主把图片存到受控目录，返回路径和尺寸。
- 页面弹出的 alert 会被接受，confirm、prompt、beforeunload 会被取消，结果里的 `notices` 会说明。页面打开新标签页时只报告，原页面继续受控。下载一律拒绝。

## 失败与不重放

- 校验错误（参数、选择器写法、不支持的方法、Vault 引用）在发送任何操作之前就会拒绝，可以改正后再试。
- 报 `OUTCOME_UNKNOWN` 说明某个可能改变页面的操作已经发出、结果不知道。绝不重放同一段脚本。只能先做只读检查，例如 `{"code":"return await page.evaluate(() => location.origin)","ensure_page":false}`，然后在页面或服务端核对业务结果。
- 脚本自己 `catch` 掉错误再返回成功，结果仍然算未知。
- `Busy` 表示同一会话的另一次调用正在运行，或者另一个 dcl 进程控制着这个会话的页面。等它结束，不要强制重启。
- 页面所在的浏览器退出或崩溃后，绑定还在，但页面没了。`ensure_page:false` 时不会新开页面；需要时省略它，会开一个新页面，原来的登录状态不会带过来。

## 人机验证

- 页面要求证明“你是人”（Cloudflare、reCAPTCHA、hCaptcha 等验证页或验证框）时，`goto` 会报 `human_verification`，`getBrowserState()` 的结果里也会有 `humanVerification`。
- 不要尝试点击、绕过或破解验证。告诉用户在打开的 Chrome 窗口里自己完成。
- 用户说完成后，在新的一次调用里执行 `return await browserUse.resumeAfterVerification()`。它只等待验证消失（默认最多 120 秒，可传 `{timeout}`），不发送任何输入，通过后返回 `{cleared:true, url, title}`，然后接着做原来的事。
- 无头浏览器没有窗口，人无法完成验证。

## 扩展页面与文件上传

扩展只有宿主能在命令行打开，脚本不能自己打开，目前只有独立的 `browser-use` 命令支持。上传在 browser-use 和 dcl 原生后端里都能用。

- `browser-use start --extension 目录` 加载未打包的扩展（可重复），返回 `extensions` 里的扩展 ID；之后脚本可以 `page.goto('chrome-extension://ID/options.html')`。别的扩展的页面一律拒绝。连用户自己的浏览器时用 `--allow-extension ID`，browser-use 不往别人的浏览器里装扩展。
- `locator.setInputFiles('/路径/a.jpg')` 或 `page.setInputFiles(css, ['a.txt', 'b.txt'])` 可以上传本机任何文件，敏感文件除外：SSH 和 GPG 密钥、`.pem` 等证书和密钥文件、`.env`、`.netrc`、云服务和包仓库凭据、shell 历史、密码库、浏览器 profile 和 dcl 自己的数据目录，这些报 `sensitive_file`。相对路径先找暂存区，再找当前目录。每个文件最大 50MB，最多 32 个；目标必须是 type=file 的 input，单选框只能放一个文件。
- 浏览器在另一台机器上时（`--endpoint` 连的浏览器），文件内容会直接送进页面，不需要文件在那台机器上。
- 暂存区对应 dsb 的 upload 接口：`browser-use upload 文件 [--name 新名字]`、`browser-use upload --stdin --name 名字`、`browser-use uploads`、`browser-use upload --delete 名字`；`serve` 里用 `{"op":"upload","filename":…,"contentBase64":…}`。回执里的 `relativePath` 可以直接交给 `setInputFiles`。
- 宿主传 `--upload-dir 目录` 时，只能上传这个目录和暂存区里的文件，其他报 `outside_upload_dir`。
- 完整案例：[ZeroOmega 安装与自动切换](references/cases/zeroomega-proxy-setup.md)。

## 连接已有的浏览器（本机或远程 Windows/Linux）

由运行 dcl 的人配置，模型不能在脚本里指定地址。

```bash
export DEEPSEEK_CODE_BROWSER_BACKEND=native
export DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT=http://127.0.0.1:9222   # 或 ws://…/devtools/browser/<id>
```

- 对方浏览器用 `--remote-debugging-port=9222` 启动。新版 Chrome 只在本机回环地址上监听调试端口，远程机器上的浏览器通过 SSH 隧道转到本机端口最稳妥：`ssh -N -L 9222:127.0.0.1:9222 user@remote-host`。
- CDP 协议本身没有认证。地址不在本机时，必须同时设置 `DEEPSEEK_CODE_BROWSER_CDP_ALLOW_REMOTE=1` 才会连接；不要把调试端口直接暴露在网络上。也支持 `https://` 和 `wss://`，证书按公共根证书校验。
- 连接后默认新开一个标签页，只控制这个标签，关闭时只关这个标签，不关对方的浏览器，也不改对方浏览器的下载设置。
- 要操作对方已经打开的页面（包括 Windows 上开启了 CDP 的 WebView2 应用）：先 `return await browserUse.targets()` 列出页面，再用另一次调用 `{"code":"return await browserUse.attach({targetId: browserUse.args.id})","args":{"id":"…"},"ensure_page":false}` 切换过去。接管的页面关闭时只断开连接。
- macOS 的 WKWebView 和 Linux 的 WebKitGTK 不支持 CDP，连不上。
