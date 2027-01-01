---
name: Separate SDP destination authorization from RTP sender pinning
description: A phone line registers but rejects a provider's separate media server with SIP 488 or ends an answered outbound call before audio.
---

## Symptom

Registration works and the SDP offers G.711, but a different media IP fails even before the first RTP packet. A generic media failure obscures which setting is missing.

## Cause

Checking the SDP connection address against only the connected SIP peer excludes providers with separate relay pools. Dropping the parse error also loses the reason in both call directions. Allowing packets from a whole pool instead would let another host learn the symmetric port or inject audio.

## Fix

Authorize the SDP IP per line against the SIP peer plus validated explicit `--media-network` entries. Check both narrow and covering prefixes against excluded ranges. Keep the exact negotiated IP check before any RTP sender learning, then pin port and SSRC. Preserve a static refusal reason for logs and sessions; return 488 for an offer, or ACK then BYE for a refused answer.

## Verification

Phone unit and loopback tests passed for split 127.0.0.1/127.0.0.2 signalling and media in a private fixture, wrong IP/port/SSRC and both refusal paths. An isolated CLI/daemon run rejected loopback CIDRs at add time and recorded the option in stderr and both transcripts. No provider call was made.
