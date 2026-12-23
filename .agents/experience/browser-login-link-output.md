---
name: browser-login-link-output
description: A sign-in URL from command output can appear in a second model request, replay or raw request recording even when its credential follows a fragment marker.
---

## Symptom
An email read through Bash exposes a one-time sign-in link to the model, which can copy it into Browser arguments or reasoning. Hiding the command preview alone does not protect the next request.

## Cause
The link is an output value, not necessarily a command-line option or query parameter. Masking after request assembly also misses spill files and native history copies.

## Fix
Recognize specific login-link paths before results enter history or model dispatch. Issue short-lived references only from a successful, complete, direct foreground stdout. Check the bound origin before consuming a reference and before navigating; use fixed sensitive code, not model-supplied JavaScript. Protect the other copies without issuing references. Existing raw recordings are not retroactively changed.

## Verification
`cargo test --locked -p deepseek-code-cli --test diagnostics login_link_is_protected_before_history` compares the mock gateway's next request, `requests --show` and replay: the fake fragment is absent and an ordinary documentation fragment survives. Runtime tests `login_link_split_across_pipe_reads_discards_only_the_affected_spill` and `login_link_is_origin_bound_single_use_and_never_echoed` cover stream boundaries and bound dispatch.
