---
name: vite-scratch-worktrees-watch-limit
description: Vite exits with ENOSPC watching full scratch worktrees below the workspace temp directory.
---

## Symptom
The Vite dev server announces readiness, then exits with a file watcher limit error for a path below `temp/` on Linux.

## Cause
Scratch checkouts contain their own copies of the repository. Vite recursively watched each of them in addition to the active source.

## Fix
Exclude the absolute workspace scratch directory in `server.watch.ignored`, not every folder named temp. No system-wide inotify change is necessary.

## Verification
On the same checkout with the same scratch copies and watch limit, `npm run dev -- --port 5328` stayed available and the isolated `/api/health` proxy returned healthy. `npx vitest run devServerGuard.test.ts` passed all six proxy tests.
