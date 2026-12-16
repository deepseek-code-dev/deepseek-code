---
name: node-save-directory-handles
description: Keep Node save_name replacement and lock cleanup in the validated directory on Unix, including when a parent is exchanged for a link.
---

## Symptom

A save planned inside workspace/temp could follow a changed parent when creating its staging file or removing its lock. Reading a pre-existing lock as a PID could also hang on a FIFO before the process timeout started.

## Cause

Path validation and later pathname-based file operations resolve the parent separately. An existing lock entry in a workspace is not necessarily an ordinary file.

## Fix

Walk from the workspace using directory descriptors and `NOFOLLOW`. Open the lock nonblocking, check its type, take a nonblocking advisory lock and check the inode. Hold the descriptor through process completion. Create exclusively and rename and unlink relative to the open parent. Refuse replacement when the parent changes.

## Verification

`cargo test --locked -p deepseek-code-core --lib tools::node::` covers a swapped parent, outside sentinel, FIFO and symlink locks, and competing writes. The Linux tests verify the outside file is unchanged and the original directory contains no leftover staging file or lock.
