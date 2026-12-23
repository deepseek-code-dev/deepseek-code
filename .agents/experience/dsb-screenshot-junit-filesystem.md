---
name: dsb-screenshot-junit-filesystem
description: dsb 的 TemporaryScreenshotsTest 在 Linux 上预期可清理 1 张截图，预演却返回 0；先核对 JUnit 临时目录的扩展属性支持。
---

## Symptom

`onlyMarkedUnchangedExpiredFilesOfInactiveTasksQualify` 在预演断言处返回 0，其他脚本派发和页面读取测试通过。

## Cause

`TemporaryScreenshots.mark` 通过用户扩展属性保存临时文件标志，无法标记或验证归属时，清理逻辑保留文件。JUnit 的 `TemporaryFolder` 默认使用 JVM 临时目录，不一定和实际截图目录在同一文件系统。本机 JDK 21 对 `/tmp`（tmpfs）的 `supportsFileAttributeView("user")` 返回 false，对项目目录（ext4）返回 true。

## Fix

`deepseek-browser-use` 的 `f8cef81` 会核实标志写入及安全删除能力；无法证明归属时保留文件。测试分别覆盖 JVM 临时目录与 Maven 构建目录。旧版本可在支持用户扩展属性的文件系统上建一个私有临时目录，用 `-DargLine=-Djava.io.tmpdir=<绝对目录>` 只改变 Surefire 测试 JVM 的临时目录。不要放宽截图归属检查，也不要据此认定所有 tmpfs 都不支持扩展属性。

## Verification

在 `deepseek-browser-use` 的 `b1ab82c` 上，默认目录下三个定向测试类共 15 项，只有该用例失败。切到项目 `temp` 下的 ext4 子目录，使用 JDK 21 执行 `mvn -o -B -ntp -pl playwright-server -Dgpg.skip "-DargLine=-Djava.io.tmpdir=$TEST_DIR" '-Dtest=TemporaryScreenshotsTest#onlyMarkedUnchangedExpiredFilesOfInactiveTasksQualify' test`，实际执行 1 项，通过，未跳过。未改线上服务或清理实际截图。

修复后默认 JVM 临时目录下 `TemporaryScreenshotsTest` 5 项通过、无跳过。验证记录见 dsb 的 `.agents/experience/screenshot-ownership-filesystem.md`。
