---
name: cua-stale-screenshot
description: A changing X11 title leaves getScreenshot successful but empty even with settle enabled.
---

## Symptom
Immediately after navigation, a screenshot request can finish without pixels or output.

## Cause
The X11 capture rechecks its target after Composite redirect. A title change invalidates the frame, but the snapshot preserved the error only as a note. Neither the ordinary stale read retry nor the settle loop saw a retryable result.

## Fix
Mark stale frames independently of their diagnostic. Read the same window again, not the input action. During settle, distinguish these frames from permanent omissions. Explicit screenshot helpers write the reason if no frame arrives.

## Verification
In a private Xvfb, `changing_title_screenshot` changed WM_NAME three times during redirect. Before the fix it returned only a stale note; after the fix it captured the final title and returned an unmapped-window reason after minimization.
