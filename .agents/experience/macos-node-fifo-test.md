---
name: macos-node-fifo-test
description: On macOS, even unrelated Core unit tests fail to compile because the Node save-lock fixture uses rustix::fs::mkfifoat.
---

## Symptom

`cargo test -p deepseek-code-core --lib` fails with E0425 in `tools/node/saved.rs` before the selected tests run. Release builds still compile.

## Cause

The Unix test module is compiled on macOS, but rustix 1.1.4 excludes `mkfifoat` on Apple targets. Filtering tests does not exclude their code from compilation.

## Fix

Create the FIFO in the test's private temporary directory with POSIX `libc::mkfifo` and mode `0o600`. Keep the `CString` alive through the call and check its return value. Leave the production directory-relative lock operations and both refusal assertions intact.

## Verification

On macOS arm64, `cargo test --locked -p deepseek-code-core --lib -- tools::node::saved::tests::` selects all three passing save tests, including `fifo_and_symlink_lock_entries_are_refused_without_reading_them`. The P1 filter `tools::node::` includes these tests; `tools::node::tests` misses them.
