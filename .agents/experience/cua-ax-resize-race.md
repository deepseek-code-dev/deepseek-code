---
name: cua-ax-resize-race
description: Linux X11 在 waitForAX 等待窗口变宽时偶发 no unique title and geometry match。
---

## Symptom

GTK 窗口重新显示后可读，随即将宽度从 360 调到 420 时，等待新宽度偶尔提前报告找不到目标。

## Cause

X11 先取得旧尺寸，AT-SPI 解析顶层节点时尺寸可能已经改变。结构树读取直接返回匹配错误，跳过了 X11 的窗口复核和原有的过期重读。

## Fix

保留结构树读取结果，先对同一 PID 和窗口 ID 执行 X11 复核。如果几何信息已变化，则沿用原有的单次过期重读；否则保留原错误。不要放宽 AT-SPI 窗口匹配或重放输入。

## Verification

用 `crates/runtime/tests/fixtures/cua_linux_x11.py` 在两个隔离 X11 桌面上驱动 `cua_linux_x11`。GTK 隐藏重显和调整宽度时均回读正确窗口，截图从 360×205 变为 420×205，遮挡时点击、滚动和拖动被拒，独立事件记录未增加。
