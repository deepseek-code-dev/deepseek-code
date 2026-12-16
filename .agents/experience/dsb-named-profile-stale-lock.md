---
name: dsb 具名 Chrome 资料的残留锁
description: Linux 上 dsb start --profile 提示 Profile has a lock marker，区分在用的 Chrome 与异常退出后残留的失效链接。
---

## Symptom

用独立 dsb 服务启动已存在的具名资料时，即使没有 Chrome 使用它，也可能在导航前收到 `Profile has a lock marker`。

## Cause

dsb 检查锁标记是否存在，失效的 `SingletonLock`、`SingletonSocket` 和 `SingletonCookie` 软链接也会触发检查。换服务端口只隔离浏览器实例，不能清除具名资料原有的锁。异常退出还可能在磁盘上留下 Unix socket 文件，即使没有进程监听，`SingletonSocket` 此时也不是悬空链接。

## Fix

先核实锁中主机名为本机、对应 PID 已不存在、无浏览器使用该目录、三个标记均为本用户软链接且 Lock 和 Cookie 已悬空。只查相关浏览器和目标套接字，不枚举无关进程的文件描述符。

若 socket 目标仍在，需确认它是本用户 Chrome 私有临时目录（0700）中的同用户 Unix socket，两处 Cookie 链接配对，`ss -xap` 和 `/proc/net/unix` 都没有该路径，并且对该地址做限时 `AF_UNIX` 流式连接、不发数据，明确得到 `ECONNREFUSED`。连接成功、超时或任一检查不明时保留现场。复检无占用、链接未变后，只将三个已确认失效的链接移到新建的 0700 私有备份目录，再使用原具名资料启动。不移动 socket 目标、不关闭共享实例、复制登录数据或删除资料目录。

## Verification

本次在另一端口用 `dsb start --browser chrome --display :1 --profile <名称>` 启动成功；在 Discord 开发者门户核实了已登录的应用列表、新建对话框和取消后的空列表。原共享浏览器未关闭。

后续在目标文件仍为 socket 但明确拒绝连接的情形下，仅备份三个链接，原专用服务重新启动同一具名资料成功，门户仍已登录且列表正常加载。
