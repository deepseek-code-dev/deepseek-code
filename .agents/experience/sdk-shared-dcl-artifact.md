---
name: sdk-shared-dcl-artifact
description: SDK mock requests lose a newly resident tool midway through tests when another build replaces target/debug/dcl.
---

## Symptom
The Responses test can use ToolScript on the first turn, yet subsequent SDK tests omit it from the first request even though the linked CORE_TOOLS includes it.

## Cause
The integration test and CLI run as separate processes. Another build can replace the shared target/debug/dcl name between launches, including during a long test run. Different library fingerprints alone do not isolate that executable path.

## Fix
Compare the shared executable inode and feature strings against the candidate in target/debug/deps. For SDK tests, point CLAUDE_SDK_TEST_EXE at the verified absolute candidate path. For tests that use CARGO_BIN_EXE_dcl directly, build the baseline in a separate target directory. Even sequential builds can reuse a newer binary from another source tree when the relative source paths match and the workspace files are older than the baseline build.

## Verification
With the same sessions_misc test binary, sdk_cli_requests_default_core_tools_and_loads_an_on_demand_one and sdk_toolscript_approval_allow_and_deny_keep_input_and_history failed via the replaced shared path and both passed with the candidate pinned.

After a baseline build, the workspace test reported `unexpected argument '--session'` and `skills list` selected the global definition. The executable had the baseline inode and `--help` lacked `watch`. Recompiling the changed runtime, CLI and migration test, confirming a distinct inode and checking the `watch` subcommand before launch yielded ten passing migration, skill and watch cases.
