---
name: scrollback-preview-snapshot-width
description: A longer Read preview path makes the post-collapse snapshot differ between a PTY and a non-interactive cargo test.
---

## Symptom
`read_preview_fits_ascii_and_cjk_paths_and_opens_all_returned_rows` shows an ellipsis after collapsing the preview even though the original snapshot shows the complete path.

## Cause
`Scrollback::toggle_index` lays out the block at the current terminal width, which defaults to 80 columns without a terminal. The test captured the earlier snapshot after `reflow(180)`. Renaming `core` to `runtime` made the fixture long enough for these two widths to yield different headers.

## Fix
Reflow at the same explicit width after collapsing and before comparing snapshots. Keep the narrow-width truncation, complete body and exact collapsed header assertions.

## Verification
Run `cargo test --locked -p deepseek-code-cli --bin dcl read_preview_fits_ascii_and_cjk_paths_and_opens_all_returned_rows` without a terminal, then run the emitted test binary with the same filter in a PTY configured with `stty rows 28 cols 68`. Both selected one test and passed.
