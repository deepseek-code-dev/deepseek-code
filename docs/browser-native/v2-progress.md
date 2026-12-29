# Native Browser v2: measured progress

Same fixture pages, inputs and machine as the Task 1 baseline
(`docs/browser-native/v2-audit.md`). Calls / bytes of tool result the model
reads / wall time. Raw numbers: `evidence/v2-task5.json`.

| Scenario | Before v2 | Old calls, v2 output | v2 calls (snapshot, refs, waitForAny, clickAndObserve) |
|---|---|---|---|
| A sign-in (account, password) | 3 / 1690 B / 4845 ms | 3 / 1382 B / 1791 ms | 2 / 593 B / 1191 ms |
| B multi-step sign-in through a 6-digit code | 4 / 1873 B / 2718 ms | 4 / 1422 B / 2893 ms | 2 / 439 B / 1347 ms |
| C contact form with a validation error | 3 / 1066 B / 1317 ms | 3 / 760 B / 1342 ms | 3 / 600 B / 1810 ms |
| D checkout facts and the confirm button | 3 / 2049 B / 570 ms | 3 / 1741 B / 555 ms | 1 / 584 B / 564 ms |
| E list, detail and back, 21 pages | 21 / 3179 B / 1240 ms | 21 / 297 B / 1334 ms | 21 / 297 B / 1289 ms |
| Total | 34 / 9857 B / 10.7 s | 34 / 5602 B / 7.9 s | 29 / 2513 B / 6.2 s |

- Bytes fell 75% overall: compact results (no repeated binding, no
  `run_script OK`, no step counts) and diffs instead of whole page states.
- A and B no longer sleep a fixed second: `page.waitForAny` returns when the
  next step shows. C's v2 run spends its time on two real submissions; the
  browser's own form check is reported at once ("The browser's form check
  stopped the submission: ...") instead of a 5 s wait.
- Probes that failed in the baseline and pass now: filling a cross-site
  frame, clicking inside open shadow roots, AMBIGUOUS listing candidates,
  readonly business values (in `browserUse.snapshot()`), plain success in
  2 bytes (`OK`).

Diagnostics for a session: `dcl browser stats` (or `--json`); counts and
durations only, never page content, input or addresses.
