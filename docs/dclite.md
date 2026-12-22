# dclite：仅 Bash 的单次问答

`crates/core`（`deepseek-code-core`）只负责轮次、完成/继续、工具批次及注册查找，不依赖网络、异步运行时或数据库。完整版的协议、工具、会话和持久化代码在 `crates/runtime`（`deepseek-code-runtime`，保留 Rust 库名 `deepseek_code_core`）。`/project` 属于 `crates/cli`，不编入精简版。

`crates/cli-lite` 使用同一循环和独立工具表，只注册 Bash。它不读完整版的配置、凭据、权限规则和会话，不提供 `/project`、MCP、后台任务、文件工具或桌面功能。每次调用从空历史开始。需要目标系统有 `/bin/bash`、`curl`，访问 HTTPS 还要有可信 CA。OpenWrt 默认的 `ash` 不能代替 Bash。

## 构建与检查

```sh
cargo test --locked -p deepseek-code-core --lib
cargo test --locked -p deepseek-code-cli-lite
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

## 调用

设置 `DCL_LITE_URL` 为完整的 OpenAI 兼容 Chat Completions HTTPS 地址，`DCL_LITE_MODEL` 为模型 ID；按需通过受保护的环境注入 `DCL_LITE_API_KEY`，不要把密钥放进命令行或 URL。只在无密钥的 IPv4 回环地址（含明确端口和路径）允许 HTTP。仅支持非流式回复和函数工具调用。

```sh
dclite -p '请用 uname -m 查看处理器架构'
```

每次执行前检查屏幕上显示的完整命令，输入 `y` 才运行。非交互时默认拒绝；可用 `--allow-command 'uname -m'` 预先批准**一次**完全相同的命令。命令以当前账户权限执行，**没有沙箱**；输出会发送到指定模型，尤其不要在路由器上批准访问敏感文件的命令。每条命令启动新 Bash，清空继承环境并设置 PATH，合并 stdout/stderr，最多回传 16 KiB，30 秒超时。每次问答最多 8 个模型请求。

验收可用设备本地 `127.0.0.1` 模拟模型：第一轮断言 `tools` 只有 `Bash`，返回 `finish_reason=tool_calls`、命令 `uname -m` 和唯一调用 ID；第二轮检查对应 `role=tool` 的 `tool_call_id`、`exit_code=0` 和真实架构输出，再发送 `finish_reason=stop` 和终答。另测命令不匹配、无授权、未注册工具和截断回复均不执行。这个场景不验证云端模型可用性。
