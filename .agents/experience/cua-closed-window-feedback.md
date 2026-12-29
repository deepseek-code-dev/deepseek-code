---
name: cua-closed-window-feedback
description: 关闭 Linux X11 窗口后 CUA 的输入后回读报 target not found 或 GetProperty BadWindow。
---
## Symptom
关闭绑定的窗口后，输入后的自动反馈报窗口不存在，无法区分观察失败和窗口已关闭。

## Cause
输入已投递，窗口在后续 AX 或截图读取之前消失，也可能在读取 X11 属性的过程中销毁。原应用标题可能已改变，仅按标题查找不足以确认关闭。

## Fix
仅在投递后的回读出现目标不存在或 X11 Window 错误时，从绑定 ID 取 PID 并限时重新列窗。成功枚举且没有原窗口才反馈 window_closed，其他情况保留错误。这不证明应用进程退出或业务成功。

## Verification
`after_input_checks_the_exact_bound_window_before_reporting_closure` 验证两类错误、同 PID 的其他窗口、原窗口仍在、无可用 PID 和枚举失败；`input_without_a_look_reports_the_controls_and_attaches_no_image` 验证正常反馈。
