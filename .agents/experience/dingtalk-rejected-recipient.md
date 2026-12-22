---
name: 钉钉单人推送不能只凭消息查询键判定成功
description: ImNotify 向一个员工发送时，批量单聊接口可能同时返回 processQueryKey 与被拒绝员工列表；检查业务结果而非 HTTP 或查询键。
---

## Symptom
旧版钉钉通道能把错误响应或收件人被拒的响应转换成成功回执。

## Cause
单人发送复用钉钉批量单聊接口。消息查询键不能证明每个收件人都被接受；旧代码还在缺少查询键时生成本地随机 ID。

## Fix
先检查 HTTP 和平台错误码，再检查 invalidStaffIdList、flowControlledStaffIdList 和 filteredStaffIdList。每次只有一个目标，任一列表非空都应报错。仅接受非空 processQueryKey，不回显员工列表或原始响应。

## Verification
`cargo test --locked -p deepseek-code-im --lib channels::dingtalk::tests::no_delivery_receipt_for_errors_or_rejected_recipient` 对应的单测已通过，覆盖同时带查询键和拒收列表、缺失或空白查询键以及 HTTP 和业务错误。验证范围是响应判定逻辑，不代表已在线送达。
