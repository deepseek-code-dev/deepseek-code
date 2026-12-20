---
name: cua-linux-xfwm-empty-desktop
description: Linux CUA reports missing EWMH _NET_CLIENT_LIST before opening the first application or after closing the last window under xfwm4.
---

## Symptom

`cua.diagnostics()` reports `ready: false` and enumerating windows fails on a trusted local display with a running xfwm4. Opening eShell makes enumeration work; closing it makes the error return.

## Cause

xfwm4 deletes `_NET_CLIENT_LIST` when the desktop is empty. The absent X11 property has type None and format 0, so treating every failed `value32()` as an unavailable window manager conflated a valid empty desktop with a configuration failure.

## Fix

In `crates/computer-use/src/platform/linux/x11.rs`, accept an absent list as empty only if the root points to a distinct window whose `_NET_SUPPORTING_WM_CHECK` points back to itself and `_NET_SUPPORTED` advertises `_NET_CLIENT_LIST`. Reject malformed lists and missing or inconsistent WM evidence. Do not change the identity and focus checks for input.

## Verification

The four `platform::linux::x11::tests` passed, including absent and malformed property cases. On Debian with xfwm4, the candidate listed the live eShell window by PID. After closing that last window, `xprop` confirmed the list was absent; the old CLI reported missing EWMH, while the candidate reported X11 ready and returned empty `list_windows` and `list_apps` results on the same display.
