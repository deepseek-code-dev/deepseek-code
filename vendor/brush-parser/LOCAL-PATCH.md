# Local patch to brush-parser 0.5.0

The source and MIT license are from the crates.io release. The patch parses `select`
loops: `ForClauseCommand` has a `select` field, and `for_clause` in
`src/parser/peg.rs` accepts either keyword. `brush-core` runs them.

`Cargo.toml` omits the development dependencies, examples and benchmarks, and the
snapshot tests are not copied.
