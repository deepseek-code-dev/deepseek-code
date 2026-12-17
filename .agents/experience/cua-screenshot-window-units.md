---
name: cua-screenshot-window-units
description: macOS Retina 窗口预览中选取的像素直接传给 CUA click 会错位，原图、预览和窗口单位可能各不相同。
---

## Symptom

自绘窗口的 AX 树只有窗口节点。用完整截图预览上的坐标点击，收到 delivered，却没有操作预期控件。

## Cause

macOS 使用窗口左上角为原点的逻辑点。原始 PNG 按 Retina 比例放大，模型看到的预览还可能另行缩放。直接使用预览像素、仅除以二或再加屏幕原点都可能错位。

## Fix

优先按 AX 元素操作。只能按图定位时，在同一应用句柄 getScreenshot 后使用 clickScreenshot，预览需传完整图的宽高，原始 PNG 可省略。按两个方向各自的窗口尺寸换算，检查 PID、窗口号和当前几何，发送一次后作废映射，再观察控件变化。

## Verification

实测 eShell 窗口 1150×760、原图 2300×1520。核心测试 screenshot_click_scales_once_and_rejects_invalid_or_stale_targets 以同样尺寸验证原图、等比预览、右键与双击，并断言越界、尺寸错配、跨窗、进程变化、最小化和窗口缩放没有额外点击。

2026-12-17，macOS arm64，`07602fac` 安装并重启后：在同一个 eShell 窗口中，按 1319×871 的完整预览坐标点击「新建 SSH 会话」，重新截图后按原始 PNG 坐标点击「取消」。两次均用下一帧截图确认界面变化。另在带系统标题栏的 1150×792 窗口中，用 1292×889 的完整预览点击压缩选项、连接和断开；两次本机回环登录后的压缩状态与操作相符。
