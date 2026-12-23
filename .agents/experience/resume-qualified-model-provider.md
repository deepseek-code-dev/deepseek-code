---
name: resume-qualified-model-provider
description: Cold resume with -m B::model reports a provider conflict before the source can hand off a native window, even though --provider B -m model works.
---

## Symptom
After a session used provider A, `dcl --resume <id> -m B::model` stopped with `Provider conflicts with qualified model ID`. Neither provider received a request. Supplying `--provider B -m model` succeeded.

## Cause
The CLI filled the missing `--provider` from the saved session before resolving the provider explicitly named in `--model`. The shared selector correctly rejected what looked like two conflicting explicit choices. This happens before handoff budget calculation.

## Fix
In `config::select`, prefer an explicit `--provider`, then the provider in the command-line model, then the resumed provider. Keep the full model argument for conflict validation. A bare model must still inherit the session's provider, not the global default.

## Verification
`config::search_tests::saved_selection_survives_restart_and_explicit_provider_wins` checks plain resume, a bare name, a qualified switch and conflicting explicit flags. With isolated loopback providers, create a Responses session on A and run `/compact`. Conflicting flags issue no request. With only `-m B::model`, A receives the native window without the pending prompt; B receives the portable summary and prompt once, not the opaque window. A subsequent plain `--resume` stays on B.
