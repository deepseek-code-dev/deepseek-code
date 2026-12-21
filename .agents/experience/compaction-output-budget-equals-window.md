---
name: compaction-output-budget-equals-window
description: A 4M model auto-compacts at about 25k and stops before any summary request when max_tokens equals context_window.
---

## Symptom
The CLI suggests `/compact` or a larger window after successful main requests. The auto-compaction record has no request sequences, summary or new boundary. The foreground task's `failure.json` says the compaction output budget leaves less than 1,024 input tokens.

## Cause
When `max_tokens` equals `context_window`, the first CLI request reserves everything except its estimated input for output. `history_replay.rs` reuses that reserve on tool continuations and caps the auto threshold at the remaining input capacity plus one. Summary generation separately uses the full model cap, not the reduced first-request reserve. In `generation.rs` the input allowance is 90% of the window minus the cap and a 1,024-token margin, floored at zero. The minimum-input check fails locally. Continuing uncompressed can also fail the main capacity check.

## Fix
Separate the turn's output ceiling from the per-request budget. For durable CLI turns with a known window, reserve only `min(4096, output_limit)` for capacity checks, then size the actual output to the remaining space on each request, including after a failed compaction. Use reported input plus the new history when available. For text summaries, use at most 8,192 output tokens in live sessions; cold imports keep the configured cap. If the resulting cap leaves less than 1,024 input tokens and the usable window has at least 2,048 tokens, use `min(32768, usable / 2)` for both planning and the outgoing request (`window_limited`). No model configuration change is required.

## Verification
For `subq-savant-1.4-free`, a 4,194,304 window and equal cap produced a 4,168,842 output reserve. The recorded auto estimate was 25,535 against 25,463; the uncompressed check needed 33,288 against 25,462. No summary request was sent. Before the fix the local CLI gateway reproduced the premature capacity error and rejected `/compact` before HTTP. After the fix, `cargo test --locked -p deepseek-code-cli --test sessions_misc -- compaction_summary_stream::` passed all 28 cases. The three `completion::shared_window_` cases verify that 110k input plus a Read result continues without compaction at 4M, the same input triggers exactly one summary at 128k, and `/compact` at 4M persists a summary for the next request. `native_engine::generation::tests::shared_window_leaves_room_for_summary_input_and_output` checks caps below, equal to and above the window. These are local checks, not live provider acceptance.
