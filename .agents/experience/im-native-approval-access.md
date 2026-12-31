---
name: IM 原生按钮审批的发送者准入
description: 接入原生按钮时，不能把平台确认交互或会话中存在审批当作用户授权。
---

## Symptom

群里非白名单用户发文字会被拒绝，但原生审批回调可以直接走到待处理请求。

## Cause

`InboundEvent::CardAction` 不经过 `handle_message`。平台确认按钮点击只表示收到事件，校验会话和请求 ID 也不能证明点击者获准。

## Fix

`ImHub::handle_card_action` 在消费请求前调用与文字相同的 `ImSettings::allows_sender`，使用平台提供的点击者 ID，再按会话键和请求 ID 解析一次。

## Verification

`hub::inbound_tests::discord_gates_files_and_buttons_by_sender_and_conversation` 用回环服务验证未获准者和错误会话均不消耗请求，获准者在原会话点击只生效一次。
