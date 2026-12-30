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
