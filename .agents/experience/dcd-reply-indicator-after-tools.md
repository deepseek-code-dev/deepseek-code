---
name: dcd-reply-indicator-after-tools
description: DCD loses the visible waiting status during tool-only turns or after a search before the first answer text.
---

## Symptom

An active assistant response without reasoning appears idle while tools run or between the last tool result and the first answer text. Reading mode may show no status text at all.

## Cause

MessageList suppressed waiting whenever any tool call existed, even after completion. A running turn label made the waiting text screen-reader-only even in reading mode, which hides that label. Cumulative content can also contain commentary from before the tool.

## Fix

Use the active assistant (skip pending steers) and the last ordered `messageSteps` entry. Keep visible working feedback through tool steps; only show thinking for active reasoning with actual text in chat. Stop when loading clears or a terminal turn arrives.

## Verification

`npm run test:run -- src/features/message-list/MessageList.replyIndicator.test.tsx src/features/message-list/MessageList.interop.test.tsx src/features/message-list/MessageList.reading.test.tsx src/features/message-list/MessageList.readOnly.test.tsx src/features/message-list/MessageList.test.tsx` passed 28 tests. The indicator suite reproduced eight failures before the fix. This is component evidence, not a native WebView run.
