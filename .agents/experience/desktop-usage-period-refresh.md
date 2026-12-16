---
name: desktop-usage-period-refresh
description: Account Usage jumps when switching periods or shows a previous period after rapid changes.
---

## Symptom

Switching 7/30/90 days collapses the centered Usage dialog during loading and remounts its daily card. A late response can replace the newest period.

## Cause

AnalyticsPanel replaced the entire scroll area with a spinner, sized the dialog by its content and applied every response regardless of the current selection. The selected primary button also lacked the secondary button’s 1 px border, shifting adjacent controls by 2 px.

## Fix

Give the dialog a viewport-capped height, reserve a transparent border on the selected button, keep the current cards mounted with aria-busy during refresh and ignore results after effect cleanup. On failure offer a retry rather than showing stale counts as current.

## Verification

`TZ=America/New_York npm run test:run -- src/components/AnalyticsPanel.test.tsx` passed four tests. A delayed 90-day response cannot overwrite the 30-day result, the existing card stays mounted, and the costs dashboard loads only once during the switch. The macOS debug window's Accessibility frames and the development page's bounding rectangles stayed identical for the dialog and all three period buttons after the border fix.
