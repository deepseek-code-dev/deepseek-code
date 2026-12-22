---
name: dclite-live-bash-probe
description: Distinguish a real dclite Bash round trip from a small model's plausible answer or extra prose.
---

## Symptom
With Qwen3-0.6B, `dclite` can exit successfully after one inference and describe a file it never read. An exact whole-answer comparison can also reject a real tool result when the model adds a sentence.

## Cause
The completion protocol allows a final text reply without a tool call. The model chooses whether to use Bash, and the final answer is model text, not raw stdout.

## Fix
Use a new private working directory and put a fresh random line in `probe.txt` without including that value in the prompt. With a local model, allow exactly one `cat probe.txt` and ask “Execute `cat probe.txt` using Bash. Return only stdout.” Check for two inference rounds and an exact match of the random line. Record extra text separately; a zero exit code alone is insufficient.

## Verification
On Debian with llama.cpp b13598, Qwen3-0.6B-Q8_0, reasoning off and temperature zero, two independent runs of the installed `dclite` each took two model rounds and reproduced the fresh line. Both included introductory prose. Other prompts that returned guesses in one round failed the check.
