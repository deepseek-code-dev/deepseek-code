# Local patch to brush-core 0.6.0

The source and MIT license are from the crates.io release. The local patch adds
one `tokio::task::consume_budget().await` at the start of
`Command::execute_in_pipeline` in `src/interp.rs`.

The embedded shell runs inside the host process, because iOS cannot start child
processes, so a script can only be stopped by dropping its future. A loop such as
`while true; do :; done` runs builtins only and never returned to the runtime,
which made cancellation and timeouts ineffective. Every loop iteration and
function call passes through the patched function.

`Cargo.toml` omits the development dependencies, example and test targets and
lint settings, and examples and tests are not copied. Every other file uses the
crates.io 0.6.0 source. The tests are in `crates/core/src/tools/brush_shell.rs`
(`a_busy_script_*`).

Remove the workspace patch when the dependency yields by itself.
