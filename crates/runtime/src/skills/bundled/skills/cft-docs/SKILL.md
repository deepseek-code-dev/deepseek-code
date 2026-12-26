---
name: cft-docs
description: "用 cft（cf-file-transfer）经 Cloudflare Worker 和 R2 在机器间传文件或目录：上传、远程拉取、断点续传、SHA-256 校验、清理和慢速排查。"
whenToUse: "用户指定 cft、cft push/send/get、Cloudflare 文件中转，或想在 SSH、SCP、Tailscale 中继很慢时比较大文件传输方案。"
user-invocable: true
disable-model-invocation: false
---

# cft 文件中转

数据路径是发送机 → Cloudflare → 接收机。`push` 只用 SSH 启动接收端下载，不会加速 SSH 交互。内置的是指南，不是 `cft` 程序或账号。

## 先确认范围和环境

- 上传会把文件交给第三方。用户未授权云中转时先确认；源代码优先走 Git。不要上传密钥、令牌、含凭据的配置或未检查的整目录。任何拿到链接的人都能下载，不能把链接写进公共日志、提交或报告。只通过获准的私密渠道交付链接。
- 发送端先运行 `command -v cft` 和 `cft --help`。缺少时优先复用可信的 `cf-file-transfer/public/cft`，或从 `https://files.deepseek-code.dev/cft` 下载到新目录，检查来源和内容后安装到 `~/.local/bin/cft`，权限 755。不要把下载内容直接管道给 shell。无需 `cf` CLI。
- `send`、`push`、`ls` 和 `rm` 需要发送端授权。默认服务是 `https://files.deepseek-code.dev`；先确认 `CFT_URL` 未指向不可信主机。仅检查 `${CFT_HOME:-$HOME/.config/cft}/auth` 是否可读、权限是否为 600，不输出内容，不转发给接收机。缺授权时使用已配置的发送机或请用户在本机安全配置，不在聊天中索要令牌。
- 脚本需要 Bash 3.2+、curl、常用 Unix 工具和 `sha256sum` 或 `shasum`，打包目录还需 tar。确认接收机可访问服务、磁盘能同时容纳分片和完整文件。使用新的目标目录，避免覆盖同名文件。

## 选择传输方式

1. 已有可用 SSH 登录且远端有 Bash：`cft push ./app.zip user@host:/opt/staging/`。无需在远端安装 cft。成功后会尝试删除云端副本；失败时先检查远端文件和云端状态，避免重复上传。错误输出可能含下载链接，私密保存并脱敏后再报告。
2. 需要分开上传、下载，或使用宿主的 SSH 连接配置时：发送端 `link=$(cft send ./app.zip)`，接收端 `cft get "$link" ./incoming/`。两台机器不共享 shell 变量；通过获准的私密通道传递链接。可通过 SSH 工具的 `stdin_file` 传送权限为 600 的链接文件，远端用 `IFS= read -r link` 读取。没有安装 cft 但有 Bash 时可传入审查过的脚本并用 `bash ./cft get "$link" ./incoming/`。不需要传 auth。
3. OpenWrt 等只有 BusyBox ash 的设备不能直接跑 Bash 版 `get`。对单个文件，可在新目录用下面的方法拉取。`expected` 来自发送端原文件的 SHA-256，通过可信通道取得；只有校验成功才能交付或运行。

```sh
umask 077
curl -fsS --connect-timeout 10 --retry 3 -C - -o payload.part "$link" &&
  printf '%s  payload.part\n' "$expected" | sha256sum -c - &&
  mv payload.part payload
```

目标位置末尾的 `/` 表示目录，缺失时自动创建；省略位置时 `get` 用当前目录，`push` 用远端登录目录。发送目录会生成 `.tar.gz`，下载不会自动解压。先检查归档条目，再解压到新的空目录。空文件不能上传。

## 验证、续传与清理

- `send` 标准输出是链接，`get` 标准输出是保存路径，进度和错误在标准错误。确认接收端字节数、SHA-256 与源文件一致。`get` 会校验服务端提供的摘要；已有文件一致时直接跳过，不算一次测速。
- 下载中断时用原链接和目标重跑 `get`，保留 `.cft-*` 分片，不要对同一目标并发重跑。默认上传 8 路、每片 16 MiB；下载 32 路、每片 1 MiB。连接重置或设备内存紧张时试 `CFT_JOBS=4 cft get "$link" ./incoming/`。链接失效或已删除时才需重新上传。
- 直连 Cloudflare 慢时，可用已授权的本地代理对照，例如 `ALL_PROXY=socks5h://127.0.0.1:1080 cft get "$link" ./via-proxy/`。先核对端口及已有代理和 `NO_PROXY` 设置。分别记录上传、下载耗时，按成功接收字节数除以秒数报告速度。部分下载、重试和校验失败单独列出，不当作完整吞吐。
- 接收端校验后，发送端用 `cft rm "$link"` 清理本次副本，再删除本次的临时链接文件。`cft ls` 可查存储状态，避免暴露其他文件和链接。默认服务未手动删除的文件 3 天后清理；不要删除仍需交付的链接。
