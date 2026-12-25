# dclite：只有 Bash 的轻量客户端

`dclite` 与 Desktop（`dcd`）、CLI（`dcl`）是并列的客户端，单独构建和安装，不依赖另外两个。安装、使用和各供应商的配置方法见用户手册的 [DCLite 板块](https://deepseek-code.io.nexus/dclite/)；本页是开发说明。

`crates/core`（`deepseek-code-core`）只负责轮次、完成/继续、工具批次及注册查找，不依赖网络、异步运行时或数据库。完整版的协议、工具、会话和持久化代码在 `crates/runtime`（`deepseek-code-runtime`，保留 Rust 库名 `deepseek_code_core`）。`/project` 属于 `crates/cli`，不编入精简版。

`crates/cli-lite` 使用同一循环和独立工具表，只注册 Bash。`crates/provider-config` 提供共享模型配置和选择规则，`crates/provider-client` 提供协议地址和精简版的 curl 客户端。`dclite` 不依赖 `runtime`，不读取会话和权限规则，不提供 `/project`、MCP、后台任务、文件工具或桌面功能。每次启动从空历史开始，对话只保存在内存里。需要目标系统有 `/bin/bash`、`curl`，访问 HTTPS 还要有可信 CA。OpenWrt 默认的 `ash` 不能代替 Bash。

## 构建与检查

```sh
cargo test --locked -p deepseek-code-core --lib
cargo test --locked -p deepseek-code-tui -p deepseek-code-provider-config -p deepseek-code-provider-client --features curl -p deepseek-code-cli-lite
cargo tree --locked -p deepseek-code-cli-lite
cargo build --locked --profile lite -p deepseek-code-cli-lite --bin dclite
./target/lite/dclite --version

# 交叉编译到 ARM64 OpenWrt
rustup target add aarch64-unknown-linux-musl
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
  cargo build --locked --profile lite --target aarch64-unknown-linux-musl -p deepseek-code-cli-lite
file target/aarch64-unknown-linux-musl/lite/dclite
sha256sum target/aarch64-unknown-linux-musl/lite/dclite
```

本机版本在 `target/lite/dclite`。交叉编译目标要与设备的 `uname -m` 和用户空间匹配。将 ARM64 Linux musl 二进制放入设备私有临时目录，比对散列后 `chmod 700 dclite` 并执行 `./dclite --version`。测试后移除临时目录，不需要安装服务。

## 对话界面

在终端里不带 `-p` 启动 `dclite` 就进入多轮对话，直接写在普通屏幕上，退出后记录仍在终端里。没有终端时仍须使用 `-p`；`--allow-command` 只配合 `-p`。命令默认显示后直接执行，`dclite --ask` 改为逐条确认。

| 操作 | 作用 |
|---|---|
| Enter | 发送；Alt+Enter、Ctrl+J，或行尾 `\` 加 Enter 换行；粘贴的换行不会发送 |
| ↑ / ↓ | 在多行间移动，到顶后翻阅发过的提问 |
| y / a / n | 仅 `--ask`：运行；本次对话后续命令都运行，`/new` 后恢复确认；拒绝。提问出现前按下的键不算 |
| Ctrl+C | 清空输入；停止模型请求或命令；空输入时连按两次退出 |
| `/new`、`/compact`、`/help`、`/exit` | 重新开始、压缩上下文、帮助、退出 |

拒绝、超时和出错的命令会作为结果告诉模型，对话可以继续。请求没有得到回答就中断或失败时，提问放回输入框。命令中的控制字符和方向控制字符以转义形式显示。`NO_COLOR` 关闭颜色。

上下文压缩在 `crates/cli-lite/src/context.rs`：用量取服务返回的 token 数，之后新增的消息按字符估算；超过 `context_window` 的 80%（并给 `max_tokens` 留出空间，未配置窗口时按 128000）就在下一次请求前请模型总结。摘要请求只发送纯文本记录，不带工具，因此对各协议相同。摘要并入第一条用户消息，压缩出错时历史不变。它与 `dcl` 的压缩（`crates/runtime/src/services/compaction`，依赖会话数据库）是两份实现。

界面用 `crates/tui`（`deepseek-code-tui`）渲染 Markdown、按终端宽度换行和取主题颜色，`dcl` 使用同一份代码。该 crate 不依赖引擎、会话和数据库。

## 调用

`dclite`、`dcl`、Desktop 和 `dc-server` 的所有者共用 `~/.deepseek-code/config/config.json` 的 `providers` 和默认 `model`（`提供商ID::模型ID`）。`dcl` 和 `dclite` 也从该文件读取默认推理强度 `effort`。Desktop 聊天使用界面提交的模型与强度，受限服务器账户不继承宿主机的模型覆盖。

`dclite` 只读该文件，数据目录优先级是 `--data-dir`、`DEEPSEEK_CODE_DATA_DIR`、`~/.deepseek-code`。旧的 `config/cli.json` 和 `DCL_LITE_*` 不再读取或迁移。原先只在 `cli.json` 中选择过模型的用户需要在新版 `dcl` 中重新选择一次，例如 `dcl config set model '提供商ID::模型ID'`。

优先级为显式 `--provider` / `--model`、`DC_PROVIDER` / `DC_MODEL`、保存的默认模型，再按默认提供商选择启用的模型。模型重名时指定提供商。`DC_BASE_URL`（也可用 `DC_URL`）覆盖请求地址，`DC_API_KEY` 覆盖密钥，`DC_PROTOCOL` 指定 `DC_BASE_URL` 的协议，均不写回配置。这些变量由 `crates/provider-config` 解析，`dcl` 和 Desktop 行为相同。更换地址时不沿用原提供商的密钥。不要把密钥放进命令行或 URL。

```sh
# 已有默认模型时，无需环境变量
dclite -p '请用 uname -m 查看处理器架构'

# 只覆盖本次调用，使用已配置的提供商和模型
dclite --model 'provider-id::model-id' -p '你好'

# 没有配置文件的机器：无密钥本地 OpenAI 兼容服务
DC_BASE_URL=http://127.0.0.1:8080/v1 DC_MODEL=local dclite -p '你好'
```

精简版按模型的 `api` 支持 OpenAI Chat Completions、Responses、Codex Responses（SSE）、Anthropic Messages 和 Google Gemini（`generateContent`）。需要有效的 `base_url`，不自动执行 OAuth 登录或刷新令牌。默认要求 HTTPS；HTTP 只允许带明确端口的 IPv4 回环地址。带密钥的本地代理必须先把地址保存为提供商，不能临时通过环境变量指定 HTTP 地址并携带密钥。

命令默认**不经确认直接执行**，`-p` 会把每条命令写到 stderr。用 `--ask` 逐条确认，输入 `y` 才运行，没有终端时一律拒绝；用 `--allow-command 'uname -m'` 只允许**一次**完全相同的命令。以 root 运行（例如在路由器上）时，建议加 `--ask`。命令以当前账户权限执行，**没有沙箱**；输出会发送到指定模型，不要让它接触敏感文件。每条命令启动新 Bash，清空继承环境并设置 PATH，合并 stdout/stderr，最多回传 16 KiB，30 秒超时。`-p` 每次最多 8 个模型请求，对话界面每个提问最多 32 个。

验收可用设备本地 `127.0.0.1` 模拟模型：第一轮断言 `tools` 只有 `Bash`，返回 `finish_reason=tool_calls`、命令 `uname -m` 和唯一调用 ID；第二轮检查对应 `role=tool` 的 `tool_call_id`、`exit_code=0` 和真实架构输出，再发送 `finish_reason=stop` 和终答。另测命令不匹配、无授权、未注册工具和截断回复均不执行。这个场景不验证云端模型可用性。
