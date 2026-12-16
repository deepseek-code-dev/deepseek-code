---
name: Home 会话 Files 面板提示 SQLite 只读
description: 已有 Home 会话打开 Files 和 Retry 都报 attempt to write a readonly database，但聊天正常。
---

## Symptom

没有选择项目的会话可以正常收发消息，但 Files 首次打开和重试都显示数据库只读。

## Cause

文件树从只读目录快照读取根路径，旧解析逻辑却会写回 `workspace_path`。而且会话 ID 不是引擎用于区分私有工作区实例的目录名。

## Fix

对无项目会话，在当前快照内复用 `session_store::lifecycle::workspace`，通过所有者的 incarnation 找到私有目录，保留归档、所有者和重定向检查。不要放开快照的写权限，也不要改项目或 worktree 的解析规则。

## Verification

`cargo test --locked -p deepseek-code-core --lib -- workspace_files workspace_edits_and_delayed_worktree_binding projectless_sessions_resolve_their_private_workspace` 通过 11 项，覆盖 query_only 快照重复读取、引擎私有目录中的实际文件和 worktree 绑定。macOS Release 从 Home 发出三轮消息后打开 Files 并点击 Refresh files，两次均显示会话私有目录和空目录提示，没有只读错误。
