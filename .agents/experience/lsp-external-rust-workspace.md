---
name: lsp-external-rust-workspace
description: LSP documentSymbol works for an absolute path outside the session, but rust-analyzer returns complete empty semantic results.
---

## Symptom

Opening a Rust file in a different repository lists methods but fails to resolve a known method call, even after rust-analyzer reports `quiescent:true`.

## Cause

The server indexed the session directory, not the document's crate. A syntax tree is enough for document symbols but not method resolution. A separate startup race allows the first response to precede the first server status. Eager cache priming on large projects can also exceed the settling budget.

## Fix

For an external Rust document with no explicit workspace override, advertise the nearest Cargo or rust-project manifest directory and include it in the pool key. Retain the session's process cwd and configuration scope. Wait for rust-analyzer's initial quiescence within the existing deadline and disable eager cache priming by default.

## Verification

Run `cargo test --locked -p deepseek-code-tool-lsp --lib`. For an installed analyzer, set `LSP_TEST_WORKSPACE` to a different repository, `LSP_TEST_FILE` to an absolute Rust file, and `LSP_TEST_LINE` and `LSP_TEST_CHARACTER` to a current 1-based method call position. Run `cargo test --locked -p deepseek-code-tool-lsp --lib installed_rust_analyzer_resolves_external_call -- --ignored --nocapture`. On Linux, querying `after_input` in `crates/runtime/src/tools/cua_repl.rs` resolved its definition, both reference locations and the hover signature. Recheck positions after concurrent edits.
