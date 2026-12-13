---
name: cua-helper-rollback-backup
description: macOS CUA Helper 激活失败时，旧文件恢复到原位不等于旧服务已恢复；重启失败后应仍有独立备份。
---

## Symptom

候选启动失败后旧 App 和 plist 已回到原位，但旧服务也启动失败。事务仍在，报错中的 `previous` 却不再存在。

## Cause

回滚直接把唯一的备份改名到正式路径，在验证旧服务之前就消耗了备份。

## Fix

保留 `previous`，在同盘暂存一份保留元数据的副本，记录副本身份后再独占改名。确认旧状态已恢复才按文件身份清理；重入时识别已经恢复的副本，不重复执行新请求。

## Verification

macOS 的 `cargo test --locked -p deepseek-code-cli --test cua_helper_install -- rollback_failure_keeps_recovery_paths_and_retries_only_on_reentry` 使用模拟服务和临时 socket。断言旧服务启动失败后两个 `previous` 均保留原内容，重入恢复后才清除，未再次签名。
