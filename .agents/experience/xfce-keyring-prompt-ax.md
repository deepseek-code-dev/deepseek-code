---
name: XFCE 默认密钥环提示的辅助功能核验
description: 在 Linux XFCE 上，Computer Use 匹配 gcr-prompter 但未给出可用控件时，如何区分创建和解锁提示并验收。
---

## Symptom
桌面应用启动时出现系统密码窗口，Computer Use 匹配到程序但看不到可用的辅助功能树。

## Cause
本例中 Secret Service 没有默认集合，系统显示的是创建提示而非解锁提示。应用窗口的辅助功能状态不能代表独立的系统窗口，也不能用于判定阻塞因果。

## Fix
在正确的 XFCE 会话总线上使用原生 AT-SPI 校验系统程序归属、创建提示、两个空的安全控件和确认动作。只在用户明确授权创建时定向操作，避免全局键盘、剪贴板和凭据回显。未确认的提交不重放。

## Verification
确认一次后，原对话框消失，Secret Service 默认集合由不存在变为存在且已解锁。应用本身是否登录需另验。
