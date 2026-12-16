---
name: macos-cua-signed-upgrade-ssh
description: An authorized same-certificate Computer Use helper upgrade sees a signing identity over SSH but cannot sign the candidate before service handoff.
---

## Symptom

`dcl cua helper install --signing-identity …` failed at `codesign --force` before stopping the running helper. The old PID was still ready and the signed executable matched its backup.

## Cause

The SSH session could enumerate the matching signing identity, but the login keychain reported that interaction was not allowed. Seeing a certificate there does not prove the private key is usable in that session. The same installed CLI with the same certificate succeeded under the logged-in user's Aqua session.

## Fix

For an explicitly approved upgrade, back up the signed app and LaunchAgent. Compare the existing leaf certificate with the available signing identities. Run the normal installer with that identity in a dedicated desktop Terminal, writing its exit status to a private file. Do not downgrade to ad-hoc signing, change keychain access, reset permissions, or repeat an uncertain handoff.

## Verification

The installer exited 0 in Aqua. `codesign --verify --strict` accepted the replacement and it satisfied the original designated requirement; the leaf certificate was unchanged. The executable hash and PID changed. `launchctl print` and `dcl cua helper status` agreed on the new PID. Accessibility, Screen Recording and `via_helper` were true, and the CLI and MCP both returned a nonempty application list.
