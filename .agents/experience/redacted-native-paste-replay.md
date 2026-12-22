---
name: redacted-native-paste-replay
description: Native compaction reports a small retained window but the next request still contains a huge redacted JSON line.
---

## Symptom
After resuming, the model compacts again after a short tool call despite a small retained estimate. Ordinary valid-JSON replay tests pass.

## Cause
Redaction can consume JSON escapes in a saved Responses input. The original document parses but the redacted version does not. Also a measured native window can have a small local estimate while the prior actual request counted the entire document.

## Fix
For native replay only, recognize a large standalone redaction-marked document line, preserving its exact redacted bytes, surrounding instructions and opaque items. Never refill from the unredacted row. In threshold and transport budget checks distinguish a pre-projection measured native window from subsequent projected requests.

## Verification
Three affected native windows were checked offline using an isolated copy: the attachment matched the redacted payload byte for byte. `cargo test --locked -p deepseek-code-cli --test sessions_misc -- legacy_json_ partial_wire_counts_use_reported_input_plus_text_growth` passed all three tests. The redacted case used a high prior measurement, then observed three main requests, no compact call, and the original persisted boundary unchanged.
