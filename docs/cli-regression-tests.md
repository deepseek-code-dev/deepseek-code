# dcl 回归测试

修改 `crates/` 下的任何代码后，确认没有影响其他功能：

```bash
. ~/.local/dcl-build-env.sh        # 仅本机 Linux 需要
git diff --check
node scripts/regression.mjs        # 与 origin/main 相比的改动
```

脚本找出改动影响的所有 crate（包括依赖它们的），编译一次，再同时运行三个测试程序。失败的测试会单独重跑一次，结果分三种：

- `FAILED … twice`：真的失败。先在未修改的代码上跑同一个测试，区分是这次引入的还是原有问题。
- `UNSTABLE`：并行时失败、单独通过。要找出原因并修好，不能只当作机器忙。
- `Everything that ran passed`：没有失败。仍要看有没有 `UNSTABLE`。

`--list` 只显示会跑什么，`--base <提交>` 换比较的起点，`--all` 跑全部，`--skip <包名,…>` 跳过本机编译不了的包（报告里会列为 `NOT TESTED`）。改到 Desktop 会编译检查；改到 `src/` 另按 [Desktop 回归测试](desktop-regression-tests.md) 执行。

推送分支后，GitHub 的 `Core tests` 会自动跑一组核心测试，合并前必须通过。它不包括终端界面、Super Agent 等较慢的测试，不能代替上面的脚本。

然后做 [人工检查](cli-manual-checks.md) 里与改动有关的几节。

汇报时分开写：跑了什么、结果如何、哪些没有验证（例如 Windows）。没跑的不能写成通过。

## 新功能和修复

电话功能见 [Phone calls](phone-calls.md)。`cargo test --locked -p deepseek-code-phone` 使用本地 SIP/RTP 对端和模拟语音、模型，覆盖注册恢复、鉴权、路由、插话、空识别恢复、延迟写盘时的发包、通话结束及录音开关，无需真实号码或模型。也检查旧线路、媒体网段限制、RTP 来源锁定、双向拒绝原因、423 注册重试，以及 Linux 下信令和媒体分用两个回环地址。另跑 `cargo test --locked -p deepseek-code-cli --bin dcl -- phone:: im_commands::tests`，检查 `--media-network`、模型请求、推理过滤、工具轮数、工程资料边界和 IM 适配。将 `TMPDIR` 指向独立的临时目录，不要设成包含源码的父目录；IM 工程列表按设计排除临时工程。

上述 CLI 电话测试还检查号码映射在重启、忙线和归档等场景下的行为，终端工具轮次与来电并发时的顺序和隐私，线路默认共享策略，以及会话笔记的隔离、大小、禁用、旧写入失效和挂断后的无工具模型请求。用合成语音验证跨通话上下文见[人工检查](cli-manual-checks.md#sip-电话仅回环)。

已用 `dcl phone setup` 准备资源时，可将 `DCL_PHONE_TEST_VOICE` 设为该数据目录下 `resources/voice` 的绝对路径，跑 `cargo test --locked -p deepseek-code-phone --lib worker_survives_barge_in_and_expires_only_while_idle -- --ignored`，验证真实语音进程取消后可继续合成、通话中保留模型、空闲后释放。

能自动测的写成测试，测试名和断言说明要保证什么，不必再写进文档。测试做不到的（真实终端的观感、真实平台、真机、真实服务）才写进人工检查。

## 写测试的规则

- **环境变量**：测试进程会继承宿主会话的变量，造成 `Background control channel does not own this session`、`Worker model snapshot does not match the selected model`、`Git directory override in effect` 等失败。脚本已清除 `DEEPSEEK_CODE_*` 和 `GIT_*`；直接用 `cargo test` 时自己用 `env -u` 清除。需要改变环境的测试用 `tests/support/test_env.rs` 在子进程里重跑自己，不要修改本进程的变量。
- **可执行文件**：测试里写出后要直接运行的脚本，用 `crates/runtime/tests/support/executable.rs` 的 `write`；要用另一个路径运行 `dcl` 时用 `share`，它建硬链接。只有要替换或删除文件的测试才用 `copy`：调试版 `dcl` 有 600 多 MB，并行复制会拖慢磁盘，让别的测试超时。直接用 `std::fs` 写会偶发 `Text file busy`。
- **等待**：等一件必定发生的事，期限写一分钟；正常时不会等那么久。产品自己的期限不要为了测试放宽。
- **独占资源**：要占满整个进程共享的名额（例如会话数上限）的测试，单独占一个进程，见 `session_capacity_is_process_wide_and_releases_after_snapshots`。
- **时钟**：检查重试间隔用暂停的 Tokio 时钟和 `manual_clock`，网络通信期间不能让时钟自动前进。
- **终端**：单元测试不能查询光标或切换 raw mode，后台运行时会被内核停住。光标用 `crate::terminal::cursor_position()`，尺寸用 `crate::terminal::size()`。
- **工具加载**：执行类测试用 `tests/support/tool_loading.rs` 开启需要的非核心工具。报 `Pass its exact name in the ToolLoad names array` 时先检查这里。
- **清单**：新增打开会话或直接访问数据库的调用，要登记到 `crates/runtime/tests/storage_inventory/`。

不要用真实凭据和真实会话：数据目录用临时目录，模型用本地模拟服务。

## 原生 Browser（真机，需显式运行）

改到 `crates/browser-cdp`、`crates/browser-use-rs`、`crates/runtime/src/tools/browser/` 或 Browser 的分发、恢复时，除上面的脚本外，再用非 root 用户、有显示器（或 Xvfb）的环境跑 [Browser 文档](browser-tool.md#live-verification) 末尾的真机命令。它们默认 ignored，脚本不会跑；每条都要实际运行到测试，筛选为 0 条不算通过。CLI 那条用本次构建的 `dcl`，检查旧 dsb 地址上的哨兵 0 次请求、dsb/java/npx 测试桩没有运行（dsb 后端已移除）。`node --version`、`python3 --version` 各一次来自系统提示的环境探测，不属于 Browser 链路。设置 `DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT`（远程再加 `DEEPSEEK_CODE_BROWSER_CDP_ALLOW_REMOTE=1`）可在已有浏览器上重跑。

## 已知失败

- Windows：`tools::linux_env::tests::unpack_copies_hard_links_keeps_symlinks_and_skips_devices` 在所有平台检查只有 Unix 才创建的符号链接。
- `services::hook_progress::tests::real_hook_success_failure_timeout_and_cancel_clear_status` 依赖钩子的 2 秒期限，机器很忙时可能失败。
