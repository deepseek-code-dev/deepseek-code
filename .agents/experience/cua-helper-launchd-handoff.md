---
name: cua-helper-launchd-handoff
description: macOS Helper 升级或回滚在旧进程退出时超时，或 bootstrap 成功后第一次检查 PID 即报 EPERM。
---

## Symptom

预检通过，`bootout` 后等待旧进程和 socket 退出超时。恢复原版时 `bootstrap` 返回 0，却随即报 `Operation not permitted (os error 1)`；稍后检查原版已经正常运行。

## Cause

退出等待与该任务在 launchd 的五秒退出宽限期相同，没有余量观察 PID 消失和清理旧 socket。隔离测试中，当前 CLI 已接收 SIGTERM，但 `serve` 仍等待 socket 连接，直到 CLI 的五秒退出期限。启动方向上，launchd 已公布 PID 时，首次 `kill(pid, 0)` 仍可能返回 EPERM；它不能证明进程存活或已死。

## Fix

仅退出等待延长到十秒，旧版也受益，不改 plist。`serve` 监听 CLI 已注册的终止信号。激活和恢复仍共用五秒就绪期限：仅在初次存活检查返回 EPERM 时重新查询受管任务，不重发管理命令。成功仍须核对存活 PID、原 IPC 连接对端、诊断和最后一次任务、PID 复查；持续 EPERM 不算成功，恢复未完成时保留事务。

## Verification

`cargo test --locked -p deepseek-code-cli --test cua_helper_install -- handoff_` 中的三个夹具覆盖六秒模拟退出、候选和恢复原版的瞬时 EPERM、持续拒绝及仅恢复的重入。`cargo test --locked -p deepseek-code-cli --test cua_helper_cli -- handoff_` 在临时 HOME 和指定 socket 上仅向测试子进程发送 SIGTERM，修复前耗时 5.013 秒，修复后在三秒断言内退出。上述四例均先红后绿；未操作真实 LaunchAgent 或授权。
