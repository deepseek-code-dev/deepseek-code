---
name: ssh-profile-fixture-approval
description: A non-interactive tool-choice test reaches SSH list but cannot use a saved loopback profile despite --allowed-tools SSH.
---

## Symptom
The model loads SSH and calls `list`, then searches locally or tries shell logins until the turn limit. The stream records a permission denial rather than an empty profile list.

## Cause
In Auto mode `PermissionManager::broad_auto_grant` excludes a tool-wide SSH allow. Without a classifier the request needs manual approval, which the non-interactive `steer_run.py` harness declines.

## Fix
For a preauthorized, disposable loopback fixture, select `--permission-mode ask` explicitly and allow only the fixture tools for that launch. Check permission events separately from tool selection. Do not change the user's settings.

## Verification
With the same old debug CLI and saved loopback profile, the Auto pilot had a denied list and no final answer in seven requests. With explicit Ask and the fixture allow list, `ToolLoad`, SSH list and SSH run returned the fixture version in four requests without a denial. The pilot was excluded from the paired comparison.
