---
name: CodeGraph expression index rejected by older SQLite
description: Distinguish an unsafe json_extract error under trusted_schema=OFF from a corrupt CodeGraph index.
---

## Symptom
A read-only query against CodeGraph 1.6.2 schema 11 reports a malformed `idx_edges_synthesis_site` and unsafe use of `json_extract()` before it can even read `schema_versions`.

## Cause
The index uses JSON functions in an expression and a partial-index predicate. With `trusted_schema=OFF`, the SQLite 3.40.1 build tested here rejects `json_extract` in that context. Its `pragma_function_list` entry lacks `SQLITE_INNOCUOUS`. Two local rusqlite builds with the same Cargo features linked different SQLite versions.

## Fix
Check `rusqlite::version()` or `SELECT sqlite_version()` on the actual reader. Use a compatible SQLite build (3.45.0 worked here), retaining read-only mode and `trusted_schema=OFF`. Do not rebuild the index or relax schema trust to work around this error.

## Verification
Against the same `.codegraph/codegraph.db`, a read-only rusqlite probe with `query_only=ON` and `trusted_schema=OFF` failed on SQLite 3.40.1. With 3.45.0 it read schema 11, queried FTS5, and found the same two distinct callers of `compose_customized` as `codegraph callers compose_customized --json`.
