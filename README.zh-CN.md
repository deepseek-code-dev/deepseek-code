<p align="center">
  <img src="public/icon-192.png" width="96" alt="">
</p>

<h1 align="center">DeepSeek Code</h1>

<p align="center">
  开源的 AI 编程助手，可以在终端、桌面和浏览器里使用。<br>
  模型随你换，活儿在本机干。
</p>

<p align="center">
  <a href="https://github.com/deepseek-code-dev/deepseek-code/releases/latest"><img src="https://img.shields.io/github/v/release/deepseek-code-dev/deepseek-code?color=4560f6" alt="最新版本"></a>
  <a href="https://github.com/deepseek-code-dev/deepseek-code/actions/workflows/build.yml"><img src="https://github.com/deepseek-code-dev/deepseek-code/actions/workflows/build.yml/badge.svg" alt="构建状态"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-4560f6" alt="许可证：Apache-2.0"></a>
</p>

<p align="center">
  <a href="https://deepseek-code.dev/">官网</a> |
  <a href="https://deepseek-code.io.nexus/">文档</a> |
  <a href="README.md">English</a>
</p>

![dcl 在终端里修好两个失败的测试](docs/images/terminal.webp)

告诉 DeepSeek Code 要做什么，它会读代码、改文件、运行命令和测试。需要你批准的操作会先问你。

## 功能

- **模型可选。** 支持 DeepSeek、Claude、GPT、Gemini、Kimi、GLM、Qwen、OpenRouter 和自建网关，兼容 Anthropic、OpenAI Responses、Chat Completions 和 Gemini 协议。换模型不丢对话。
- **长对话更省。** 请求开头保持稳定，让提示词缓存继续命中；过长的工具输出只留关键部分。
- **往返更少。** 读取并行执行，一次 Bash 可以改文件、跑测试并返回改动，ToolScript 用一段脚本组合多个工具。
- **改动可控。** 审批规则、计划模式、用 `/rewind` 撤销编辑，Linux 和 macOS 上有命令沙箱。
- **远程项目。** `dcl --ssh 主机:/路径` 在服务器上干活，对话和密钥留在本机。
- **容易扩展。** MCP 服务、技能、Hook、插件、子代理、定时任务，以及 SDK、ACP 和 JSON 事件流。

## 客户端

| 客户端 | 程序 | 适合 |
|---|---|---|
| 桌面应用 | `dcd` | 在图形界面里聊天、管理项目和知识库 |
| 命令行 | `dcl` | 在终端里编程、自动化和远程开发 |
| 服务器 | `dc-server` | 用浏览器打开同样的界面，手机也可以 |
| DCLite | `dclite` | 约 1 MB，只有 Bash 一个工具，适合路由器、开发板和小型 Linux 服务器 |

桌面应用、命令行和服务器共用一个 Rust 引擎。在同一台电脑上，桌面应用和命令行还共用对话和设置；DCLite 可以使用同一份模型配置，用法见 [DCLite 手册](https://deepseek-code.io.nexus/dclite/)。

![在图形界面里打开终端中开始的对话](docs/images/desktop.webp)

## 安装

### 命令行

macOS（Apple 芯片）和 Linux（x64）：

```bash
curl -fsSL https://deepseek-code.dev/install.sh | sh
```

Windows（x64），在 PowerShell 中：

```powershell
irm https://deepseek-code.dev/install.ps1 | iex
```

脚本会核对下载文件的 SHA-256。Linux 上需要 glibc 2.35 或更高版本，以及 `libasound2` 和 `libxdo3`。

### 桌面应用

从[最新版本](https://github.com/deepseek-code-dev/deepseek-code/releases/latest)下载：

| 系统 | 文件 |
|---|---|
| Windows x64 | `dcd-windows-x64-setup.exe` 或 `dcd-windows-x64.msi` |
| macOS，Apple 芯片 | `dcd-macos-arm64.dmg` |
| Linux x64 | `dcd-linux-x64.deb`、`.rpm` 或 `.AppImage` |

安装包还没有签名。macOS 上第一次打开前运行 `xattr -cr /Applications/dcd.app`；Windows 上 SmartScreen 可能会提醒。

`dc-server` 和 `dclite` 目前需要从源码构建。

## 开始使用

```bash
cd 你的项目
dcl
```

第一次启动会引导你接入模型。设置了 `DEEPSEEK_API_KEY` 时直接使用 DeepSeek。然后用平常的话说出要做的事。常用命令：

| 命令 | 作用 |
|---|---|
| `/provider`、`/model` | 添加服务商，切换模型 |
| `/permissions` | 决定哪些操作要你批准 |
| `/rewind` | 撤销某一轮的编辑 |
| `dcl --continue` | 继续当前文件夹里最近的对话 |
| `dcl -p "修复失败的测试"` | 执行一个任务后退出，用于脚本和 CI |

其他内容见[文档](https://deepseek-code.io.nexus/)。

## 数据与隐私

对话、设置和日志保存在本机的 `~/.deepseek-code`。模型需要的内容，包括部分代码和工具结果，会发送给你选择的服务商。直接填写的密钥以明文保存在该目录；也可以只填环境变量名。

## 从源码构建

需要 Rust 稳定版。构建桌面应用和网页界面还需要 Node.js 22 或更高版本，以及 [Tauri 的系统依赖](https://v2.tauri.app/zh-cn/start/prerequisites/)。在 Debian 或 Ubuntu 上构建命令行需要 `build-essential pkg-config libasound2-dev libxdo-dev`。

```bash
git clone https://github.com/deepseek-code-dev/deepseek-code.git
cd deepseek-code

# 命令行：target/release/dcl
cargo build --locked --release -p deepseek-code-cli

# 桌面应用，开发模式
npm ci
npm run tauri -- dev

# 命令行、桌面应用和安装包：artifacts/
npm run build:all

# DCLite：target/lite/dclite
cargo build --locked --profile lite -p deepseek-code-cli-lite
```

## 目录结构

| 路径 | 内容 |
|---|---|
| `crates/runtime` | 共享引擎：模型请求、工具、权限、存储 |
| `crates/core` | 不依赖其他库的智能体循环和工具注册表 |
| `crates/cli`、`crates/tui`、`crates/cli-lite` | `dcl`、终端渲染、`dclite` |
| `crates/server`、`src-tauri` | `dc-server` 和桌面外壳 |
| `src` | 桌面和网页共用的 React 界面 |
| `docs` | 设计记录和测试说明 |

完整的代码地图、代码风格和测试命令见 [AGENTS.md](AGENTS.md)。

## 参与贡献

欢迎报告问题和提交 Pull Request。较大的改动请先开一个 [Issue](https://github.com/deepseek-code-dev/deepseek-code/issues) 讨论。提交前运行与改动有关的测试：

```bash
npx tsc --noEmit && npm run test:run
cargo test --locked -p deepseek-code-core -p deepseek-code-runtime --lib --tests
```

各部分需要做的检查见 [docs/cli-regression-tests.md](docs/cli-regression-tests.md) 和 [docs/desktop-regression-tests.md](docs/desktop-regression-tests.md)。

## 许可证

[Apache License 2.0](LICENSE)。2026-12-25 之前发布的版本使用 MIT 许可证，见 [NOTICE](NOTICE)。

DeepSeek Code 是独立项目，与 DeepSeek、Anthropic 和 OpenAI 没有隶属关系。
