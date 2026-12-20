---
name: kwrt-ssh-key-path-ownership
description: Kwrt Dropbear rejects a valid temporary SSH key under /tmp even when the key directory is 0700 and authorized_keys is 0600.
---

## Symptom

An independent Dropbear listener for a router SSH port migration accepts the expected host key but refuses the test login with `Permission denied (publickey)`.

## Cause

Dropbear checks the ancestors of the directory supplied to `-D`. A private subdirectory inside world-writable `/tmp` still fails this check. The sticky bit does not suffice. The router's `logread -e dropbear` identifies the unsafe ancestor.

## Fix

Keep the original SSH service available. Use an isolated directory under a root-owned, non-group-writable home for the temporary listener's `-D` directory, with directory mode 0700 and authorized_keys mode 0600. Do not change `/tmp` permissions or disable key checks. Check all parent directories before switching services. Remove the temporary listener and its authorization after verifying the managed service.

## Verification

On Kwrt with Dropbear 2025.89, moving the same test public key from a private directory below `/tmp` to one below `/root` made a strict-host-key, batch-mode login on port 22 succeed. The managed Dropbear and OpenSSH listeners were then each tested with a real login, and the original authorization file was restored and compared byte for byte.
