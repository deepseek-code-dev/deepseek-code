---
name: browser-offline-sdk-catalog
description: Offline Browser and default core SDK catalog tests see Browser on the first request on machines with local Chrome.
---

## Symptom

`responses_offline_browser_loads_without_binding_hint` fails before checking the hint, and `sdk_cli_requests_default_core_tools_and_loads_an_on_demand_one` reports an extra Browser.

## Cause

Removing the CDP endpoint and backend settings selects the native default. It still discovers an installed Chrome, including in macOS Applications, and makes Browser resident without opening a page.

## Fix

In the offline SDK client only, set `DEEPSEEK_CODE_BROWSER_CHROME` to a missing file inside the fixture root. An explicit path prevents fallback to host discovery. Keep the real Chrome tests on their separate launcher.

## Verification

Both exact cases failed on macOS with the original client and passed with the corrected client against the same installed release. The Responses assertion checks Browser appears only after ToolLoad and that neither tools nor input contains a task binding hint.
