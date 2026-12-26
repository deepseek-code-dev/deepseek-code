---
name: dcl release 标记为 dirty 但 git diff 为空
description: 检查构建源目录中的未跟踪缓存，使用独立 worktree 构建正式版。
---
## Symptom
`git diff HEAD` 为空，但 release 的 `dcl --version` 带 `-dirty`。

## Cause
`crates/cli/build.rs` 用 git status 检查源码目录。内置技能下未跟踪的 Python `__pycache__` 也会触发 dirty 并跳过 DCL_SOURCE。

## Fix
先核实 `git status --short -- crates config src/data Cargo.toml Cargo.lock`。发布已提交版本时，用 `git worktree add --detach` 在独立目录构建，不删除原目录的缓存或改动。

## Verification
同一提交 500d085b 从原目录构建显示 `500d085b-dirty`，独立 worktree 的 release 显示 `500d085b`，正式入口四项集成测试通过。
