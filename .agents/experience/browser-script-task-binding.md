---
name: Browser first script on a cold local dsb endpoint
description: First page call fails on an unbound session or starting dsb health on Windows returns OS error 5 under a nested Job.
---

## Symptom

The model needed a separate shell health command, log read and task start before it could read the page. A Windows cold-start test also failed creating the health helper, even when the test launcher reported isolation.

## Cause

Health, a session's saved task ID and a running browser task are independent. A missing ID previously prevented page commands from reaching dsb. On Windows, leaving the worker Job does not necessarily leave an outer Job that denies another explicit breakaway.

## Fix

Show the binding in the exposed Browser definition. On an approved page call, wait for the local dsb CLI to report readiness if needed, verify the service, bind once and start a visible task only if absent. If Windows denies creation with breakaway, launch the health helper inside the host Job instead. Do not retry a command that may already have run.

## Verification

`sdk::responses_browser_exposes_binding_and_sends_code` checked the unbound and bound definitions and the exact code sent to dsb. `tools::browser::tests::live_owned_blank_page` first reproduced error 5, then passed on a private loopback port with the same host restriction. A second script read the title set by the first on the same task. After task release the listener still belonged to the test JVM with zero active tasks; an idle stop released the port.
