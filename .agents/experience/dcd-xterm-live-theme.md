---
name: dcd-xterm-live-theme
description: dcd 的终端底色与应用主题不同，或在切换系统明暗模式后已有终端仍保留旧配色。
---

## Symptom
聊天和右侧栏已切换主题，终端的输出区、光标或隐藏标签仍沿用之前的颜色。

## Cause
xterm 自己绘制文本、光标和选区，外层容器的 CSS 不会覆盖构造时传入的固定主题。只在创建时读一次颜色也不会更新存量会话。

## Fix
以 `applyGeneralSettings` 切换的根元素 `dark` 类为准，从应用 CSS 变量读取终端配色。每个已挂载的 `TerminalBody` 监听根元素类变化，原地设置 `xterm.options.theme`，卸载时断开监听。不要用主题作为组件 key，也不要直接根据系统偏好覆盖用户指定的浅色或深色。

## Verification
`src/components/TerminalPanel.test.tsx` 覆盖两个标签的亮暗切换、流和输入保留。浏览器中把通用设置设为 System，打开两个终端并模拟深→浅→深；两个 `.xterm-viewport` 的背景均在 `#15171C` 和 `#FFFFFF` 之间切换，原有节点和提示符保留。固定 Light 时模拟系统深色仍保持浅色。
