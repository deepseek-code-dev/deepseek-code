---
name: linux-cua-ax-window-owner
description: A Linux X11 query selects the right window but returns no AT-SPI controls when its WM_CLASS differs from the accessibility application name.
---

## Symptom

`get_app_state` succeeds with the expected PID but an empty tree. Native AT-SPI sees a button in that process; `cua_js` does not.

## Cause

X11 resolved the caller's selector, then the AX walker reused that string as an AT-SPI application-name substring. The two identifiers need not agree, and the AX name need not be unique.

## Fix

Verify the local X11 window owner with XRes and match the registry root by the D-Bus connection's PID. Refuse ambiguous targets, do not follow a foreign sender's children, and bound the AX observation. Do not guess by name when identity is unavailable.

## Verification

Use an isolated X server and session bus with two same-name GTK applications. Compare the native button with `dcl cua call get_app_state` and `cua_js` queries. Also test missing owners, ambiguous windows and a suspended fixture. Use a short private helper socket path: a `SUN_LEN` error occurs before AX dispatch and is not an empty-tree reproduction.
