---
name: replay-invocation-image-label
description: A restored OpenAI tool screenshot gains a message ID before its invocation label and breaks prefix equality.
---

## Symptom

The tool result and image bytes agree but the replayed image header starts with an extra message ID.

## Cause

The live loop uses the invocation ID. Typed sidecars are looked up by a durable occurrence that can also include its owning message ID, which the replay path copied into the visible caption.

## Fix

Keep occurrence and display checks for the lookup. Strip only a verified owner prefix from a qualified invocation when generating and recognizing the caption. Provider call IDs can be reused.

## Verification

Core `mcp_output::tests::qualified_tool_images_keep_the_live_invocation_label` compares restored content against the live encoder and checks a second restore. `restore_history_is_idempotent_for_openai_tool_images` also checks reused wire IDs.
