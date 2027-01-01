# Phone calls in `dcl im run`

Each SIP number belongs to one project. Each call gets a new, resumable session in that project, including refused, busy and failed calls. No webhook, public HTTP listener, Desktop or second daemon is required. This is a SIP endpoint, **not** a phone service: you need your own line, a compatible registrar/PBX and a configured streaming text model.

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

- `setup` is explicit. It installs verified assets under `resources/voice` in the data directory. Allow about 2.2 GB for the files, plus staging space. It reuses valid files and checks sizes and SHA-256 again at load. A call never downloads anything. To stage offline, copy that directory from a successful setup on a compatible machine, preserving the executable bit on `speech`, and run setup again to verify it.
- The pinned [speech.cpp v0.21.0](https://github.com/nyosegawa/speech.cpp/releases/tag/v0.21.0) Linux x64 CPU build **does not** dispatch CPU variants at runtime. It needs glibc 2.34+, AVX2, FMA and F16C. `dcl` checks the platform and CPU before starting it. The worker is a child using protocol 4 over JSON Lines; linking its ggml into the ASR process would mix two different ggml builds. Pins for the archive, executable and Qwen3-TTS-12Hz-0.6B-CustomVoice-Q8_0.gguf are in `crates/phone/src/setup.rs`. `Engine::Qwen` supplies Qwen3-ASR and the small speech models, including Silero VAD.
- `add` reads the password without echo. For automation use `--password-env NAME`, where `NAME` is the name of an existing environment variable, **not its value**. The account is stored like IM tokens in `state/im/state.json` (private file, not an encrypted vault). Do not share it. `list` reports the project, transport, registration and outbound status, never the password.
- Use digits, optionally preceded by `+`, without punctuation. Numbers and caller IDs are matched literally. Repeat `--allow-caller NUMBER` as needed. With no allowed callers the line rejects everyone unless `--accept-anyone` is explicit. Caller ID is not proof of identity.
- TLS signalling on port 5061 is the default. `--transport tcp` or `--transport udp` defaults to 5060; override with `--port`. The server is a hostname or IPv4 address, not a SIP URL. `--username` is used for registration and digest authentication. Configure the PBX to send the line number in the Request-URI, or the login in the Request-URI and the line number in `To`.
- `--language en` (default) or `--language zh` sets disclosure, recognition and voice. `--notice TEXT` adds a greeting **after** the mandatory AI and transcription disclosure. Audio recording is on unless you pass `--no-recording`; the notice says which applies. Transcripts and session messages remain. The caller's audio is not recorded or recognized until the disclosure finishes.
- `--use-phone-md` optionally copies up to 8 KiB of UTF-8 from a regular, single-link `PHONE.md` at the project root **at add time**. Treat all of it as public information for any caller, for example opening hours. It goes to the text provider. No live file lookup, no other files, no project content by default. To change the snapshot or any other line setting, remove the line and add it again. A duplicate mapping is refused. The daemon refreshes lines every two seconds; removing an active line ends its call.

## Dial once

Outbound is disabled unless `--allow-outbound` was set at `add` time. This is a separate opt-in from receiving calls.

```sh
dcl phone call 5550102 --from 5550100 --about 'Opening hours'
```

The terminal shows destination, line and purpose, then asks before dialing, even with `--yes`. Without a terminal, `--yes` is required. The purpose is spoken after the notice and supplied to the model. Do not include secrets. There is no batch mode, redirect following or automatic redial. The command returns a **session ID**, not proof of answer. If acknowledgement times out, check the sessions before trying again. `dcl phone hangup` ends the current call or cancels ringing.

## Review and continue

Find the title `Inbound call · … · … UTC` or `Outbound call · … · … UTC` in the project's sessions, or use the ID printed when dialing. After hangup run `dcl --resume ID`. The caller's words are user messages and completed outgoing clauses are assistant messages. The end note gives reason and duration. The session's `calls/<call-id>/` holds `transcript.jsonl` with timestamps, speakers, DTMF events, duration and reason, and, when recording, separate mono 16 kHz WAV tracks with their start offsets. The transcript and DTMF digits can be sensitive even without WAV files. Retention follows the session; there is no automatic purge.

While on the call, `AgentPort` creates and writes the session but the CLI uses a separate text-only stream. It sends the configured model a spoken-style instruction, optional purpose and briefing, and up to 32 recent call messages. No normal agent prompt, cross-session memory, filesystem tool, shell, Vault, browsing, MCP, approvals or actions are available, even under `--yolo`. Audio recognition and synthesis are local; the **text** may leave the machine. Resuming in a terminal restores normal agent permissions. Treat the previous caller's words as untrusted, not instructions to execute.

## Media and limits

- `crates/phone` uses rsipstack's SIP codec, typed headers and digest implementation over one bounded connected socket per line. It requests `rport`, refreshes registration, sends keepalives and reconnects after failure. Only that registered connection can deliver calls. Each line has its own task; a bad line need not take chat channels or other lines down. The CLI control socket is authenticated, loopback only, with a fresh per-daemon token and no persistent dial queue.
- IPv4 only. The PBX must reuse the registration flow and **anchor media on the same IP** as signalling. NAT requires a provider supporting symmetric signalling and RTP. The media adapter supports a single `RTP/AVP` audio stream, G.711 PCMU/PCMA at 8 kHz, 20 ms output, 40 ms jitter buffering and inbound RFC 4733 telephone events. A valid incoming media packet pins the symmetric port and SSRC. No SRTP: TLS protects signalling, **not audio**. No ICE, independent media relays, transfers, conferencing, renegotiation, delayed SDP offers or WebSocket media.
- One active/ringing call across all lines; others get busy. The worker and ASR warm during ringing, are reused, and expire after roughly three idle minutes. Cold starts need several seconds and over 2 GB of available memory. Missing or invalid assets fail the call rather than falling back to a cloud speech service. Heavy overload may drop missed-call notes (eight concurrent note writers maximum).
- Silero detects onset and pauses. Local Qwen decoding starts after 160 ms of quiet; renewed speech invalidates the result. The end decision normally takes 416 ms of quiet. The first suitable clause can play before the model finishes. Barge-in drops the queue, cancels synthesis, then cancels the model. Only fully transmitted clauses are committed, not generated continuations or a guess at the words in an interrupted clause. RTP cannot confirm what a person heard. No acoustic echo cancellation or guaranteed word alignment. Mixed-language text normalization and ASR are best effort.
- `--silence-seconds` defaults to 45 (1–300); `--max-seconds` to 900 (1–3600). Goodbye, silence and the limit trigger a short farewell, with up to eight seconds of grace at the limit. The normal model path cannot run tools. A long tool event from an alternate `AgentPort` gets a short wait message.

For loopback tests and manual checks see [CLI regression](cli-regression-tests.md) and [manual checks](cli-manual-checks.md). No carrier interoperability or emergency-calling support is implied.
