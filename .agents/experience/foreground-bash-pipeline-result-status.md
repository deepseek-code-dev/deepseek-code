---
name: foreground-bash-pipeline-result-status
description: Diagnose a foreground Bash result with useful output and success true that the tool loop persists and sends to the model as an error.
---

## Symptom

`strings fixture.bin | rg F3MARK | head -10` returns ten lines with exit code 141, `success: true` and no timeout, but the next provider request prefixes them with `Error:` and the session's tool call has `is_error=1`.

## Cause

The shell recognized status 141 (128 + SIGPIPE) as a possible early pipe closure. The builtin dispatcher independently treated every nonzero `exit_code` as a failure. An aggregate 141 alone cannot distinguish a successful reader from a standalone `exit 141`, a failing last stage, or a pipeline with another failed stage.

## Fix

For foreground Bash, use the last pipeline's stage statuses before the shell discards them. Only mark partial success if the last stage returned zero and all failures were upstream 141s. Preserve the aggregate code, stderr and stdout; use `pipeline_sigpipe` to explain the partial output. The builtin dispatcher honors that marked Bash result without overriding explicit errors, timeout or cancellation. If stage information is unavailable, keep the nonzero result a failure. As with `PIPESTATUS` itself, an upstream program deliberately returning 141 has the same numeric status as SIGPIPE.

## Verification

On Linux, run the real CLI against a loopback Anthropic fixture with a synthetic, NUL-delimited file larger than brush rg's stdin limit. Compare the exact output and both error flags in the follow-up HTTP request and the synthetic session database. Verified embedded and subprocess brush, external Bash, explicit and mixed-stage failures, managed timeout promotion and SDK interrupt. `bash_pipeline_partial_never_overrides_an_explicit_failure` and `pipeline_cut_short_requires_a_successful_reader_and_no_other_failure` cover the classification boundaries.
