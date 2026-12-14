---
name: duet-x11-selection-probes
description: A directed paste stops before the intended client asks for text because another X11 process probes TARGETS on ownership change.
---

## Symptom

On an isolated X server, the foreground window receives the directed key event but cannot retrieve the advertised text formats. The selection owner reports an XRes PID mismatch even when the window never requests text.

## Cause

An observer can request the list of formats as soon as selection ownership changes, before the intended application makes its request. The first requester need not be the intended client.

## Fix

Check XRes for each request. Ignore foreign TARGETS probes without a reply, without extending the deadline. Never provide text to a foreign or unverified requester. Recheck the focused window, empty editor and selection ownership before the single delivery. Destroy only the temporary owner window on exit.

## Verification

With an authenticated private TigerVNC X server, XTEST disabled, a synthetic Xlib client received one matching payload despite a duplicate request. A separate-process requester received nothing. Existing and replacement owners survived, and a timeout, cancellation or focus change left no temporary owner. This verifies X11 selection handling, not Electron message delivery.
