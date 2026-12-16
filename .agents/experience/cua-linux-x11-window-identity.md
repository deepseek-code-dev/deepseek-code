---
name: Linux CUA 的 X11 选窗与 AT-SPI2 归属
description: 无 DISPLAY 时诊断误报，按 PID 选中窗口却拿不到 AX，或同名实例、同 PID 多窗口的截图和控件错配。
---

## Symptom
Linux 下诊断显示就绪但无法枚举窗口；按 PID 可截图，AX 却是无说明的空树。两个同名 Chrome 实例只按名字定位会选错；未合成的桌面抓取被遮挡窗口时还可能得到未绘制的图像。

## Cause
默认诊断没连 X11。X11 按第一个字符串命中选窗，AX 则独立地用查询字符串匹配应用 Name。实际注册表的 ChildCount 是 Int32，GetChildren 是 a(so)；应用 Name 不是 PID。一个 Chrome 进程能有多个 AX 顶层对象；GTK 顶层坐标包括窗框，焦点也可能位于客户窗口的子窗口。AT-SPI 唯一总线名本身以冒号开头，按首个冒号拆 runtime_id 会丢失总线名。

## Fix
绑定本机 Unix X11 显示，切换时换掉整套 JS 和快照状态。窗口标识包含显示、PID 和 XID。在辅助总线上用 GetConnectionUnixProcessID 核验唯一连接，再按标题、客户区或含窗框的几何唯一匹配顶层对象。无法确认就返回 notes；动作前复核身份、状态，不自动补点。对新重定向的 Composite pixmap 留出重绘时间；XTEST 检查活动窗口、同客户端焦点父链和实际覆盖关系。

## Verification
`crates/core/tests/fixtures/cua_linux_x11.py` 运行源码构建的 `cua_linux_x11` 测试二进制。私有 D-Bus、无网络 X11 下两份独立 Chrome 的 AX 分别只含自己的按钮，截图采样分别为红、蓝；一次 AX 点击后读到 ClickedBlue。GTK 两窗分别只含自身控件，坐标点击后回读 Confirmed-Beta，事件记录仅一次，覆盖后点击、滚动和拖动都被拒绝。
