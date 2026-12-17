---
name: dc-lsp-docs
description: Install and check language servers for DeepSeek Code's built-in LSP tool, choose a Python virtual environment, and fix empty or failed LSP results.
---

# LSP in DeepSeek Code

The `LSP` tool picks a language server by file extension and starts it on demand. Servers are separate programs. A missing one is installed once per machine, not per project.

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
{"operation":"documentSymbol","filePath":"src/main.py","line":1,"character":1}
```

Symbols in the result mean the server works. Then use `goToDefinition`, `findReferences` and the other operations. `line` and `character` count from 1 in the input; put `character` on the name itself. Positions inside results count from 0, so add 1 when you report or reuse them.

## Python packages

The server needs the project's virtual environment to resolve installed packages. It is chosen in this order:

1. `VIRTUAL_ENV`, from a plugin configuration or the environment dcl was started in.
2. From the file's directory up to the working directory, the nearest `.venv` or `venv`, otherwise another directory there with a `pyvenv.cfg`, such as `my-project-venv`.

If several fit, the result has a `note` with their paths. Repeat the call with the right one as `pythonEnv`. The server runs that environment's Python, so only use one the user trusts.

## Problems

| Result | What to do |
| --- | --- |
| `is not installed` | Run the install command in the message, then repeat the call. |
| Definition is empty for a package, but works for project code | Check the `note`, pass `pythonEnv`, and check that the package is installed in that environment. |
| Empty result right after the first start | Large projects are still being indexed. Wait for the first useful result and repeat once. |
| `timed out` | Repeat once for a slow first start, then check `dcl lsp`. |
| `exceeded maxRestarts` | The server keeps crashing. Report its path and the error; do not keep retrying. |

When LSP stays unavailable, continue with `Grep` and `Read`, and say so.
