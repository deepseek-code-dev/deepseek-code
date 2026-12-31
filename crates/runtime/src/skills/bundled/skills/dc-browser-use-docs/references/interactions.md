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
| 操作 | `fill`、`clear`、`click`、`dblclick`、`hover`、`press(键或组合键)`、`type`、`check`、`uncheck`、`selectOption('值或显示文字')`（也可写 `{label: …}` 或 `{value: …}`）、`setInputFiles`、`dragTo`、`scrollIntoViewIfNeeded`、`screenshot()` |
| 读取 | `textContent`、`innerText`、`getAttribute`、`inputValue`、`isVisible`、`isEnabled`、`isChecked`、`count`、`evaluate(fn(el, arg))` |
| 断言 | `expect(locator).toBeVisible()`、`toHaveText`、`toHaveValue`、`toHaveCount` 等，`expect(page).toHaveURL/toHaveTitle`，支持 `.not` |
| `page` | `goto`、`goBack`、`goForward`、`reload`、`title()`、`url()`、`content()`、`evaluate(fn, arg)`、`frameLocator(css)`、`frames()`、`waitForURL`、`waitForLoadState`、`waitForFunction(fn, arg, {timeout})`、`keyboard.press/type`、`handleDialogs`、`dialogs()`、`waitForPopup()`、`pdf()` |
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

## 截图、上传、下载

- 优先用快照。`page.screenshot({fullPage})` 和 `locator.screenshot()` 把图片存到受控目录并返回路径；调用里加 `"attach_images":true` 会把这次调用最后两张截图附给你看（带 Vault 参数的调用不行）。
- `locator.setInputFiles('/路径/a.jpg')` 可以上传本机任何文件，敏感文件除外（SSH/GPG 密钥、证书、`.env`、云凭据、密码库、浏览器 profile 等，报 `sensitive_file`）。
