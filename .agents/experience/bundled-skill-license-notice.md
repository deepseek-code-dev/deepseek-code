---
name: bundled-skill-license-notice
description: A bundled skill with NOTICE.md was labeled Apache-2.0 in the invocation prompt regardless of the upstream license.
---

## Symptom

Bundling the MIT-licensed `reframe` with its own `NOTICE.md` and `LICENSE.txt` would give the model a contradictory Apache-2.0 attribution, even though the installed files were correct.

## Cause

`skills::bundled_resources::Resources::prepare` selected the resource prompt whenever a bundle contained additional files. It treated the presence of `NOTICE.md` as proof of one specific license.

## Fix

The shared prompt points to each skill's own `NOTICE.md` without asserting a license. The notice records the source and references the bundled license text.

## Verification

`cargo test --locked -p deepseek-code-runtime --lib skills::bundled_resources::` covers `reframe_is_available_by_slash_only_and_keeps_its_mit_license` and `skill_creator_bundle_is_installed_and_served`. Both passed on Linux: the MIT skill keeps its notice without the Apache label, and the Apache skill retains its upstream attribution.
