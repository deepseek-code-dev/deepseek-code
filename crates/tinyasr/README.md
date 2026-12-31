# TinyASR — Rust inference library

Source: [dkaraush/tinyasr at c2e03f26442ab2e4b9e14c3919a85eede2f86d84](https://github.com/dkaraush/tinyasr/tree/c2e03f26442ab2e4b9e14c3919a85eede2f86d84).
The upstream [manifest](https://github.com/dkaraush/tinyasr/blob/c2e03f26442ab2e4b9e14c3919a85eede2f86d84/Cargo.toml) and [LICENSE](LICENSE) specify Apache-2.0. The license file is unchanged. This revision has no NOTICE file and its Rust sources carry no separate license declarations. The version number is upstream's; this is a local path dependency, not the similarly numbered crates.io release.

DeepSeek Code changes:

- Use a non-publishable Rust library manifest with the upstream `std` default. Omit the C API feature, static library target, packaging metadata and release profile.
- In `src/lib.rs` and `src/lid/mod.rs` remove the C API module declarations, the standalone `no_std` static library runtime declaration, and documentation examples. Omit the trailing test modules in `src/lid/mod.rs` and `src/tinypar.rs` that read external model files and silently skip checks when absent. Keep the inference implementation unchanged.
- Omit `src/ffi.rs`, `src/lid/ffi.rs`, `src/no_std_runtime.rs`, the unreferenced `src/lid/gemm.rs`, headers, bindings, demos, benchmarks and all model files. `context` and `tinypar` are referenced by the decoders; no paragraph model is installed.

The application adapter and pinned weight checks are in `../asr`. See [local ASR](../../docs/local-asr.md) for installation, tests and the separate Silero VAD model attribution.
