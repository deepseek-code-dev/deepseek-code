---
name: dcd-reduced-motion-reply
description: DCD shows the Working label but its reply logo remains completely still when macOS Reduce Motion is enabled.
---

## Symptom

The waiting row is present before the first token and after a tool, but the logo looks frozen even across a long wait. Component tests can pass because they check the markup, not the rendered animation.

## Cause

Waiting used the breathing logo. Both the logo stylesheet and a chat-wide `animation: none !important` rule disable animations under `prefers-reduced-motion: reduce`. Selecting the spinning class alone is not enough.

## Fix

Use the spinning logo for the pending reply. Scope a reduced-motion exception to `.conversation-content .deepseek-code-logo-spin` so only that progress cue turns in discrete 22.5° steps every half second. A 45° step leaves all eight rays aligned. Do not change the user's system settings.

## Verification

Four `MessageList.replyIndicator` cases failed before the change and all ten passed after. In the macOS release app with Reduce Motion on, use a local model that waits before and after ToolLoad. Compare the same 84 × 84 pixel logo region in aligned follow-up screenshots. The original pair was identical, while the updated pair differed by 2,864 pixels. Reading mode also showed the mark; stopping the reply cleared the status. Screenshots: sibling `dev-support/deepseek-code/assets/dcd-reply-motion-20261216/`.
