<p align="center">
  <img src="public/icon-192.png" width="96" alt="">
</p>

<h1 align="center">DeepSeek Code</h1>

<p align="center">
  An open source AI coding agent for the terminal, the desktop and the browser.<br>
  Use the model you like. The work happens on your computer.
</p>

<p align="center">
  <a href="https://github.com/deepseek-code-dev/deepseek-code/releases/latest"><img src="https://img.shields.io/github/v/release/deepseek-code-dev/deepseek-code?color=4560f6" alt="Latest release"></a>
  <a href="https://github.com/deepseek-code-dev/deepseek-code/actions/workflows/build.yml"><img src="https://github.com/deepseek-code-dev/deepseek-code/actions/workflows/build.yml/badge.svg" alt="Build"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-4560f6" alt="License: Apache-2.0"></a>
</p>

<p align="center">
  <a href="https://deepseek-code.dev/en/">Website</a> |
  <a href="https://deepseek-code.io.nexus/">Documentation (Chinese)</a> |
  <a href="README.zh-CN.md">简体中文</a>
</p>

![dcl fixes two failing tests in a terminal](docs/images/terminal.webp)

DeepSeek Code reads your code, edits files, runs commands and tests, and asks first when an action needs your approval.

## Features

- **Many models.** Connect DeepSeek, Claude, GPT, Gemini, Kimi, GLM, Qwen, OpenRouter or your own gateway over the Anthropic, OpenAI Responses, Chat Completions or Gemini protocol. Change models without losing the conversation.
- **Lower cost in long conversations.** Requests keep a stable start so that prompt caches keep working, and long tool output is cut to what matters.
- **Fewer round trips.** Reads run in parallel, one Bash call can edit, test and return the changes, and ToolScript combines tools in a short script.
- **You stay in control.** Approval rules, a plan mode, `/rewind` for edits, and a command sandbox on Linux and macOS.
- **Remote projects.** `dcl --ssh host:/path` works on a server while the conversation and your keys stay on your computer.
- **Extensible.** MCP servers, skills, hooks, plugins, sub-agents, scheduled tasks, and an SDK with ACP and JSON streams.

## Clients

| Client | Program | Use it for |
|---|---|---|
| Desktop | `dcd` | Chat, projects and knowledge in a graphical window |
| CLI | `dcl` | Coding, automation and remote development in a terminal |
| Server | `dc-server` | The same interface in a browser, also on a phone |
| DCLite | `dclite` | A binary of about 1 MB with Bash as its only tool, for routers, boards and small Linux servers |

Desktop, CLI and server share one Rust engine. On the same computer, Desktop and the CLI also share conversations and settings; DCLite can use the same provider settings. DCLite has its own [manual](https://deepseek-code.io.nexus/dclite/) (Chinese).

![A conversation started in the terminal, opened in the graphical interface](docs/images/desktop.webp)

## Install

### Command line

macOS (Apple silicon) and Linux (x64):

```bash
curl -fsSL https://deepseek-code.dev/install.sh | sh
```

Windows (x64), in PowerShell:

```powershell
irm https://deepseek-code.dev/install.ps1 | iex
```

The scripts check the SHA-256 of the download. On Linux, `dcl` needs glibc 2.35 or later, `libasound2` and `libxdo3`.

### Desktop

Download an installer from the [latest release](https://github.com/deepseek-code-dev/deepseek-code/releases/latest):

| System | File |
|---|---|
| Windows x64 | `dcd-windows-x64-setup.exe` or `dcd-windows-x64.msi` |
| macOS, Apple silicon | `dcd-macos-arm64.dmg` |
| Linux x64 | `dcd-linux-x64.deb`, `.rpm` or `.AppImage` |

The installers aren't signed yet. On macOS, run `xattr -cr /Applications/dcd.app` once before you open the app. On Windows, SmartScreen may warn you.

`dc-server` and `dclite` are built from source for now.

## Get started

```bash
cd your-project
dcl
```

The first start asks for a model provider. With `DEEPSEEK_API_KEY` set, `dcl` uses DeepSeek right away. Then say what you need in plain words. Some useful commands:

| Command | What it does |
|---|---|
| `/provider`, `/model` | Add a provider, change the model |
| `/permissions` | Decide what needs your approval |
| `/rewind` | Undo the edits of a turn |
| `dcl --continue` | Continue the last conversation in this folder |
| `dcl -p "fix the failing test"` | Run one task and exit, for scripts and CI |

The [documentation](https://deepseek-code.io.nexus/) covers everything else.

## Privacy

Conversations, settings and logs are stored on your computer, in `~/.deepseek-code`. What the model needs, including parts of your code and tool results, is sent to the provider you choose. A key that you enter directly is saved there in plain text; you can name an environment variable instead.

## Build from source

You need Rust (stable) and, for Desktop and the web interface, Node.js 22 or later and the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/). On Debian or Ubuntu the CLI needs `build-essential pkg-config libasound2-dev libxdo-dev`.

```bash
git clone https://github.com/deepseek-code-dev/deepseek-code.git
cd deepseek-code

# CLI: target/release/dcl
cargo build --locked --release -p deepseek-code-cli

# Desktop, in development mode
npm ci
npm run tauri -- dev

# CLI, Desktop and installers: artifacts/
npm run build:all

# DCLite: target/lite/dclite
cargo build --locked --profile lite -p deepseek-code-cli-lite
```

## Project layout

| Path | Contents |
|---|---|
| `crates/runtime` | The shared engine: model requests, tools, permissions, storage |
| `crates/core` | The agent loop and tool registry, without dependencies |
| `crates/cli`, `crates/tui`, `crates/cli-lite` | `dcl`, terminal rendering, `dclite` |
| `crates/server`, `src-tauri` | `dc-server` and the Desktop shell |
| `src` | The React interface of Desktop and the web |
| `docs` | Design notes and test instructions |

[AGENTS.md](AGENTS.md) has the full map, code style and test commands.

## Contributing

Bug reports and pull requests are welcome. For a large change, please open an [issue](https://github.com/deepseek-code-dev/deepseek-code/issues) first. Before you send a pull request, run the tests that belong to your change:

```bash
npx tsc --noEmit && npm run test:run
cargo test --locked -p deepseek-code-core -p deepseek-code-runtime --lib --tests
```

How to run the regression tests is in [docs/cli-regression-tests.md](docs/cli-regression-tests.md) and [docs/desktop-regression-tests.md](docs/desktop-regression-tests.md).

## License

[Apache License 2.0](LICENSE). Versions published before 2026-12-25 were under the MIT License; see [NOTICE](NOTICE).

DeepSeek Code is an independent project and is not affiliated with DeepSeek, Anthropic or OpenAI.
