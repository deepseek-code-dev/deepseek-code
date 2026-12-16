---
name: parallel-test-env-isolation
description: Parallel core tests lose git or python3 from PATH, or Python reads another tool test's settings and falls back to the default interpreter.
---

## Symptom

The real Git review and bundled Python script tests intermittently fail with ENOENT or skip Python. The `environment` binary can accept a deliberately missing `python.path` and run the system interpreter instead. Running each case alone hides the problem.

## Cause

The skill default tests replaced PATH with an empty directory. Only the writers took the mutex; unrelated Git and Python spawns inherited the temporary PATH. Parallel Node and Python tests also replaced the same process-wide `DEEPSEEK_CODE_DATA_DIR`. Saving and restoring an environment variable does not isolate overlapping tests.

## Fix

`crates/core/tests/support/test_env.rs` re-executes just the named libtest case and sets overrides on the child command. The parent owns the temporary directory, checks that exactly one test passed, and forwards skip diagnostics. The caller can now use real PATH lookup and real settings reads without changing the runner's environment.

## Verification

The four-thread commands under “并发测试的环境隔离与 MCP 存活检查” in `docs/cli-regression-tests.md` exercised five skill cases and ten environment cases on Linux. All passed with `--nocapture`, no missing-interpreter skips, including the invalid `python.path` assertion and explicit Node interpreter precedence over a different PATH entry.
