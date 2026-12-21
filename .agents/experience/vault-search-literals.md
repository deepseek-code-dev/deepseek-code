---
name: vault-search-literals
description: A Brush git grep for the vault scheme requests credentials or reports a Vault failure instead of searching the index.
---

## Symptom

An ordinary source scan with a regex ending in `|vault://)` fails even though there is no credential to look up. A fully written example reference also needs a way to be matched literally.

## Cause

Checking only for the scheme before launching an external command confused a search pattern with an actual reference. The model's preflight hint observes shell text, whereas the launcher receives expanded arguments. The built-in `rg` does not pass through that launcher.

## Fix

Treat a bare scheme at a search boundary as text for `git grep`, `grep` and `rg`. Use `vault-literal://demo/token` for a complete literal. Decode the escape for search commands only, after excluding simultaneous credential expansion. Keep malformed references invalid, including the sentinel from a failed `dc-vault get`. Record the first trusted failure per script so the sentinel does not replace the original diagnosis.

## Verification

`vault_guard_ignores_search_prefixes`, `vault_search_literals_do_not_require_a_capability` and `vault_compound_errors_preserve_the_first_cause_and_block_launch` passed on Linux. They cover a real staged Git file, external grep, built-in rg, invalid and mixed arguments, and the absence of a launch marker after a failed credential lookup.
