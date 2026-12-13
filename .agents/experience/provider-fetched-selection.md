---
name: provider-fetched-selection
description: In /provider, preselect saved models in the fetched checklist and persist only explicit changes, including an empty selection.
---

## Symptom

Fetching models for an existing provider showed no checks. Unchecking a model could not remove it, and an empty selection could add the highlighted row instead.

## Cause

The picker started with an empty selection and reused the new-connection flow. That flow treats Enter with no checks as selecting the cursor and rebuilds selected models from endpoint metadata. Reusing it for every prechecked row would overwrite local settings.

## Fix

Preselect the intersection of the provider's enabled IDs and the full fetched list. Compare the checks with that intersection, not the filtered viewport. Review only new models and explicit removals, using deletion confirmation when there are no additions. Preserve unlisted models and replace or clear a removed startup default.

## Verification

`cargo test --locked -p deepseek-code-cli --bin dcl provider_panel::tests::fetched_models` covers filtering, saved overrides, clearing all checks, cancellation and a failed preference write. A macOS tmux run with a local model endpoint also verified Ctrl+A, mixed changes saved with Ctrl+S, re-fetch, deletion of all listed selections and restart on the remaining manual model.
