---
name: macOS 辅助功能可能在动作生效后报错
description: Finder 已打开目标却返回 AXOpen -25205，或应用关闭后 AXPress 返回 -25204，不可自动补点。
---

## Symptom

Finder 报 `AXOpen` 操作无效，应用却已经打开。点击关闭按钮时窗口已消失，工具却报 `x required for coordinate click`。直接重试可能重复操作。

## Cause

Finder 有时在已执行打开动作后返回属性不支持（-25205）。应用在动作生效后、应答前退出时还可能返回无法完成（-25204）。此前 Computer Use 按动作失败处理，继续尝试坐标点击或保留旧的元素缓存。

## Fix

将 `AXOpen` 的 -25205 和 AX 动作的 -25204 标记为 `UncertainDelivery`，使旧快照失效，不补发。先用 `listApps` 检查目标进程，再检查其窗口。不要用 `getApp` 探测是否已经启动，它本身可能唤起应用。

## Verification

macOS 已安装的旧助手在 Finder 打开两版 dcd.app 时均出现该错误，随后目标有主窗口并能对话。`cargo test --locked -p deepseek-code-computer-use` 覆盖新错误分类、其他动作保持原样和缓存失效。CLI 与独立运行的助手不是同一进程；仅更换 CLI 不会更新正在运行的原生后端。

同签名升级助手后，Finder 打开测试目录返回 -25205 并提示先检查，窗口标题已变。对退出时关闭最后一个窗口的 AppKit 测试程序只点击一次关闭按钮，返回 `AXPress` -25204 和检查提示，`listWindows` 返回 0 个窗口。`missing_ax_reply_stops_click_fallback` 等 4 项定向测试通过。
