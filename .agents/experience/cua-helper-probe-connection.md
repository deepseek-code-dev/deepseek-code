---
name: cua-helper-probe-connection
description: CUA Helper 旧连接在同路径重新绑定后仍能应答；status 不能将本地或已被替换的 Helper 的诊断视为当前服务状态。
---

## Symptom

`ping` 成功不代表接下来拿到的权限报告属于当前 socket 上的 Helper。即使同一连接的 PID 和路径字段都一致，旧服务也可能在路径换绑后继续应答。

## Cause

普通 `CuaSession` 允许在首次连接缺失或被拒时回退到本地。另一方面，Unix socket 的路径被重新绑定不会关闭已接受的连接；仅对比路径字符串也无法发现换绑。

## Fix

直接在指定 socket 的同一连接上做有界 `ping` 和 `diagnostics`，核对 `via_helper`、PID 和路径。管理探测再比较前后的设备号和 inode，换绑或 PID 改变时只重做一次只读探测。工具分派不使用这条重试路径。

## Verification

`cargo test --locked -p deepseek-code-computer-use --lib -- ipc:: unix_socket_ipc` 的 `status_detects_rebinding_while_old_connection_can_still_reply` 用临时 socket 复现换绑；`cargo test --locked -p deepseek-code-cli --bin dcl -- cua_commands` 覆盖连续两次 PID 改变、异路径和本地诊断拒绝。仅验证 IPC，不验证 macOS 授权继承。
