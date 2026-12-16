---
name: session-cron-layout-warning
description: dcl startup and /doctor report cron as an unexpected data root entry after a session schedules a job.
---

## Symptom

Startup warns about `cron` even though `/doctor status` reports a current layout version. The directory may contain a pending one-shot job for a running session.

## Cause

`CronCreate` used `<data-dir>/cron/<session-id>.json` for session jobs without registering `cron` in the layout's root allowlist. Both startup and doctor checked the allowlist. This is unrelated to the system crontab.

## Fix

Keep the existing path for compatibility with running processes. Use the same directory constant in `DataLayout::session_cron()` and `ROOT_ALLOWLIST`, and derive the session job file from that accessor. Do not delete or move a live job file to clear the warning.

## Verification

Run `cargo test --locked -p deepseek-code-core --no-default-features --lib tools::cron_jobs::tests::session_cron_survives_layout_checks_without_hiding_unknown_entries`. The test schedules a one-shot job, checks repeated layout validation preserves its bytes, verifies `cron-other` is still reported, and collects the due job exactly once.
