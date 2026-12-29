---
name: todo-invalid-item
description: TodoWrite 写多条中文任务提示 Invalid todo content or status 时按数组下标核对缺失字段。
---
## Symptom
六项待办被拒，缩写后的另一次写入成功，看似受中文长度限制。

## Cause
原始工具参数中第六项只有 content，没有 status。旧错误没有指出具体条目和字段。

## Fix
保留逐条校验，返回从零开始的下标、字段和允许的状态，不打印输入正文、不替缺失状态猜值、不部分写入。

## Verification
`invalid_todos_do_not_replace_saved_list` 验证前五条长中文合法，第六条缺状态、状态未知或正文为空时明确定位且原清单不变。
