---
name: regression-fixture-workspace-isolation
description: CLI alias, non-Git workspace, Node and PTY regression fixtures fail together when TMPDIR points inside the checkout.
---

## Symptom

An alias fixture cannot find `alias/project/a.md`, a plain directory looks like a worktree, or a PTY never sees the title at the end of its status line. These failures can persist on the regression runner's individual retries.

## Cause

The test workspaces live below `TMPDIR`. The checkout contributes an ancestor `.git`, project instructions, a Node package scope and a long path. A Git ceiling alone cannot stop code that walks `Path::ancestors()` and checks `.git` directly. Some PTY fixtures clear the child environment, so the worker also needs a writable default socket directory independently of `TMPDIR`.

## Fix

On Linux, keep the actual files in a private directory below the project's `temp/`. Run the affected compiled test binaries in a private mount namespace with a short alias for that directory outside the checkout. For example, create `work/home` and `sockets` under a fresh `$case` and run `bwrap --ro-bind / / --dev-bind /dev /dev --proc /proc --bind "$case/work" /mnt --bind "$case/sockets" /tmp --setenv TMPDIR /mnt --setenv HOME /mnt/home --chdir "$crate" "$binary" --exact "$test"`. The binds are local to the test process. Use the runner's stack size, loopback proxy exclusion and clean worker environment. Do not move or remove the checkout's `.git`.

## Verification

With the original Linux binaries and the same failed test names, 82 of 91 passed under the short alias. The remaining six `terminal_pty` and three `tools_cli` alias tests reported worker startup errors when the fallback socket directory was read-only. Binding the separate writable socket directory fixed all nine without changes to the CLI or assertions. Source checks and legacy display-name compatibility were separate failures.
