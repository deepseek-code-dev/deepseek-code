## Profile 和生命周期

- DCL 交互命令：`/browser status` 查看连接，`/browser connect 名字` 接管正在运行的本机 CLI 会话，`/browser disconnect` 归还控制。`/browser display :N` 在已确认的桌面启动 Chrome，`/browser close` 结束本任务启动的浏览器。无需重启 DCL。
- 默认是临时 profile，关闭后删除。要保留登录状态，在调用里传 `"profile":"名字"`（和 `code` 并列，不写在代码里）。别的任务正开着同一个 profile 时，本任务会在那个 Chrome 里得到自己的窗口，登录状态相同，互相看不到标签；这个窗口不能下载文件，在里面退出登录会影响双方。被独立命令、Computer Use 或用户自己的 Chrome 占用时报 `PROFILE_BUSY`；已有页面用的是别的 profile 时报 `PROFILE_MISMATCH`，先 `browserUse.close({})`。
- `browserUse.status()` 说明当前用的 profile、浏览器和标签。`browserUse.close({})` 结束这个任务启动的浏览器（持久 profile 保留）；`closeTab()` 只关这个任务能关的标签；`detach()` 断开接管的别人的标签，不关闭它。
- 持久 profile 和独立命令 `browser-use start --session 名字` 共用 `~/.local/state/browsers/profiles/名字`（设置了 `XDG_STATE_HOME` 时为其下的 `browsers/profiles/名字`，`BROWSER_USE_HOME` 优先，使用其下的 `profiles/名字`）。另起浏览器前先关闭原浏览器。独立命令默认 `default`，内置工具仍默认临时。
- 接管用户授权的本机 CLI 会话（Unix）：先传 `{"session":"名字","code":"return await browserUse.status()"}`，不传 `profile` 或 `display`。任务有绑定不代表有页面。确认标签页和 HTTPS 来源后，后续调用省略 `session`，需要 Vault 时另发前台调用，设 `ensure_page:false`。接管期间 CLI `run` 报 `BUSY`，结束时 `await browserUse.detach()` 释放控制权、保留原标签页。切换前先断开，不能替换其他任务的页面。
- SSH 下接管已有会话不需要 `DISPLAY`。新启动可见 Chrome 时直接调用即可：终端没有 `DISPLAY`、而当前用户恰好有一个本机桌面会话时，Chrome 会在那个桌面打开，结果里会注明编号。有多个桌面或没找到时才报错，这时请用户指定，首次普通调用传 `display`（格式 `:N`）。不要猜测显示器或在代码中传调试地址。
- 用户在终端里管理：`dcl browser profiles`、`browser-use profiles`。`dcl browser delete-profile 名字 --yes` 和独立命令的 `stop --delete-profile` 删除的是同一份资料。不要替用户删除 profile。

## Chrome 扩展

- 扩展只装在持久 profile 上，由用户在终端设置，脚本不能安装：`dcl browser extensions add --profile 名字 解压目录`，还有 `list`、`remove`、`enable`、`disable`、`trust`（允许它和 Vault 同在）、`on`（让这个 profile 保留用户从 Chrome 网上应用店装的扩展）、`off`。临时 profile 没有扩展。
- 脚本里：`browserUse.extensions()` 列出扩展和它们的 options/popup 页；`browserUse.openExtensionPage({id, page: 'options'})` 打开选项页，之后像普通页面一样操作。扩展和设置在浏览器重启后都还在，不同 profile 互不影响。
- 完整案例：[ZeroOmega 安装与自动切换](cases/zeroomega-proxy-setup.md)。

## ToolScript、远程项目、已有浏览器

- ToolScript 里的 `tools.call('Browser', …)` 由当前会话执行，用的是同一个页面，但不能用 Vault 和登录链接。
- 远程项目（`dcl --ssh`）里 Browser 默认在用户自己的电脑上运行；要访问只有远程主机能到的页面或调试端口，传 `host:"remote"`，那台主机上需要有 Chrome。
- 连接已有浏览器由运行 dcl 的人配置，模型不能在脚本里指定地址：`DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT=http://127.0.0.1:9222`（远程地址还要 `DEEPSEEK_CODE_BROWSER_CDP_ALLOW_REMOTE=1`，最好走 SSH 隧道）。连接后默认新开一个标签，只控制它；要操作对方已打开的页面先 `browserUse.targets()`，再 `browserUse.attach({targetId})`。
