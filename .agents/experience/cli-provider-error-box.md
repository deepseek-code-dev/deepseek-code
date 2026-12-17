---
name: cli-provider-error-box
description: dcl 耗时行只剩 HTTP 400 和任务编号，OpenCode 模型要求允许请求数据训练的原因没有显示。
---

## Symptom

前台回合结束后只显示 HTTP 状态、服务主机与 `/tasks show`。任务诊断保留了 `invalid_request_error`，但看不出模型受数据使用设置限制。

## Cause

提供方的自由文本可能回显用户输入，核心层只保留固定词表。训练限制未命中分类，且 Worker 前端只读取末尾的阶段、状态和次数。耗时行以单行文本保存，恢复时不会重新请求模型。

## Fix

用 `remote_error_category` 把这类拒绝映射为固定说明。`parse_failure_summary` 只还原词表内的类别和标识，`structured_failure_message` 将其加入 HTTP 诊断。实时和恢复界面都在 `turn_footer` 按当前宽度画框，不读原始响应，不把边框写入历史。耗时行在原 HTTP 摘要前加 `Failed`，保留 `/tasks show ID`、时间和指标；框内显示 HTTP 诊断和已知原因，不重复任务命令或编号。旧状态行没有保存的原因不能凭状态码推断。

## Verification

`cargo test --locked -p deepseek-code-cli --bin dcl http_error_box` 的脱敏原因和旧状态行用例修复前均失败。修复后在 `terminal::todos::` 与 `worker_frontend::failure_tests::` 中通过，覆盖 24/60/80/160 列、任务编号、伪造诊断、取消和非 HTTP 状态。

## Provider's own words

`ApiError`、诊断、日志和事件仍只含固定词表。`note_provider_message` 在进程内保留最近一次失败响应的 `error.message`（清理凭据和 URL 参数、拒绝疑似请求回显、限 300 字），`record_worker_failure` 仅在摘要匹配时写入该任务 `failure.json` 的 `provider_message`，前端只把它放进错误框和本机保存的结束状态行。不要把它并入 `summary`：摘要会进入日志、父任务和模型上下文。
