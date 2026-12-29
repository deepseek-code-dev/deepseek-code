---
name: cua-wait-partial-tree
description: eShell 切换弹窗时 waitForAX 在超时前因结构树暂时不完整退出。
---
## Symptom
确认 SSH 主机指纹后，结构树只有二十多个控件，未达到节点上限，waitForAX 却立刻以树不完整退出。重新读取时控件已恢复。

## Cause
AT-SPI 遍历中控件销毁或重排可能让一次快照不完整。旧等待逻辑把不完整和超预算同等处理，尚有等待时间也不再读取。不能据此声称目标一定会出现。

## Fix
只有等待路径在原时限内最多补读两次。检查 PID、窗口 ID 和根节点身份，碰到节点或深度上限不补读。不得缓存部分树、把部分树交给谓词或重放输入。

## Verification
Linux 定向测试 `ax_wait_resamples_only_partial_reads_and_keeps_the_deadline`、`ax_wait_interrupts_a_slow_read_and_drops_old_indexes`、`click_and_wait_checks_before_input_and_never_replays_on_timeout` 通过，覆盖恢复、持续截断、窗口变化、超时和点击次数。
