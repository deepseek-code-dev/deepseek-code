---
name: dsb 任务探测偶发 HTTP 500
description: Browser 在脚本执行前报 Cannot verify dsb task，原绑定任务随后仍能使用。
---

## Symptom

只读的任务列表请求偶发 HTTP 500，工具报告 no script sent；下一次查询同一个绑定可成功。

## Cause

健康检查通过并不保证任务列表端点这一刻也可用。客户端之前把一次 5xx 当作最终结果。没有证据表明任务已消失，服务端产生 500 的原因尚未确定。

## Fix

只对任务列表 GET 的 5xx 短暂等待后重查一次。持续失败时停止，不当作任务缺失。不要重放启动或脚本 POST，不对 4xx 重试。

## Verification

`tools::browser::tests::only_task_discovery_retries_a_transient_server_error` 用本机模拟端点验证首次失败后恢复、连续失败上限、403 和脚本 500 都只发送一次。`timeout_and_script_errors_do_not_replay` 也通过。
