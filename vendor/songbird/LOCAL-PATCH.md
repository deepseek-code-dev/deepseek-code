# Local patch to Songbird 0.6.1

The source is from the crates.io release, the ISC license from its repository.
Two changes proposed upstream make received Discord speech intelligible.

- https://github.com/serenity-rs/songbird/pull/322 keeps the payload bounds
  found while decrypting. Without it the decoder also reads the end-to-end
  encryption trailer, which distorts speech and causes `InvalidPacket`.
- https://github.com/serenity-rs/songbird/pull/323 holds the first frames of a
  speaker until their user is known, passes over padding-only packets and
  refills the playout buffer after a pause, so words keep their beginning.

The patch changes these four files.

- `src/driver/tasks/udp_rx/mod.rs`
- `src/driver/tasks/udp_rx/playout_buffer.rs`
- `src/driver/tasks/udp_rx/ssrc_state.rs`, with a local test that bytes around
  an Opus frame do not change what is heard
- `src/driver/tasks/ws.rs`

`Cargo.toml` omits the development dependencies, benches and examples. Run the
tests in a copy of the release with these four files.

Remove the workspace patch when a release contains both changes.
