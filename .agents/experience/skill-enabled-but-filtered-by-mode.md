---
name: skill-enabled-but-filtered-by-mode
description: A new user skill has state user and help works, but neither slash nor model invocation is enabled in the current mode.
---

## Symptom

`dcl skills state NAME` reports `user`, yet `dcl skills search NAME` reports `modeEnabled`, `userInvocable` and `modelInvocable` as false.

## Cause

The global state and the active mode's selected skills are independent. Older versions turned `all` into a snapshot of selected skills on the first panel toggle. Newly installed skills then fell outside that list. Existing lists may also be intentional.

## Fix

Check `activeMode` and `modeEnabled` in the affected workspace, then compare `dcl skills state NAME` with `dcl skills state NAME --mode ID`. For a missing allowlist entry use `dcl skills state NAME user --mode ID` when requested. Do not switch a whole allowlist to `all`. A global explicit `off` must be lifted separately. On inherited lists store only exceptions, not the currently discovered names.

The CLI reports the cause as `disabledReason` for disabled rows, on a rejected execution and for a matching interactive slash name. A single global state query or update warns on stderr when that enabled state is filtered out. Keep the stdout pair unchanged. Suggest the existing invocation style, especially `user-only`, rather than enabling model access. A frontmatter exclusion is not a mode setting.

## Verification

In an isolated Linux PTY the old panel froze 21 names and hid a subsequently added project skill. With the fix, toggling `agent-mail` stored only that exclusion, all three flags stayed true for a new skill, and checking the last exclusion in `/mode` restored `all`. On the old `selected` file a scoped enable added just one name and an explicitly globally disabled skill stayed inaccessible. See `skills_state_mode_edits_are_scoped_and_do_not_freeze_discovery` in `crates/cli/tests/tools_cli/skills.rs`.

`skills_state_warns_about_filtered_install_without_widening_access` checks a skill added after a selection, separate stdout and stderr, refusal before explicit enablement, and restricted access after the scoped change.
