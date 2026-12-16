---
name: model-picker-available-height
description: A long /model list stops after eight entries and leaves most of a tall terminal empty.
---

## Symptom
The model picker scrolls through a small set of entries even when the terminal has room for many more.

## Cause
The model picker used the generic compact picker limit and a relative screen origin. A fixed hint allowance also miscounted the space needed when the hint wrapped.

## Fix
Anchor the model picker at the top of its temporary screen. Deduct the actual heading, search field, spacing and wrapped hint from the terminal height and use the remaining rows for models. Recompute on resize and avoid padding short search results. Keep the compact limit for other pickers.

## Verification
`cargo test --locked -p deepseek-code-cli --bin dcl model_picker` covers tall and narrow layouts, wrapped hints, filtering to one or no rows, and aligned model names. The Linux PTY scenario in `crates/cli/tests/terminal_pty/background_panel/restore.rs` checks the visible row count and the restored prompt after cancelling.
