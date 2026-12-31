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
- 点击或选文件后页面要加载数据时，在同一次调用里等到结果再读，例如 `await page.waitForFunction(() => !document.querySelector('#save').disabled)`。立刻读取往往只看到“加载中”，还得多调用一次。
- 快照会列出文件选择框（`file input`），网站把它藏在按钮后面时也会列出。直接 `await page.setInputFiles('@N', 路径)`，不要点那个按钮。
- 只返回需要的字段，不要返回整页 HTML。默认输出很短：成功又没有返回值时只有 `OK`。需要更多信息时加 `"output":"normal"` 或 `"debug"`。

用 `page.waitForAny([{type:'account'},{type:'password'},{type:'verification-code'},{type:'error'}], {frames:'all',timeout:10000})` 跨框架等登录步骤，返回 `matched`、`index`、框架路径 `frame` 和可用时的 `ref`。普通等待默认只看当前文档。用 `await page.inspect('@3')` 或 `await locator.inspect()` 查可操作性、遮挡和焦点，不读值。`page.evaluate(fn, arg)` 的函数在页面内运行。

## 结果未知与恢复

- 校验错误（参数、选择器、不支持的方法）在发送任何操作之前就会拒绝，报 `NOT_DISPATCHED` 或 `NOT_RUN`，改正后可以重试。
- 报 `OUTCOME_UNKNOWN` 说明某个可能改变页面的操作已经发出、结果不知道。绝不重放同一段脚本。先做只读检查，例如 `{"code":"return await page.evaluate(() => location.origin)","ensure_page":false}`，再在页面或服务端核对业务结果。
- 脚本自己 `catch` 掉错误再返回成功，结果仍然算未知。
- `BROWSER_BUSY`：等当前调用结束。`BROWSER_OWNED_ELSEWHERE`：回到持有页面的终端，不要在这里重试或强制重启。`PROFILE_BUSY`：不要抢占其他任务的 profile。
- 页面所在的浏览器退出后，`ensure_page:false` 不会新开页面；省略它会开新页面，临时 profile 的登录状态不会带过来。

## Vault 登录

- 凭据写成 `args` 里的 `vault://名称/字段`，脚本用 `browserUse.args` 取值。这次调用的结果、日志、报错和对话框都不回传，只说成功或第几步失败，并附一行固定的 `Sign-in state:` 说明页面接下来要什么。之后用不带 Vault 参数的调用查看页面。
- `page.url()` 是异步调用，填写前用 `(await page.url()).startsWith('https://example.com/')` 核对实际可信来源，跳转后重新核对。CSS 选择器末尾的 `:visible` 在严格匹配和 `nth()` 之前过滤隐藏元素，不排除遮挡。多种可能结果用 `page.waitForAny()`，不是 `locator.or()`。
- `browserUse.signInState()` 返回固定词（如 `password_required`、`verification_required`、`credentials_rejected`），不返回页面文字。`browser_rejected` 表示网站拒绝当前浏览器，不是密码错误。停止重试，请用户用受支持的普通浏览器（不启用远程调试）手动登录，不要修改安全设置或自动关闭用户窗口。
- 内嵌登录先核实主页面和 `await page.frame({name:'login'}).url()` 的 HTTPS 来源；`title()`、`name()` 也要 `await`。只填当前可操作的字段，按步骤等待，不逐个试点。需要本人验证时保留页面，不索要聊天验证码；用户确认后只读核对业务结果再继续。
- `browserUse.saveToVault()` 和 `browserUse.openLoginLink()` 只能在 HTTPS 页面上、由用户直接发起的调用里用，详见 dc-vault。
- ToolScript、子代理和远程主机（`host:"remote"`）里不能用 Vault。浏览器里有用户没信任的扩展时会报 `VAULT_EXTENSIONS`。

## 人机验证

- 页面要求证明“你是人”时，`goto` 会报 `human_verification`。不要点击、绕过或破解验证，告诉用户在打开的 Chrome 窗口里自己完成。
- 用户说完成后，新的一次调用里执行 `return await browserUse.resumeAfterVerification()`，它只等待验证消失，不发送任何输入。

## 地址和隐私

- 结果里的地址会隐去敏感参数（令牌、code、state、签名、密码等），普通业务参数和 `#/路由` 保留。被隐去的值显示成 `{browser.env.名字}`，原样传回 `page.goto()` 就能用，值本身不会出现在对话里。
- 不要返回 cookie、token 或整页内容。

## 按需读取

- [等待、定位、iframe、弹窗、截图和文件](references/interactions.md)。不要上传敏感文件。
- [持久 profile、扩展、SSH 和已有浏览器](references/profiles.md)。只连接用户授权的会话，不猜测显示器，不关闭其他任务的页面。
- [独立 browser-use 命令](references/cli.md)，仅在用户明确要求该命令时读取。
