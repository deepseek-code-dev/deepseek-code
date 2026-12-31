---
name: dc-lsp-docs
description: Install and check language servers for DeepSeek Code's built-in LSP tool, choose a Python virtual environment, and fix empty or failed LSP results.
---

# LSP in DeepSeek Code

The `LSP` tool picks a language server by file extension and starts it on demand. Servers are separate programs. Rust's `rust-analyzer` component is installed per toolchain.

## Install a server

Run these in Bash:

```bash
dcl lsp                        # status and path of every known server
dcl lsp install python --yes   # rust, python, typescript, html, css, vue, go, java, csharp
```

- Install only what the task needs or the user asked for. `--yes` skips the installer's own question; the tool permission prompt still applies.
- It installs under the data directory in `resources/lsp/` without administrator rights. Rust is the exception: it runs `rustup component add rust-analyzer` on the current toolchain.
- No restart or configuration file is needed. The next `LSP` call finds the server.
- Typescript, html, css and vue need Node.js, go needs Go, csharp needs the .NET SDK, and python needs uv or Python 3 with venv. Java brings its own runtime (about 140 MB).
- `clangd` for C/C++ comes from the system package manager. `dcl lsp` prints the command. If it needs `sudo`, ask the user to run it.
- Do not install a second server with `pip` or `npm -g` when `dcl lsp install` supports the language. If `dcl` is not on `PATH`, ask the user to type `/lsp install LANGUAGE` in the session.
- Other languages need a plugin that declares a language server. Plugin servers appear under `From plugins` and take precedence for their extensions.

## Check that it works

An installed program is not yet a working server. Query one source file of the project:

```json
{"operation":"documentSymbol","filePath":"src/main.py"}
```

`documentSymbol`, `diagnostics` and `workspaceSymbol` (supply `query`) need no position. For `goToDefinition`, `findReferences`, `goToImplementation`, `hover`, `prepareCallHierarchy`, `incomingCalls` and `outgoingCalls`, put `line` and `character` on the name itself. Both start at 1; character counts UTF-16 units. Compact locations use `path`, `line`, `character`, `end_line`, `end_character`. Only `raw:true` returns protocol ranges starting at 0. Check `position_base` when reading saved results.

## Query from Bash or ToolScript

Direct on-demand `LSP` calls require `ToolLoad`. Foreground Bash and ToolScript can use the same session server without loading the model schema. Neither bypasses disabled tools, permissions or path restrictions. Start with a targeted `Grep` and use `Read` only for the relevant ranges.

```bash
dc-lsp definition src/main.py 12 7
dc-lsp search src/main.py main
dc-lsp references src/main.py 12 7 | jq '.result | length'
```

```js
const r = await tools.lsp({operation:'findReferences', filePath:'src/main.py', line:12, character:7});
return {complete:r.complete, first:(r.result ?? []).slice(0, 5)};
```

Shortcuts parse JSON; `await tools.call('LSP', args)` returns JSON text. `dcl lsp` distinguishes PATH discovery from Rust's `--version` probe. If that fails, it checks `rustup which rust-analyzer`. In the terminal, `/lsp status` shows the current session worker's server PIDs, indexing, idle time and Linux RSS. If no worker can report, it labels the frontend-only view instead of starting a worker.

The total deadline includes indexing and retries. It defaults to 30 seconds, or 90 for rust-analyzer `findReferences`, `goToImplementation`, `incomingCalls` and `workspaceSymbol`. To override it, pass `timeout_secs` (integer, 1–120) to `LSP`, `tools.lsp` or `dc-lsp --json`.

Rust defaults to two main worker threads and one Cargo build job for the language server only. Build scripts, procedural macros and check-on-save are off. Cache priming runs only when `findReferences`, `goToImplementation`, `incomingCalls` or `workspaceSymbol` starts the server and memory is not low; it uses a quarter of the CPU threads, at most 4. Set plugin `initializationOptions` to override these defaults. `DEEPSEEK_CODE_LSP_MAX_SERVERS` (8), `DEEPSEEK_CODE_LSP_IDLE_TIMEOUT_SECS` (60) and `DEEPSEEK_CODE_LSP_MIN_FREE_MB` (512, Linux; 0 disables) control capacity and idle eviction.

## Python packages

The server needs the project's virtual environment to resolve installed packages. It is chosen in this order:

1. `VIRTUAL_ENV`, from a plugin configuration or the environment dcl was started in.
2. From the file's directory up to the working directory, the nearest `.venv` or `venv`, otherwise another directory there with a `pyvenv.cfg`, such as `my-project-venv`.

If several fit, the result has a `note` with their paths. Repeat the call with the right one as `pythonEnv`. The server runs that environment's Python, so only use one the user trusts.

## Problems

| Result | What to do |
| --- | --- |
| `rust-analyzer is not installed in the active Rust toolchain` | If permitted, run `dcl lsp install rust --yes` in the same workspace and toolchain. On success retry the original `LSP` call once with exactly the same arguments before falling back to `Grep` and `Read`. If installation is denied or fails, report that and use the fallback instead of repeating the install. |
| `is not installed` | Run the install command in the message, then repeat the call. |
| Definition is empty for a package, but works for project code | Check the `note`, pass `pythonEnv`, and check that the package is installed in that environment. |
| `complete:false` or `indexing:true` | Results may be partial. Retry after indexing before concluding no matches. |
| `broken` Rust executable | Check `rustup which rust-analyzer` for the active toolchain; a rustup shim alone is not a server. |
| `timed out` | A timeout discards the server. For a slow workspace search, retry once with a larger `timeout_secs` (at most 120), then check `dcl lsp`. |
| `exceeded maxRestarts` | The server keeps crashing. Report its path and the error; do not keep retrying. |

When LSP stays unavailable, continue with `Grep` and `Read`, and say so.
