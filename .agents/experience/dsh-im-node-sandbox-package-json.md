---
name: dsh-im-node-sandbox-package-json
description: DSH-IM Discord 的离线消息路由在首次加载时报 Node 文件读取拒绝，或启动器隔离环境中缺 package.json。
---

## Symptom

内存模拟尚未送入第一条消息就失败。Node 的文件权限检查拒绝读取包清单，而临时启动器只映射了 bin 和 src。

## Cause

共享模块直接依赖仓库根目录的 package.json。允许读取 src 不会让它的父目录文件可读，挂载两个子目录也不包含该文件。

## Fix

在离线 Node 测试的 `--allow-fs-read` 中精确加入这一个文件，并在启动器的 bwrap 沙箱中将其只读映射到 `/app/package.json`。不要开放整个仓库，也不要关闭权限检查。

## Verification

Node 26 下，临时验收脚本 `python3 -I -B test_resume.py` 由 30 通过、1 失败变为 31 通过、无跳过。另在禁网沙箱中加载实际 Discord 独立启动器的 8 项直接依赖，核实无写入及无关文件读取授权。此检查不等同于真实 Gateway 连接。
