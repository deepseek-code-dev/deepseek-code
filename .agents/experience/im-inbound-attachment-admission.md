---
name: im-inbound-attachment-admission
description: IM attachment downloads need to follow the sender gate without letting a failed caption turn into a command or an approval.
---

## Symptom
Resolving a file in a platform callback would fetch it before the hub checks the sender and group mention. Delaying the download alone leaves another trap: when every download fails, an empty attachment list makes a caption such as `/help` look like an ordinary command.

## Cause
The list of local `Attachment` objects describes successful downloads, not whether the original message contained media. The router and pending-interaction handler need the latter fact even when no file survived.

## Fix
Carry only opaque remote references into `ImHub`. Check the message identity, allowlist and mention first. Remember the original media flag before resolving IDs or URLs and use that flag for both routing and approval handling. Report failures separately on the original target; retain the caption and successful siblings.

## Verification
`hub::inbound_tests::gate_precedes_metadata_and_download_and_failed_captions_are_not_commands` uses loopback Slack endpoints and a capturing agent. It checks zero requests for a blocked sender and a missing mention, no empty turn after an all-failed share, one literal `/help` prompt despite replay, and a partial success with a thread-specific error reply.
