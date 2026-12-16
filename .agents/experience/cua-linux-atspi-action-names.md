---
name: Linux CUA 的 AT-SPI 动作名和编辑能力核验
description: Chrome 按钮能被调用但 findElements 看不到动作，或普通文本框标记 editable 却无法 SetTextContents。
---

## Symptom
Linux 下真实 Chrome 按钮的 actions 为空，调用却能生效；同页普通输入框的 SetTextContents 可能返回 UnknownMethod。

## Cause
观察路径没有采集动作。本机 Chrome 的 Action.GetActions 返回两组空字符串，GetLocalizedName 也为空，但逐项 GetName 能读到 press 与 showContextMenu。状态 EDITABLE 只说明可交互编辑，并不保证实现 EditableText 接口。

## Fix
观察和执行共用 NActions 与 GetName，保留原始索引，禁止缺失主动作时改调用次动作。树遍历时并发限流并允许单节点动作探测失败；交付前重新核验窗口与控件。写入前核验实时状态及 GetInterfaces，不补点、不模拟键盘。

## Verification
用私有双 Chrome 夹具对照独立 D-Bus GetName 和源码构建的 execute_cua_js 返回值。蓝窗按钮只触发一次，红窗不变。Chrome 未暴露 EditableText 时拒绝写入，另在 GTK Beta 写一次，使用 Gtk.Entry.get_text() 核实同名进程及其他窗口未改动。
