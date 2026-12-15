---
name: model-picker-effort-redraw
description: In the inline /model picker, changing effort leaves only model rows visible and loses the search box and footer.
---

## Symptom
Filtering `/model` and pressing an effort arrow leaves only the updated model labels, shifted upward. The query still filters correctly, but the title, search field and hint disappear.

## Cause
The inline picker erases its relative frame on a caller-owned key and leaves the temporary alternate screen. `Screen::erase` cleared the terminal but retained the previous lines, height and cursor offset for relative frames. The next draw on a fresh screen skipped every unchanged row and moved relative to the old cursor.

## Fix
After successfully erasing a relative frame, discard the cached lines and reset the frame height and cursor coordinates. Keep the usual differential drawing while the frame remains visible. Invalidating the lines alone does not reset the origin.

## Verification
`cargo test --locked -p deepseek-code-cli --bin dcl relative_picker_redraws_unchanged_rows_after_erase` checks that the next frame allocates its rows and repeats the unchanged text. In a Linux tmux PTY, filter two models, select the second, and press Right then Left. The original build showed only two rows after Right. After the fix the heading, query, selected model, changed effort and hint remain visible, including when the hint wraps at 35 columns.
