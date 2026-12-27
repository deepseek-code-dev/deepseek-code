---
name: lsp-rustup-missing-analyzer
description: Rust LSP closes stdout at startup when rustup only provides a shim, and the collapsed transcript hides the install command.
---

## Symptom

`findReferences` fails before indexing even though `rust-analyzer` is on PATH. The first line of the tool result describes a closed stream instead of the missing component, and the model can fall back to text search without attempting recovery.

## Cause

The rustup shim exits before the initialization reply if the active toolchain lacks the binary. The engine used to append its diagnostic after the transport error. LSP previews normally take only the first line, and compact grouping can hide the entire body.

## Fix

Classify the missing binary separately from missing dependencies. Show the cause and `Fix: dcl lsp install rust --yes` on separate rows and include the toolchain only when the error identifies a recognized official name. Preserve the multi-line preview in both layouts. Tell the model to install in the same workspace when permitted and retry the identical call once after success. Do not run an installer as a side effect of LSP or echo arbitrary stderr.

## Verification

`cargo test --locked -p deepseek-code-tool-lsp --lib -- rustup missing_rust_analyzer` covered toolchain filtering, PATH shadowing, and retry after replacing a failing launcher. `cargo test --locked -p deepseek-code-cli --bin dcl --test terminal_pty -- lsp_install_fix_stays_visible_in_both_collapsed_layouts missing_rust_analyzer_shows_fix_and_sends_retry_guidance_to_model` verified the collapsed layouts and the next model request in an 80-column Linux PTY. `target/debug/dcl lsp` also identified the missing component on the local stable toolchain.
