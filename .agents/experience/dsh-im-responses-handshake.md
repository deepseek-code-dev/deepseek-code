---
name: dsh-im-responses-handshake
description: dsh-im 隔离联测的模型代理报 model route，但 dc-server 已返回有效答案，导致追问检查被提前终止。
---

## Symptom

只允许 Responses HTTP POST 的测试代理记录了未允许的请求，主请求却成功返回，联测因代理错误标志提前退出。

## Cause

在隔离复现中，dc-server 先发起同路径的 WebSocket GET 升级，被拒后回退到 HTTP POST。原测试代理把握手和所有未知请求都记作同一个致命错误，仅看最终模型调用次数无法区分。

## Fix

测试代理继续拒绝升级，仅对已认证、路径精确匹配、无请求体、符合预期握手头的请求单独计数。其他请求仍按原规则拒绝并终止测试。仅用分类计数诊断，不记录请求原文。不要把本地复现当成没有请求细节的历史线上故障定论。

## Verification

无外网回环环境中，11 个握手及异常分类用例通过。用实际 DiscordRuntime、适配器、dc-server 和模拟 Discord、模型提供方联测，拒绝一次升级后同一会话完成两轮，第二轮包含首轮历史；未知路由使后续请求继续失败。测试进程正常退出。
