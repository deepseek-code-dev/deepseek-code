---
name: lsp-rust-workspace-search-timeout
description: Rust findReferences repeatedly times out even though rust-analyzer reports quiescence within seconds.
---

## Symptom

Two cold `findReferences` calls on the public `BrowserCommand` enum in `crates/runtime/src/tools/mod.rs` hit the 30-second total deadline. File symbols and server discovery worked.

## Cause

On this workspace the first answer was empty during indexing. The analyzer reported quiescence in under four seconds, but its subsequent reference search took another 42 seconds. Timing out dropped the process, so a retry at the same deadline started cold again. This is distinct from indexing the wrong workspace or failing to start the analyzer.

## Fix

Allow 90 seconds by default for rust-analyzer references, implementations, incoming calls and workspace symbols. Keep one bounded deadline for startup, indexing and retries. The native tool and `dc-lsp --json` accept `timeout_secs` from 1 to 120, without allowing server launch options.

The search is slow because without cache priming it computes every crate's names on one thread; more `numThreads` does not help. A server started by one of these four operations therefore primes in parallel first. Cold `findReferences` fell from 46 s to 25 s here (peak RSS 5.2 to 6.6 GB) and from 11 s to 4 s in a smaller workspace (RSS unchanged). Other operations start without priming, so they stay fast and small. Priming for every start would make `goToDefinition` wait for it.

## Verification

The `deepseek-code-tool-lsp` library tests cover default selection, explicit bounds and retries. With `LSP_TEST_WORKSPACE` set to a different repository and `LSP_TEST_FILE` to the absolute file above, `installed_rust_analyzer_resolves_external_call --ignored` passed at `LSP_TEST_LINE=21 LSP_TEST_CHARACTER=12` on Debian with rust-analyzer 1.99.1. Recheck the enum position before replay. Run this memory-intensive search separately from compiling the runtime test binary. Set `LSP_TEST_OPERATIONS=findReferences` to time that one query on a cold server.
