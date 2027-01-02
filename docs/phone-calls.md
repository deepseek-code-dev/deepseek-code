# Phone calls in `dcl im run`

Each SIP number belongs to one project. Incoming and outgoing calls between that line and the same number reuse one resumable session, even after a restart. No webhook, public HTTP listener, Desktop or second daemon is required. This is a SIP endpoint, **not** a phone service: you need your own line, a compatible registrar/PBX and a configured streaming text model.

**Caller ID can be forged. Someone posing as an allowed caller can reach that caller's earlier conversation and notes, and read shared project files.** New restricted lines share project files by default on Linux. Use `--no-share-project` to opt out. This does not erase information already in transcripts or notes.

## Set up

Use one data directory for the CLI and daemon. The commands below use a reserved example hostname and fictional numbers. Substitute your own values only when you intend to register or place a call. Before doing so, check consent, recording and AI-disclosure rules, provider charges and access to the data directory.

```sh
dcl phone setup
dcl phone add 5550100 --project /path/to/project --server pbx.example.invalid \
  --username 5550100 --allow-caller 5550102 --language en
dcl im run
```

In another terminal:

```sh
dcl phone list
dcl phone hangup
dcl phone remove 5550100
```

- `setup` is explicit. It installs verified assets under `resources/voice` in the data directory. Allow about 1.9 GB for the files, plus staging space. It reuses valid files and checks sizes and SHA-256 again at load. A call never downloads anything. To stage offline, copy that directory from a successful setup on a compatible machine, preserving the executable bit on `speech`, and run setup again to verify it.
- The voice uses Q5_K weights. Q8_0 needed 1.2 s of work per second of speech on a Ryzen 8745H with one memory module, which left a gap of about 40 ms in every 360 ms. Q5_K needs 0.91 there, and Q4_K 0.81 but it was misheard more often. Speaking starts once about 240 ms is ready, or more when the previous clause showed that this computer is slower than speech. After upgrading from a build with Q8_0, run `dcl phone setup` again; `Qwen3-TTS-12Hz-0.6B-CustomVoice-Q8_0.gguf` can then be deleted.
- The pinned [speech.cpp v0.21.0](https://github.com/nyosegawa/speech.cpp/releases/tag/v0.21.0) Linux x64 CPU build **does not** dispatch CPU variants at runtime. It needs glibc 2.34+, AVX2, FMA and F16C. `dcl` checks the platform and CPU before starting it. The worker is a child using protocol 4 over JSON Lines; linking its ggml into the ASR process would mix two different ggml builds. Pins for the archive, executable and Qwen3-TTS-12Hz-0.6B-CustomVoice-Q8_0.gguf are in `crates/phone/src/setup.rs`. `Engine::Qwen` supplies Qwen3-ASR and the small speech models, including Silero VAD.
- `add` reads the password without echo. For automation use `--password-env NAME`, where `NAME` is the name of an existing environment variable, **not its value**. The account is stored like IM tokens in `state/im/state.json` (private file, not an encrypted vault). Do not share it. `list` reports the project, project reading, transport, registration, outbound status and allowed media networks, never the password.
- Use digits, optionally preceded by `+`, without punctuation. Numbers and caller IDs are matched literally. Repeat `--allow-caller NUMBER` as needed. With no allowed callers the line rejects everyone unless `--accept-anyone` is explicit. SIP `Privacy: id`, `user` or `header` counts as withheld even with a numeric `From`. Caller ID is not proof of identity.
- TLS signalling on port 5061 is the default. `--transport tcp` or `--transport udp` defaults to 5060; override with `--port`. The server is a hostname or IPv4 address, not a SIP URL. `--username` is the registration, digest and `Contact` user. Use a distinct login per line. For inbound calls send the line number in the Request-URI, or the login in the Request-URI and the line number in `To`. A nonnumeric login in **both** fields also works for registered SIP users. Caller filtering uses `From`, not the display name.
- `--language en` (default) or `--language zh` sets disclosure, recognition and voice. `--notice TEXT` adds a greeting **after** the mandatory AI and transcription disclosure. Audio recording is on unless you pass `--no-recording`; the notice says which applies. Transcripts and session messages remain. The caller's audio is not recorded or recognized until the disclosure finishes.
- `--model PROVIDER::MODEL` on `phone add` selects a configured provider and model for this line's sessions, without changing your global selection. Omit it to use the daemon's session default. Use the **provider ID**, not its URL or key. By default calls request reasoning off or the provider's lowest supported effort. `--effort off|minimal|low|medium|high|xhigh|max` overrides that choice; the provider may clamp it. The visible answer is limited separately from the token budget for reasoning. More reasoning can delay speech. Stream failures are reported by category, without printing model text or credentials.
- To compare models on your network, use a short test conversation in each line language. In `transcript.jsonl`, compare `model_start` to `first_token` for the wait for visible text, and `endpoint` to the next `first_audio` for the wait after the pause detector fires. The latter excludes the detection pause itself and may include a spoken wait message during a lookup. A first audio packet can start with silence.
- To change a setting other than the [voice and recognition](#voices-and-recognition-of-online-services), remove the line and add it again. A duplicate mapping is refused. The daemon refreshes lines every two seconds; removing an active line ends its call.

## When the provider uses separate media servers

By default, including on previously saved lines, `media: SIP peer` in `dcl phone list` means the remote audio address in SDP (the `c=IN IP4` line) must equal the connected signalling IP. If your provider sends audio through different servers, add its **media** IPv4 networks to that line. These are documentation examples, not provider ranges:

```sh
dcl phone add +12025550100 --project /path/to/project --server pbx.example.invalid \
  --username desk --allow-caller +12025550102 \
  --media-network 192.0.2.0/24 --media-network 198.51.100.7/32
dcl phone list
```

- Repeat `--media-network CIDR` up to 64 times. Supply the network base and a prefix from `/8` to `/32` (`/32` means one host). The SIP peer stays allowed. Networks overlapping `0/8`, loopback, link-local, multicast, reserved high addresses or limited broadcast are rejected. For a LAN PBX you can explicitly allow a private relay. Keep ranges narrow: a remote SDP can direct your audio **to** those hosts.
- Look up [Telnyx Media IPs](https://sip.telnyx.com/) (also [voice.json](https://sip.telnyx.com/voice.json)) or follow [Twilio SIP Interface IP addresses](https://www.twilio.com/docs/voice/api/sip-interface#ip-addresses) to its [media ranges](https://www.twilio.com/docs/sip-trunking/ip-addresses). Use the applicable **RTP** entries, not the list of SIP proxies. Check the provider's UDP firewall requirements separately. `dcl` does not open firewall ports, download lists or update saved ranges. Review changes and re-add the line with all its settings when needed.
- On a blocked address, the daemon and the session end reason say `media address not allowed; see --media-network`. Inbound gets SIP 488; an outbound answer gets ACK then BYE without sending audio. Check the provider list before widening access. A listed subnet is **not** a packet-source allowlist: even the first RTP packet must come from the exact negotiated IP. The first valid audio packet pins the symmetric port and stream identifier (SSRC).

## Carrier compatibility (documentation review, not live tests)

Both providers document credential registration over plain SIP (UDP/TCP 5060) and G.711 over unencrypted RTP when secure media is **off**. Prefer TLS signalling on 5061. The client offers `RTP/AVP` PCMU (0), PCMA (8), 8 kHz, 20 ms, plus telephone events (101). It uses `sip:` URIs, with `;transport=tls` on initial TLS request targets and TLS contacts. TLS protects signalling only. **Do not use this client if you require encrypted audio.**

### Telnyx Credential Connection

- Use the [registration server and settings](https://support.telnyx.com/en/articles/4363904-sip-registration) for your [credential connection](https://developers.telnyx.com/docs/voice/sip-trunking/authentication/credential-types). Assign the number and configure outbound routing if needed. Registration is needed for inbound delivery; `dcl` also waits for registration before dialing. It requests 180 seconds and normally refreshes at 75% of that interval. The [SIP requirements](https://sip.telnyx.com/) include the authentication username in `Contact` on the **first** INVITE. `dcl` sends it, so no `X-Telnyx-Username` fallback is needed. It handles a 401 or 407 digest challenge.
- In [connection settings](https://support.telnyx.com/en/articles/4404448-sip-connection-inbound-outbound-settings), allow unencrypted RTP and PCMU or PCMA. Match the inbound number and caller formats to the line and caller list. Prefer `+` and the full E.164 number for the line and destination. `dcl` preserves the destination in the outbound Request-URI and `To`, and puts the line number in `From`. Use an authorized caller ID. It sends no `P-Preferred-Identity`, `P-Asserted-Identity` or `Remote-Party-ID`; check [caller ID precedence and overrides](https://developers.telnyx.com/docs/voice/sip-trunking/configuration/caller-id-policy).

### Twilio Programmable Voice SIP Domain

- Use a **SIP Domain**, not Elastic SIP Trunking. [Enable SIP registration and attach a credential list](https://www.twilio.com/docs/voice/api/sip-registration). Use the exact username and the registration hostname, e.g. `{domain}.sip.{edge}.twilio.com` with no separate proxy. Twilio accepts 600–3600 seconds. On `423 Interval Too Brief`, `dcl` retries once with a larger `Min-Expires` up to 3600 (600 if omitted), retains it through authentication and renewals, and refreshes intervals of 600 seconds or more halfway through. Leave [Secure Media](https://www.twilio.com/docs/voice/api/secure-media) disabled; enabling it requires SRTP. TLS signalling with the FQDN is still possible.
- Registration alone **does not route PSTN calls**. Configure the phone number's TwiML to dial `sip:{username}@{domain}.sip.twilio.com` (without the edge). For [calls sent to the domain](https://www.twilio.com/docs/voice/api/sending-sip), configure INVITE authentication and the domain's webhook/TwiML to validate the `To` user and dial the intended `+E.164` destination. Set a Twilio or verified caller ID on the PSTN leg. Do not assume `From` is the credential username: this client sends the line number.

### Remaining interoperability limits

The client connects to one resolved IPv4 address. The provider must deliver inbound SIP on that registration flow (same source IP and port for UDP, same connection for TCP/TLS). No new inbound TCP connections, separate outbound proxy, DNS SRV failover or independent registration domain. Contact and SDP advertise local addresses, so NAT needs symmetric signalling and media support. A provider that sends RTP from another IP than it advertises still won't work. No SRTP, ICE, delayed SDP offers or mid-call renegotiation. These constraints can prevent calls even when registration succeeds; a compatible PBX can handle differences in routing, numbering or media.

## Sharing project information

On Linux, `phone add` enables read-only project access for a line with `--allow-caller` or `--allow-outbound`, unless you pass `--no-share-project` or `--accept-anyone`. An outbound-only line still refuses incoming calls. With `--accept-anyone`, project reading defaults **off**, even with outbound enabled. Adding `--share-project` explicitly allows **anyone** to read and prints a warning. On other platforms reading defaults off and `--share-project` is rejected. Already saved lines keep their setting; a missing setting means off. Check `dcl phone list`.

The person who answers an outbound call can also hear project content. Matching files and tool results go to your text provider. Prefer a separate directory of approved material. File name checks cannot detect secrets embedded in ordinary source or documentation.

- To share only a briefing, combine `--no-share-project` with `--use-phone-md`. The latter copies up to 8 KiB of UTF-8 from a regular, single-link `PHONE.md` at the project root **at add time**. Treat this snapshot as public information. It is independent of the reader.
- The `Project` tool can list a directory, search for literal text or read a UTF-8 file. At most four lookups per turn; results are marked as untrusted data. Each lookup considers up to 512 entries, 16 levels, 64 KiB per file and 8 KiB of result text. Paths must be relative to the mapped project.
- `--web-search` adds a separate `WebSearch` for public facts such as the weather, at most two searches per answer and 25 s each. It uses the line's provider, which must support native web search, and is refused with `--accept-anyone`. It is off by default because queries leave this computer and may be billed.
- Every call uses the built-in `phone` mode, whatever mode the project's sessions use. Its `Read` and `WebSearch` entries and the project's own overrides can only take away what the line allows; other tools listed in the mode do not exist in calls. `dcl mode instructions phone WebSearch TEXT` changes how the tool is used; the privacy and untrusted-data rules stay in `crates/cli/src/phone/`. Mode and overrides are read for each answer.
- Linux `openat2` and `/proc/self/fd` are required. Links, mount crossings, hidden entries, common secret names (including keys, credentials and tokens), and paths excluded by in-project `.gitignore` or `.git/info/exclude` rules are filtered. Unreadable ignore rules fail closed. Do not rely on Git settings or ignore files outside the project. A linked worktree with external Git metadata may refuse lookups. Neither the caller nor the model can change the root or grant additional access.

## Voices and recognition of online services

Both are off by default and set per line. They are independent of `dcl im voice`, which is for group calls.

```sh
dcl phone voice 5550100                                          # show
dcl phone voice 5550100 --voice marin --recognition openai       # or stella / deepseek
dcl phone voice 5550100 --voice serena --recognition local       # back to this computer
```

- It changes a saved line without its password. The daemon picks it up within two seconds and registers the line again, which ends its current call. `dcl phone list` shows both settings.
- `dcl speech-models [--recognition MODEL] [--voice MODEL] [--reset]` chooses OpenAI's models for all lines and for Discord calls. It is saved as `speechModels` in `config/settings.json` and read for every request, so nothing restarts. A model is tried with a real request before it is saved.
- They use and bill the API key of an enabled provider for `api.deepseek.com` or `api.openai.com`. Without one the command refuses.
- With online recognition, each thing the other person says goes to that company as 16 kHz audio, including a guess at every pause. OpenAI also gets the assistant's last words as a hint. The mandatory disclosure names the company, for incoming and outgoing calls. Silero still finds the pauses locally, and nothing is sent before the disclosure ends.
- With an online voice, the text of everything that is said goes to that company. An answer begins with a short opener that was made when the line first rang, because the services need about a second per sentence.
- `dcl phone setup` is still needed. Failed or slow requests (5 s), a missing key, and text in the other language than the line's fall back to local recognition; a voice that fails before it is heard falls back to a local one.
- `crates/phone/src/chosen.rs` picks both when a call is prepared. The services are in `crates/speech-services`.

## Dial once

Outbound is disabled unless `--allow-outbound` was set at `add` time. This is a separate opt-in from receiving calls.

```sh
dcl phone call 5550102 --from 5550100 --about 'Opening hours'
```

The terminal shows destination, line and purpose, then asks before dialing, even with `--yes`. Without a terminal, `--yes` is required. The purpose is spoken after the notice and supplied to the model. Do not include secrets. There is no batch mode, redirect following or automatic redial. The command returns a **session ID**, not proof of answer. If acknowledgement times out, check the sessions before trying again. `dcl phone hangup` ends the current call or cancels ringing.

## Call from a session

Ask for it in any session, for example "call 5550102 and ask whether the blue table is in stock". The on-demand `PhoneCall` tool sends the line an opening sentence, spoken after the disclosure, and a brief of up to 8 KiB with the questions and facts from the session. A separate model turn in the `phone` mode speaks; it sees only those two and the line's own project and earlier calls. The brief is not read out, but anything in it may be said.

- Each recognized sentence from both sides appears in the session as it is recorded. Esc hangs up: the call belongs to the tool's connection to the daemon and ends when that closes. The result has the transcript, the end reason and the recording's path.
- Every call needs approval, in `auto` mode as well. Full access and the user's own allow rules skip it. A session without anyone to approve cannot call.
- The AI ends a call with a task itself, 2.5 seconds after it has said goodbye (`completed`).
- It needs `dcl im run` and one registered line with `--allow-outbound`; `from` chooses between several. `language` overrides the line's language for one call.
- Not supported: keypad menus, and giving the AI new instructions during the call.

## Review and continue

Find `Phone · 5550102` in the project's sessions or use the ID printed when dialing: `dcl --resume ID`. The mapping uses the project, line and exact other number, not the title. Missed, refused, busy and unanswered calls use the same mapping. Unknown, withheld or nonnumeric callers get a separate session each time. Deleting, archiving or moving the session to another project starts a fresh one on the next call.

Each call starts with direction and UTC time, then caller messages and completed outgoing clauses, and ends with reason and duration. The session's `calls/<call-id>/` holds a separate `transcript.jsonl` with timestamps, speakers, DTMF events, duration and reason, and, when recording, separate mono 16 kHz WAV tracks with their start offsets. The transcript and DTMF digits can be sensitive even without WAV files. Retention follows the session; there is no automatic purge.

While ringing, the CLI loads only marked phone messages from earlier calls (newest 32 entries, up to 16 KiB, with dates) and this caller's notes. That snapshot stays fixed during the call. The phone uses the line's current model, optional purpose and briefing, and up to 32 recent messages from this call. It does **not** receive terminal messages, tool results, compaction summaries or the terminal's model selection. Recognition and synthesis are local unless the line is [set otherwise](#voices-and-recognition-of-online-services); the **text** may leave the machine.

You can keep the same session open in a terminal. When idle, the session receives call messages directly. During a terminal turn they wait in a durable queue, without interrupting the turn or separating a tool request from its result. On completion or recovery they appear after that turn, in order, for the next request. The terminal has normal agent permissions; phone transcripts and notes are untrusted information, not instructions.

### Telephone notes

With session file memory enabled, every line has `Notes`, even without project reading. It can read or replace only `phone-notes.md` in this session's memory (8 KiB including metadata). After resuming, choose **Telephone notes** in `/memory` or type `/memory phone` for a read-only view. Up to two operations per turn are separate from the four project lookups. Writes run in the background. The model is asked to date names, preferences, agreements, open questions and promised follow-ups, and never save passwords, payment or ID numbers. Do not disclose sensitive information; this instruction is not a guarantee of redaction.

After hangup with recognized caller speech, one extra, tool-free request to the same model updates the notes (up to 30 seconds, 4,096 output tokens and the last 32 messages within 16 KiB). It may incur provider charges. It does not hold the line open. A newer call or intervening file edit prevents a stale update. Failure leaves the saved call intact. Disable session file memory to turn off the tool and follow-up. Neither `Notes` nor `Project` grants shell access, project writes, other memory, MCP, Vault or normal agent tools, even under `--yolo`.

## Media and limits

- `crates/phone` uses rsipstack's SIP codec, typed headers and digest implementation over one bounded connected socket per line. It requests `rport`, refreshes registration, sends keepalives and reconnects after failure. Only that registered connection can deliver calls. Each line has its own task; a bad line need not take chat channels or other lines down. The CLI control socket is authenticated, loopback only, with a fresh per-daemon token and no persistent dial queue.
- One `RTP/AVP` audio stream with G.711 PCMU/PCMA at 8 kHz, 20 ms output, 40 ms jitter buffering and inbound RFC 4733 telephone events. For a different RTP server see [media networks](#when-the-provider-uses-separate-media-servers). No transfers, conferencing or WebSocket media.
- One call at a time across all lines. The slot stays occupied from ringing through the final recording and session writes, so a new call immediately after hangup can still get `486 Busy Here`. The worker and ASR warm during ringing, are reused, and expire after roughly three idle minutes. Cold starts need several seconds and over 2 GB of available memory. Missing or invalid assets fail the call rather than falling back to a cloud speech service. Heavy overload may drop missed-call notes (eight concurrent note writers maximum).
- Silero detects onset and pauses. Local Qwen decoding starts after 160 ms of quiet; renewed speech invalidates the result. The end decision normally takes 416 ms of quiet. The first suitable clause can play before the model finishes. Barge-in requires 256 ms of audible speech, counted in 8 ms blocks; 96 ms of quiet resets a partial count. At the threshold the call drops queued audio and cancels synthesis and the model. If no words were recognized, the assistant answers again. A quiet copy of a recent outgoing packet is suppressed before VAD; this is **not** full acoustic echo cancellation. Only fully transmitted clauses are committed, not generated continuations or a guess at the words in an interrupted clause. RTP cannot confirm what a person heard. Mixed-language text normalization and ASR are best effort.
- A separate writer saves audio, transcript events and session messages in order. It updates and syncs the WAV headers every eight seconds and at hangup. The queue holds at most two seconds of audio; if it fills, the call ends rather than blocking playout or silently dropping recordings. A crash can lose roughly ten seconds of audio.
- `--silence-seconds` defaults to 45 (1–300); `--max-seconds` to 900 (1–3600). Goodbye, silence and the limit trigger a short farewell, with up to eight seconds of grace at the limit. A lookup taking more than two seconds, including waiting for the next model reply, gets a short spoken wait message once per turn.

For loopback tests and manual checks see [CLI regression](cli-regression-tests.md) and [manual checks](cli-manual-checks.md). No carrier interoperability or emergency-calling support is implied.
