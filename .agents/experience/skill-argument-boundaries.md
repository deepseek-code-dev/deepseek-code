---
name: skill-argument-boundaries
description: Keep personal skill arguments and generated paths out of shell invocation planning, for both slash and Skill calls.
---

## Symptom
A data-only personal skill unexpectedly requires shell approval or rejects prose before the model sees it. Session or directory placeholders inside the supplied prose can also change value.

## Cause
The hosts parsed the combined instructions after adding the skill location and expanding arguments. The parser could no longer distinguish those values from the author's template. Positional argument splitting also checked quotes even when the template only needed raw text.

## Fix
Build the shell plan from the original skill body. Substitute placeholders once in its text segments, append unused arguments as text, and send only authored shell segments through the existing permission path. Split words only for positional placeholders; don't parse the resulting instructions again.

## Verification
`skills::discovery::tests::personal_arguments_are_text_in_non_executing_render` exercises the original failure without starting a shell. `skills::discovery::render::tests` checks command provenance, positional quotes, literal values and size/count limits. For process acceptance, inspect the rendered instruction block or tool result at a loopback model (not the slash input or tool-call arguments), with a separate data directory and author-call counter per case.
