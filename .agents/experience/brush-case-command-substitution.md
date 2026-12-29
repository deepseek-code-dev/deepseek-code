---
name: Brush case patterns terminate command substitutions early
description: Check tokenizer delimiter depth when case works on its own but fails inside $().
---

## Symptom

In built-in Brush, `printf '%s\n' "$(case abc in abc) echo yes;; esac)"` showed a syntax error and printed the tail of the script instead of `yes`. The outer printf could still exit successfully.

## Cause

The tokenizer counted the pattern's mandatory closing parenthesis as the end of the substitution when its optional opening parenthesis was absent.

## Fix

Track case clauses per substitution using complete tokens and balance each implicit opening parenthesis only when starting its pattern. Do not treat quoted text or arguments to echo as shell keywords.

## Verification

Run `case_patterns_do_not_close_command_substitutions` in the runtime library. It covers explicit and implicit patterns, alternatives, nested cases, nested substitutions and ordinary words. The debug CLI also returned `brush result: yes` for the original command.
