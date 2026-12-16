---
name: macOS 按进程投递的鼠标事件缺少窗口信息
description: Computer Use 返回 delivered 但 Finder 双击无效、双栏滚动不动，AppKit 收到的窗口号为 0。
---

## Symptom

双击后 Finder 没有启动应用。向双栏测试窗口发送滚轮事件，两个滚动位置都不变，但调用报告已投递。

## Cause

按 PID 发送 CGEvent 不经过 WindowServer 的窗口命中测试。只指定屏幕坐标，AppKit 收到的窗口号仍是 0。仅填充鼠标下方的窗口字段也无效。

## Fix

在本机用 NSEvent 与 CGEvent 往返转换核对窗口号和局部坐标。点击、拖动和滚轮投递前保留屏幕点，同时写入 Quartz 字段 51 和 `CGEventSetWindowLocation` 所需的窗口左上角相对点。该字段没有公开稳定性保证；更换系统版本后要实测。不要强制激活后台应用。

## Verification

`pid_pointer_events_keep_screen_and_window_locations` 覆盖负屏幕坐标。安装同签名助手后，双栏窗口按元素滚动左栏、按坐标滚动右栏，偏移依次为 `[100,0]`、`[100,200]`。双击选中 `Left`，激活测试窗口后拖动选中 `Right line 18`。一次 Finder 双击启动一个 dcd 进程并显示主页。非活动窗口中的 NSTextView 未选中文本，不能用已投递代替选中结果。
