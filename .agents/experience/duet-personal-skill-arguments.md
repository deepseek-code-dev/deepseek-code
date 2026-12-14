---
name: duet-personal-skill-arguments
description: A Duet directory used as a personal skill can expand literal user text as shell context before the model sees it.
---

## Symptom

A literal shell-shaped fragment passed to a personal `/duet` created a synthetic marker in an isolated workspace. The same argument in the resource-backed bundled skill stayed literal.

## Cause

F8 renders the personal skill with user arguments before parsing shell segments. Instructions in the skill body cannot prevent this earlier expansion. The bundled resource path uses a different renderer.

## Fix

For this data-only skill, `shell: none` intentionally selects no supported shell. F8 rejects parsed shell segments before launching them; this is a fail-closed guard, not a literal argument mode. For text needing template syntax or unmatched quotes, invoke `/duet` alone first, then give the text in a normal user message, not another skill argument.

## Verification

With a fresh F8 data directory and loopback fixture, the editable personal copy loaded directly with multiline quoted arguments. Inline and fenced shell-shaped arguments both stopped with an unsupported-shell error before any model request or marker creation. No desktop interaction was needed for this test.
