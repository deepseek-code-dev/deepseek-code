---
name: cua-authorized-window-focus
description: An authorized send stops before input because the intended Linux X11 window is in the background, and the agent asks for the same authorization again.
---

## Symptom

A foreground check rejects the request before typing. The model treats the failed precondition as a consumed authorization. Retrying the entire action indiscriminately would risk duplicates after a timeout.

## Cause

The skill had to check the window before input, but the available operations brought it forward only as part of input. The execution policy did not distinguish a safe prerequisite from an uncertain submission.

## Fix

Separate focus from input. For an authorized operation, verify the intended window and empty editor read-only, bind its window ID, and use `app.activateWindow()` if needed. Re-read the window, account, conversation and message baseline before input. Stop on cancellation, denial, changed targets, an existing draft or uncertain delivery. Do not activate during inspection or replay a click on timeout.

## Verification

The Linux skill's offline AX fixture (`../dev-support/deepseek-code/session-5e8a949d-20261221/duet-window.cjs`) checks activation, insert and submission counts separately. Seventeen scenarios passed: the unchanged background target gets one of each, an already focused target skips activation, and a lost click receipt or timeout never gets a second submission. This fixture does not send a message. The real CUA JS prelude with a mocked host rejected unbound activation and invalid AX waits before dispatching input and sent the bound ID for activation and observation.
