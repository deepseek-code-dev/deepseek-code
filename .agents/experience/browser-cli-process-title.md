---
name: browser-cli-process-title
description: A running Linux Chrome becomes invisible to browser-use after startup when its command line is parsed as NUL-delimited argv only.
---

## Symptom

`browser-use start` succeeded but the next `run` sometimes reported a stopped Chrome. The profile's `SingletonLock` still named a live process. Checking whether extensions were disabled could fail the same way.

## Cause

Chrome can rewrite `/proc/PID/cmdline` from separate arguments to a space-separated process title followed by NUL padding. Exact argv comparisons then fail. Substring matching alone confuses different profile names with a common prefix.

## Fix

Use the same switch matcher for the profile and extension flags. Compare complete arguments when available, otherwise match switch boundaries in the rewritten title without splitting paths on spaces. For attachment also check the profile owner, loopback port, browser WebSocket and selected tab under the session lock.

## Verification

`chrome_switches_survive_process_title_changes` covered both encodings, spaces in the path and a prefix collision. `live_native_managed_session` exercised a real Chrome without inherited DISPLAY, rejected a mismatched endpoint and an untrusted extension, and returned control to the CLI after detach.
