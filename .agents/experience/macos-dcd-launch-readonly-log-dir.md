---
name: macOS dcd 启动时日志目录只读
description: Release 版 dcd.app 经 open 启动即退出，tracing-appender 创建日志目录时报 Read-only file system。
---

## Symptom

`open target/release/bundle/macos/dcd.app` 返回成功，但进程随即退出，没有主窗口。用 `open --stderr "$PWD/temp/dcd-stderr.log"` 加应用路径可捕获日志初始化错误（先确保 `temp` 存在）。

## Cause

`src-tauri/src/main.rs` 的 `init_tracing` 在当前工作目录下创建 `logs`。通过 Launch Services 启动时工作目录可能只读，创建目录失败后 `tracing_appender::rolling::daily` 在安装应用 panic hook 前就会 panic。

## Fix

启动前解析与 Desktop 数据库相同的 `RuntimePaths`，先迁移旧目录，再把滚动日志与崩溃日志写入 `paths.layout().logs()`。用可失败的 `RollingFileAppender::builder().build(...)`；文件不可写时保留控制台日志，不让日志初始化阻止应用运行。只从仓库直接启动二进制会掩盖问题。

## Verification

`cargo test --locked -p deepseek-code-desktop --bin dcd desktop_logging_is_optional_when_directory_is_blocked` 验证目录被普通文件占用时安全降级、不覆盖原文件。macOS arm64 重新打包后从 Finder 打开，`lsof -a -p <pid> -d cwd` 显示 `/`，日志位于数据目录的 `diagnostics/logs`；同一进程的主窗口完成了两轮聊天。
