---
name: video-flash-region-pts
description: Whole-frame scene detection misses a desktop window for one or two frames; point sampling instead flags scrolling text.
---

## Symptom
A window covering 1/16 of a 1080p screen disappears before ordinary samples catch it. Lowering a whole-frame threshold or comparing sparse pixels produces mostly scrolling noise. Index divided by average FPS also selects the wrong preview for variable-rate recordings.

## Cause
The changed region contributes little to a global score. Nearest and fast bilinear downscaling alias individual text strokes into large apparent changes. A screen recorder can hold an unchanged frame for an arbitrary interval.

## Fix
In `media/scan.rs`, compare area-averaged luma regions and match opposite edges on the same cells. Decay motion across idle time. Keep FFmpeg passthrough timing and read integer PTS with `settb=AVTB,showinfo=checksum=0`; add the input seek offset. Use those times for preview extraction and labels. Drain both pipes concurrently and kill the decoder on cancellation.

## Verification
On an 8,360-frame desktop recording the default `scdet` threshold missed the window. At six changed tiles with a 30-level difference, nearest and fast bilinear flagged over 7,800 unrelated transitions, area averaging zero. The real CLI returned the exact one-frame and two-frame intervals and the VFR preview. Regression: `cargo test --locked -p deepseek-code-core --lib -- media::tests::video media::scan::tests`.
