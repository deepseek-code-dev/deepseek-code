---
name: watch-receipt-after-once
description: dcl watch run --once 退出或监听中断后，在线会话已完成但 last_result 仍为空。
---

## Symptom

空闲终端收到固定任务并完成，监听进程却早已退出。仅查询监听注册表会一直看到已排队，没有最终执行结果。

## Cause

入队和执行发生在不同进程。注册表中保存的是监听进程最后收集的回执；在线会话只写自己的投递记录和回合。会话最近的回合也可能来自别的输入。

## Fix

状态和历史查询使用注册表快照，按原会话实例、队列 ID 和请求 ID 校验投递，找到该输入对应的回合。只在返回值中合并实时结果，不清空在途记录，不改计数。下次监听仍可收集最终结果、输出一次，并写入有界历史。

## Verification

CLI 测试 `resume_waits_for_continue_and_preserves_notifications` 覆盖查询再收集不重复。Linux 隔离 tmux 和本地 TLS IMAP 实测：让模拟模型等候，向监听发 SIGINT，放行模型。未按键的终端完成一轮，status 和 history 显示同一回合；重启 `run --once` 只输出一次最终事件，不再唤醒。
