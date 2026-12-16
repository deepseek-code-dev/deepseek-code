---
name: macOS dcd 追问后新回复停在输入框下方
description: 没有上滚，第二轮开始却出现回底按钮，ResizeObserver 已触发但聊天不再跟随。
---

## Symptom

首问正常，追问时只能看到用户气泡，后续回答在可视区下方。点击回底会恢复，但下一次内容替换又可能停止跟随。单测只模拟内容增长、不模拟同时发生的滚动事件时无法复现。

## Cause

macOS WebKit 在替换等待中的回合时会先报告滚动位置变化，随后才通知 ResizeObserver。实测没有任何用户上滚输入，`scrollTop` 却从 725 变成 665，最大滚动距离从 725 增至 752。只比较前后 `scrollTop` 会在布局更新前误判为主动上滚。

## Fix

在 `useScrollToBottom` 中，只有可滚动范围不变时才把单独的向上位移当成拖动滚动条。滚轮、键盘、触摸等明确的向上输入仍立即暂停跟随，即使内容同时增长也不抢位置。内容重排且仍在跟随时直接在布局完成后对齐底部。

## Verification

`npm run test:run -- src/features/chat/useScrollToBottom.test.tsx` 的 `WebKit shifts` 按实测时序先失败后通过。原生调试版再次出现 60px 回退时下一帧恢复底部，长列表结束时 `scrollTop` 和可滚动上限均为 1210，聚焦消息区按 PageUp 后停在 906，点回底后恢复 1210。不要仅凭 Chromium 或 jsdom 的结果断定 macOS WebKit 已修复。
