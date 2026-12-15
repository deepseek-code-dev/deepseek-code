---
name: cloudflare-login-disabled-submit
description: A Vault-backed Browser call fails before submitting on a long-open Cloudflare login page even though both inputs pass validation.
---

## Symptom

The Browser call reports failure. The email and password inputs are populated and valid, but Log in stays disabled and Cloudflare asks to reload after a verification problem.

## Cause

The script waits for the button to become enabled before it clicks. A page verification error can keep it disabled independently of Vault resolution. The status-only Browser result does not identify the failed step.

## Fix

Check the form's validity, disabled state and verification message without reading values. Only when no submission took place and the page explicitly asks for a reload, reopen the official login page and verify the origin and form again. Do not replay an uncertain submission. Check for the dashboard separately after clicking.

## Verification

On macOS the bound page had been open for about 20 hours. Reloading restored the enabled submit path and the authenticated Browser tool completed one click. The login request returned HTTP 400 with a verification error. This verified submission, not successful sign-in; further verification required human intervention.
