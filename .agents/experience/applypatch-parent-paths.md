---
name: applypatch-parent-paths
description: ApplyPatch used to reject sibling project paths with .. before checking permissions, even with full access.
---

## Symptom
An authorized absolute patch works but the same file addressed as `../docs/page.md` fails preflight.

## Cause
The resolver refused every parent component to avoid cancelling a symlink with `..`. Joining a relative path onto a Windows verbatim root can also normalize the components too early.

## Fix
Walk the original components from the workspace. Only step back from an existing directory with no link or junction redirects. Check the canonical target or nearest existing parent against the trusted roots; full access still requires a direct path. Reuse this resolution during pre-write verification.

## Verification
`cargo test --locked -p deepseek-code-core --lib apply_patch` covers authorized roots, aliases, nonexistent components and symlink escapes. `cargo test --locked -p deepseek-code-cli --test tools_cli apply_patch_tool::` covers an unread sibling, a successful read/update/add with full access, and refusal outside the allowed roots in ordinary bypass mode.
