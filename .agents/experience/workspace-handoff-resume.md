---
name: Workspace handoff on resume
description: 保留原会话收到的交接资料，在显式加载之前不随工作区 handoff.md 的变化替换或重复注入。
---

## Symptom

同一工作区的下一位使用者需要新交接资料，但恢复旧会话时不能把别的会话新写的文件当作旧会话的指示。

## Cause

`handoff.md` 属于工作区，模型历史和 `turn_context` 却属于具体会话。只依据文件是否存在，无法区分新会话、恢复、文件改变和用户明确要求重新加载。

## Fix

启动新会话或明确 `/handoff load` 时保存经过脱敏、绑定工作区的会话快照。恢复时只比较并给出变化提示。引擎对比最后一个 `workspace-handoff` 块，仅在发生变化时随用户消息附加背景资料；不把文件当作用户输入或权限来源。

## Verification

`cargo test --locked -p deepseek-code-runtime --lib -- services::handoff` 中 `staging_is_scoped_and_resume_never_replaces_a_snapshot` 验证工作区隔离、恢复去重、旧提交提示、标签转义和显式重载。
