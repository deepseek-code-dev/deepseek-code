---
name: cli-project-skill-resolution
description: A project slash skill works in a session but is missing from dcl skills list, help or execute.
---

## Symptom

A project command works as a slash invocation but the management command cannot find it or chooses a global copy.

## Cause

The installed skills manager reads the data directory, whereas the workspace resolver also selects project commands and plugin definitions.

## Fix

Resolve the effective workspace first. Use the slash discovery winners and merge installed metadata by path. Keep the installed display `name` separate from the resolver's `commandName`: `Legacy Fixture` must stay visible while executing `/legacy-fixture`. Apply mode, state and invocation restrictions, and execute through the normal slash path rather than inserting the definition as user text.

## Verification

`cargo test --locked -p deepseek-code-cli --test tools_cli skills::project_skill_uses_the_same_winner_for_management_and_execution` checks `-C`, duplicate names in three roots, list, search, help, mock model input and denial after disabling.

`migration::legacy_skill_import_is_isolated_previewed_and_discoverable` checks the display name, command search and both help spellings. `skills::skills_execute_uses_the_slash_name_for_an_installed_display_name` checks the expanded argument in the mock request.
