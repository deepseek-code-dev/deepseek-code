---
name: cua-helper-permission-peer
description: macOS CUA 受管探测和权限请求都要在各自原连接上核对内核对端 PID，不能仅凭 Helper 自报 PID 判断归属。
---

## Symptom

临时监听端在 ping、diagnostics 中同时声称自己是目标 PID，实际进程不同，仍可能被判为 `ready`、收到 `request_permission` 或通过安装、停止和激活核验。权限请求后若另一进程换绑并冒认原 PID，用户确认还可能触发不应有的重启。

## Cause

两帧中的 PID 都由同一个响应方提供。即使与 launchd 报告的存活 PID 一致，也不能证明 Unix socket 的实际对端身份。另开连接核验或沿用上一次请求的核验结果都会留下换绑窗口。

## Fix

受管探测从最终提供应答的握手连接读取内核 PID；缺失或与 ping 不符时拒绝采信诊断。`observe`、`inspect` 和 `wait_ready` 复用此检查，再与 LaunchAgent PID 比对。确认重启前重新探测，不能沿用授权请求的结论。在实际发出授权请求的连接上仍须核对内核 PID、Helper 诊断、未锁屏和对应权限确实缺失。不改走本地后端，不重发。

## Verification

`cargo test --locked -p deepseek-code-cli --test cua_helper_install`：`managed_peer_` 用例覆盖冒认就绪、权限请求后独立进程换绑、刷新复验、旧目标与新激活。`ensure::permissions_reject_spoofed_pid_even_with_consistent_frames` 检查冒认者收不到授权请求，`ensure::healthy_repeat_legacy_permissions_and_screen_lock_are_read_only` 和 `ensure::setup_only_requests_missing_items_and_requires_explicit_interactive_confirmation` 验证真实对端 PID 匹配时的探测与模拟请求，不触及真实授权。
