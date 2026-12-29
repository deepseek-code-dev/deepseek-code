# Local patch to brush-parser 0.5.0

The source and MIT license are from the crates.io release. The patch parses `select`
loops: `ForClauseCommand` has a `select` field, and `for_clause` in
`src/parser/peg.rs` accepts either keyword. `brush-core` runs them.

`src/tokenizer.rs` tracks `case` patterns inside command substitutions so an
omitted opening parenthesis does not make the pattern close `$()` prematurely.
Regression coverage lives in `crates/runtime/src/tools/brush_shell.rs`.

`Cargo.toml` omits the development dependencies, examples and benchmarks, and the
snapshot tests are not copied.
