---
name: browser-detach-receipt
description: Browser reports a closed page after detach, although the CLI can still read the same tab.
---

## Symptom

The compact response to `browserUse.detach()` reported a closed page; normal output also claimed Chrome had closed. The CLI could read the original tab after handoff. Explicit detach inside CLI scripts could clear the saved target.

## Cause

The script ledger used the same flag for dropping a controller and closing an owned page. An attached tab is not owned, so even closing its controller only releases the connection.

## Fix

Record the target ID before a successful detach or release of a borrowed tab. Preserve it in CLI output and managed state. Report detachment separately in native compact and normal output, and only report a close when an owned page ended.

## Verification

`live_cli_managed_session_controls_and_human_check` retained the same ID after both detach and close on an existing tab. `live_native_managed_session` verified compact and normal receipts and continued CLI access. `live_script_close_releases_only_this_page` on the verified X11 display confirmed that closing an owned Chrome still ended its process.
