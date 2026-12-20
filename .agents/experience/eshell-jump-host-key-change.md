---
name: eshell-jump-host-key-change
description: eShell blocks jump host authentication after the SSH daemon behind an existing port forward changes, even if the local OpenSSH client already trusts the new key.
---

## Symptom

A previously working SSH jump profile stops at host key verification before forwarding to the final target. The TCP connection succeeds and updating the local OpenSSH known_hosts file does not fix eShell.

## Cause

Switching from Dropbear to OpenSSH can change the public host key behind the same public host and port. eShell stores independent normalized host/port records in its own ssh-trust.json file. Earlier versions turned the mismatch into a generic error without retaining the compared keys or exposing recovery in the connection log.

## Fix

Verify the forwarded endpoint's public fingerprint via an independent trusted management connection to the server. In eShell, remove only the exact old jump record after verification, reconnect and explicitly verify the new key. Never remove the unrelated target record or automatically trust a changed key. eShell commit 3b81ea9 keeps the mismatch and the affected hop in the failed attempt and reuses the existing confirmation and locked record comparison.

## Verification

Compared public endpoint fingerprints with the server's public keys over a separately authenticated LAN session. In an isolated Linux desktop test, cancelling preserved the store, confirmation removed only the old jump key, and reconnecting required fresh approval before credential entry. A two-server loopback test verified no credentials went to either server on mismatch and both logins succeeded after explicit removal and approval.
