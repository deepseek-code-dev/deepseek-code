---
name: hula-command-reply-limit
description: HuLa 命令回复不能直接按 IM 默认长度发送；安装库的 im_message.content 只容纳 1024 个字符。
---

## Symptom
命令回复或主动通知超过 1024 个 Unicode 字符时无法按一条 HuLa 文本消息保存。直接沿用通用渠道的 4000 字符上限会使客户端和服务端不一致。

## Cause
HuLa 安装 SQL 中消息正文为 VARCHAR(1024)。Hub 会按渠道能力切分模型输出，但命令和主动通知也可直接进入渠道的 send，不一定经过模型输出切分。

## Fix
渠道声明 1024 字符上限，按 Unicode 字符边界切分直接发送的长回复；超长主动通知在请求前明确拒绝，避免调用方误以为只投递了一条。服务端按相同的 Unicode 码点数校验。

## Verification
`long_command_reply_respects_unicode_column_limit` 验证 1025 个非 BMP 字符按 1024 和 1 分两次发送；`hula_lists_owner_once_and_sends_only_to_an_explicit_room` 验证正常主动通知可送达、超长通知被拒绝。未将 SQLite 通过视为线上 MySQL 实测。
