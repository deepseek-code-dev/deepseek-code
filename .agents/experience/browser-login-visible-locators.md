---
name: browser-login-visible-locators
description: Native Browser rejects a visible-only CSS locator while waiting for the second step of a sign-in.
---

## Symptom

The sign-in guide's `input[type=password]:visible` failed with `invalid_selector` even on a page with one visible password field and one hidden duplicate.

## Cause

The native locator engine passed `:visible` directly to `querySelectorAll`, which does not implement this extension. Checking visibility after strict resolution would still fail on duplicates.

## Fix

Handle the trailing filter per top-level selector branch before counting, indexing or strict resolution. Use the same visibility predicate as `isVisible()`. Keep literal attribute values, escaped colons and nested CSS syntax intact.

## Verification

`live_visible_login_locators_filter_before_resolution` passed against Chrome, covering a hidden dialog and input, an open shadow root, mixed selectors, literal `:visible`, and rejection of malformed CSS.
