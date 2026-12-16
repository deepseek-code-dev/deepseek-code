---
name: brush-todo-footer
description: 前台 dc-todo-write 已经清空会话清单，但运行区、结束页脚或恢复历史仍显示上次 TodoWrite 的待办。
---

## Symptom

原生 `TodoWrite` 建立清单，前台 Bash 把所有项目标为完成。`dc-todo-read --json` 和恢复后的 `TodoRead` 均返回空数组，终端却仍显示旧的编号清单。

## Cause

终端只识别原生 `TodoWrite`。Brush 内置命令已向同一个会话库提交写入，但 Bash 结果中没有这次写入的清单。进程内共享的状态也不会传到沙箱中的 `dcl brush` 子进程。

## Fix

在 `brush_todo::write` 成功后保存本次调用最后一次提交的规范化结果。进程内用调用上下文，沙箱子进程用本次调用独有的临时文件。前台 Bash 的原始结果携带 `todo_snapshot`，模型输出剔除该字段。终端按每次工具结果更新；没有字段表示未写入，`[]` 表示清空。不要由 stdout、整条命令的退出码或当前数据库状态反推历史。

## Verification

`cargo test --locked -p deepseek-code-core --lib -- brush_todo` 覆盖进程内与子进程回执，`cargo test --locked -p deepseek-code-cli --bin dcl -- todo` 覆盖终端解析和两种历史布局。按 `docs/cli-regression-tests.md` 的“前台 Brush 更新 Todos”在 macOS tmux 中复现旧版并验证安装版：写入后 `false` 保留新清单，伪造 stdout 和无效写入不清空，全部完成后运行区、页脚及 `--resume` 无残留，上一轮未完成项仍按当时的记录显示。
