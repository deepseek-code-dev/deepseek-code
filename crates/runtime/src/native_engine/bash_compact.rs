//! Lossy model view of one complete Bash stream. Never used for the saved output.
use crate::performance::command_lines::build_progress::{kind, plain, records};
use regex::Regex;
use std::sync::LazyLock;

#[derive(Clone, Copy, PartialEq)]
enum Output {
    Search,
    Cargo,
    Node,
    Pytest,
    Maven,
    Gradle,
    Go,
    Docker,
}

fn command_kind(command: &str) -> Option<Output> {
    // Allow quoted search patterns (including alternation), not substitutions,
    // redirects, continuations, pipelines or lists of commands.
    static SIMPLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^(?:[^'"`$;&|<>#()\\\r\n]|'[^'\r\n]*'|"[^"`$\\\r\n]*")+$"#).unwrap()
    });
    let command = command.trim();
    if !SIMPLE.is_match(command) {
        return None;
    }
    let mut words = command.split_whitespace();
    let program = words.next()?.rsplit(['/', '\\']).next()?;
    let arg = words.next().unwrap_or_default();
    Some(match (program, arg) {
        ("rg" | "grep", _) | ("git", "grep") => Output::Search,
        ("cargo", "build" | "test" | "check" | "clippy" | "bench" | "nextest") => Output::Cargo,
        ("npm", "test" | "t" | "ci" | "install" | "i")
        | ("npx", "jest" | "vitest")
        | ("vitest" | "jest", _) => Output::Node,
        ("npm", "run" | "run-script")
            if matches!(
                words.next()?,
                "build" | "test" | "test:run" | "vitest" | "jest"
            ) =>
        {
            Output::Node
        }
        ("pytest" | "py.test", _) => Output::Pytest,
        ("python" | "python3", "-m") if words.next()? == "pytest" => Output::Pytest,
        ("mvn" | "mvnw", _) => Output::Maven,
        ("gradle" | "gradlew", _) => Output::Gradle,
        ("go", "test" | "build") => Output::Go,
        ("docker", "build" | "pull") => Output::Docker,
        ("docker", "buildx" | "compose") if words.next()? == "build" => Output::Docker,
        _ => return None,
    })
}

pub(super) fn compact(command: &str, stdout: &str, search: bool, tests: bool) -> Option<String> {
    if (!search && !tests) || stdout.is_empty() || stdout.contains('\0') {
        return None;
    }
    let Some(tool) = command_kind(command) else {
        return search.then(|| mixed_search(command, stdout)).flatten();
    };
    match tool {
        Output::Search if search => search_matches(stdout),
        Output::Search => None,
        tool if tests => build(tool, stdout),
        _ => None,
    }
}

// In compound scripts, fold only adjacent numbered matches with the same
// file-like prefix. Never treat the rest of the stream as search output.
fn mixed_search(command: &str, text: &str) -> Option<String> {
    static SEARCH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:^|[;&\n])\s*(?:rg|(?:git\s+)?grep)\s").unwrap());
    static ROW: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([\w./-]+\.\w+):[1-9][0-9]*:").unwrap());
    if !SEARCH.is_match(command) {
        return None;
    }
    let mut lines = text.split_inclusive('\n').peekable();
    let mut out = String::new();
    while let Some(line) = lines.next() {
        let Some(captures) = ROW.captures(line) else {
            out.push_str(line);
            continue;
        };
        let path = &captures[1];
        let prefix = &line[..path.len() + 1];
        let same = |s: &&str| s.starts_with(prefix) && ROW.is_match(s);
        if lines.clone().take(2).filter(same).count() != 2 {
            out.push_str(line);
            continue;
        }
        out.push_str(prefix);
        out.push('\n');
        out.push_str(&line[prefix.len()..]);
        while let Some(next) = lines.next_if(same) {
            out.push_str(&next[prefix.len()..]);
        }
    }
    (out.len() < text.len()).then_some(out)
}

fn search_matches(text: &str) -> Option<String> {
    // Require *every* row to have a file and positive line number. Don't
    // regroup non-adjacent files or interpret context, counts or headings.
    static MATCH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^((?:[A-Za-z]:[\\/])?[^:\r\n\x1b]+):([1-9][0-9]*:.*)$").unwrap()
    });
    let mut out = String::new();
    let mut previous = "";
    for line in text.lines() {
        let (_, [file, hit]) = MATCH.captures(line)?.extract();
        if previous != file {
            if file.trim().is_empty() || file.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            out.push_str(file);
            out.push_str(":\n");
            previous = file;
        }
        out.push_str(hit);
        out.push('\n');
    }
    (out.len() < text.len()).then_some(out)
}

// Whitelist routine rows instead of extracting just the first error and last
// summary: arbitrary intervening lines may be part of a diagnostic.
fn routine(tool: Output, raw: &str, line: &str) -> Option<&'static str> {
    static RUST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^test .+ \.\.\. ok$").unwrap());
    static NODE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:PASS\s+\S+\.(?:[cm]?[jt]sx?)(?: \([0-9.]+ s\))?|[✓✔] .+ \([0-9]+ tests?\) [0-9.]+m?s|ok [0-9]+ - .+)$").unwrap()
    });
    static PY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\S+\.py(?:::\S+\s+PASSED|\s+\.+)(?:\s+\[ *[0-9]+%\])?$").unwrap()
    });
    static GO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^--- PASS: \S+ \([0-9.]+s\)$").unwrap());
    static MAVEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:\[INFO\] )?Download(?:ing from|ed from) \S+: https?://\S+(?: \([^()]+/s\))?$",
        )
        .unwrap()
    });
    static GRADLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^> Task :[\w:.-]+(?: UP-TO-DATE| FROM-CACHE| NO-SOURCE)?$").unwrap()
    });
    static DOCKER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:#[0-9]+ (?:DONE [0-9.]+s|CACHED|(?:transferring (?:context|dockerfile): |sha256:[a-f0-9]+ )[0-9.]+[kMGT]?B(?: / [0-9.]+[kMGT]?B)?(?: [0-9.]+s)?(?: done)?)|[a-f0-9]{12}: (?:Pull complete|Download complete|Already exists|Waiting))$").unwrap()
    });
    static DIAGNOSTIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(?:errors?|failed|failure|panic|warnings?|warn|fatal|exception|timeout)\b",
        )
        .unwrap()
    });
    if DIAGNOSTIC.is_match(line) {
        return None;
    }
    match tool {
        Output::Cargo if RUST.is_match(line) => Some("passed"),
        Output::Node if NODE.is_match(line) => Some("passed"),
        Output::Pytest if PY.is_match(line) => Some("passed"),
        Output::Go if GO.is_match(line) => Some("passed"),
        Output::Maven if MAVEN.is_match(line) => Some("downloads"),
        Output::Gradle if GRADLE.is_match(line) => Some("tasks"),
        Output::Docker if DOCKER.is_match(line) => Some("layers"),
        Output::Cargo | Output::Node => match (tool, kind(raw)?) {
            (Output::Cargo, ("cargo", action)) | (Output::Node, ("npm", action)) => Some(action),
            (_, ("package manager", action)) => Some(action),
            _ => None,
        },
        _ => None,
    }
}

// Count evidence, not totals: e.g. Cargo emits one result per test binary
// including empty doc-test binaries, and Maven repeats totals per module.
fn test_count(tool: Output, line: &str) -> Option<usize> {
    let first = |s: &str| {
        s.split_whitespace()
            .next()?
            .trim_end_matches(',')
            .parse::<usize>()
            .ok()
    };
    match tool {
        Output::Cargo => {
            if let Some(s) = line.strip_prefix("running ") {
                return s.trim_end_matches('s').strip_suffix(" test")?.parse().ok();
            }
            let result = line.strip_prefix("test result: ok. ")?;
            let (passed, rest) = result.split_once(" passed; ")?;
            rest.starts_with("0 failed;")
                .then_some(passed.parse().ok()?)
        }
        Output::Maven => {
            let s = line.strip_prefix("[INFO] ").unwrap_or(line);
            if s == "No tests to run." {
                Some(0)
            } else {
                first(s.strip_prefix("Tests run: ")?)
            }
        }
        Output::Gradle
            if line.ends_with(" tests completed") || line.contains(" tests completed,") =>
        {
            first(line)
        }
        Output::Go
            if line.starts_with('?') && line.ends_with("[no test files]")
                || line == "testing: warning: no tests to run" =>
        {
            Some(0)
        }
        Output::Go if line.starts_with("ok\t") || line.starts_with("ok  ") => {
            Some(usize::from(!line.ends_with("[no tests to run]")))
        }
        Output::Go if line.starts_with("--- PASS:") || line.starts_with("--- FAIL:") => Some(1),
        Output::Pytest => {
            let s = line.trim_matches('=').trim();
            if s.starts_with("no tests ran") || s.starts_with("collected 0 items") {
                Some(0)
            } else if s.contains(" passed") || s.contains(" failed") {
                first(s)
            } else {
                None
            }
        }
        Output::Node
            if line.starts_with("No tests found") || line.starts_with("No test files found") =>
        {
            Some(0)
        }
        Output::Node => {
            if let Some(s) = line.strip_prefix("# tests ") {
                return first(s);
            }
            let s = line
                .strip_prefix("Tests:")
                .or_else(|| line.strip_prefix("Tests "))?
                .trim();
            if let Some(total) = s.strip_suffix(" total") {
                first(total.rsplit(',').next()?)
            } else {
                first(
                    s.rsplit_once('(')
                        .map_or(s, |(_, n)| n.trim_end_matches(')')),
                )
            }
        }
        _ => None,
    }
}

fn build(tool: Output, text: &str) -> Option<String> {
    let mut out = String::new();
    let mut counts = None;
    let mut rows = records(text)
        .map(|raw| {
            let cleaned = plain(raw);
            let line = cleaned.trim();
            if let Some(n) = test_count(tool, line) {
                counts = counts.max(Some(n));
            }
            (raw, routine(tool, raw, line))
        })
        .peekable();
    let mut offset = 0;
    while let Some((raw, label)) = rows.next() {
        let start = offset;
        offset += raw.len();
        let Some(label) = label else {
            out.push_str(raw);
            continue;
        };
        let mut count = 1;
        while let Some((next, _)) = rows.next_if(|(_, l)| *l == Some(label)) {
            offset += next.len();
            count += 1;
        }
        let original = &text[start..offset];
        if count > 1 {
            let marker = format!("[{count} {label} rows]\n");
            if marker.len() < original.len() {
                out.push_str(&marker);
                continue;
            }
        }
        out.push_str(original);
    }
    if counts == Some(0) {
        out.insert_str(0, "[warning: 0 tests ran]\n");
    }
    (out != text).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_preserves_order_columns_windows_paths_and_content() {
        let text = "src/库.rs:1:3:hit: x\nsrc/库.rs:2:hit\nC:\\src\\a.rs:42:hit\nsrc/库.rs:7:hit\n";
        for cmd in ["rg -n 'hit|x' src", "grep -rn hit src", "git grep -n hit"] {
            assert_eq!(
                compact(cmd, text, true, false).unwrap(),
                "src/库.rs:\n1:3:hit: x\n2:hit\nC:\\src\\a.rs:\n42:hit\nsrc/库.rs:\n7:hit\n"
            );
        }
        assert!(compact("rg hit", text, false, true).is_none());
        for extra in [
            "--\n",
            "rg: cannot open path",
            "src/a.rs-4-context",
            "10:2:x",
            "a:b:2:hit",
        ] {
            assert!(compact("rg hit", &format!("{text}{extra}"), true, true).is_none());
        }
    }

    #[test]
    fn mixed_search_keeps_other_commands_and_context_verbatim() {
        let raw = "before\na.rs:1:x\na.rs:2:y\na.rs:5:z\na.rs-6-context\nerror:7:other";
        assert_eq!(
            compact("pwd; rg -n x .; echo error", raw, true, true).unwrap(),
            "before\na.rs:\n1:x\n2:y\n5:z\na.rs-6-context\nerror:7:other"
        );
        assert!(compact("cat log; pwd", raw, true, true).is_none());
    }

    #[test]
    fn build_keeps_all_diagnostics_and_statistics() {
        for (cmd, row, footer) in [
            (
                "cargo test",
                "test module::one ... ok",
                "test result: FAILED. 2 passed; 2 failed; 1 ignored",
            ),
            (
                "npm ci",
                "npm http fetch GET 200 https://example.test/pkg",
                "npm http fetch GET 503 https://example.test/foo",
            ),
            (
                "npm run test:run",
                " ✓ app.test.ts (2 tests) 21ms",
                "Tests 2 failed | 4 passed (6)",
            ),
            (
                "npx jest",
                "PASS src/foo.test.js",
                "Tests: 2 failed, 2 passed, 4 total",
            ),
            (
                "python -m pytest",
                "a.py::test_x PASSED [ 20%]",
                "=== 2 failed, 2 passed in 1.1s ===",
            ),
            (
                "./mvnw test",
                "[INFO] Downloading from central: https://example.test/lib",
                "[INFO] Tests run: 4, Failures: 2, Errors: 0",
            ),
            (
                "./gradlew build",
                "> Task :app:compileJava UP-TO-DATE",
                "4 tests completed, 2 failed",
            ),
            (
                "go test -v ./...",
                "--- PASS: TestRead (0.02s)",
                "FAIL\texample.org/pkg\t0.2s",
            ),
            (
                "docker build .",
                "#3 DONE 0.5s",
                "#4 ERROR: failed to solve",
            ),
        ] {
            let failures =
                "FAILED first\n  at file:3\nexpected: 1\nactual: 2\nFAILED second\n  stack frame\n";
            let text = format!("{row}\n{row}\n{failures}{row}\n{row}\n{footer}");
            let result = compact(cmd, &text, false, true).unwrap_or_else(|| panic!("{cmd}"));
            assert!(
                result.contains(failures) && result.ends_with(footer) && !result.contains(row),
                "{cmd}: {result}"
            );
            assert!(compact(cmd, &text, true, false).is_none());
        }
    }

    #[test]
    fn warn_for_empty_run_not_empty_subsuites() {
        for (cmd, empty, nonempty) in [
            (
                "cargo test",
                "test result: ok. 0 passed; 0 failed; 0 ignored; 42 filtered out",
                "running 1 test",
            ),
            (
                "pytest",
                "=== no tests ran in 0.01s ===",
                "=== 2 passed in 0.1s ===",
            ),
            ("jest", "Tests: 0 total", "Tests: 1 passed, 1 total"),
            (
                "vitest run",
                "No test files found, exiting with code 0",
                "Tests 1 passed (1)",
            ),
            (
                "mvn test",
                "[INFO] Tests run: 0, Failures: 0",
                "[INFO] Tests run: 2, Failures: 0",
            ),
            ("gradle test", "0 tests completed", "2 tests completed"),
            (
                "go test ./...",
                "?\tpkg\t[no test files]",
                "ok  \tpkg2\t0.05s",
            ),
        ] {
            let result = compact(cmd, empty, false, true).unwrap_or_else(|| panic!("{cmd}"));
            assert!(result.contains("warning: 0 tests") && result.ends_with(empty));
            assert!(compact(cmd, &format!("{nonempty}\n{empty}"), false, true).is_none());
        }
    }

    #[test]
    fn progress_does_not_swallow_redraw_errors_or_compound_commands() {
        let text = "   Compiling thiserror v1.0.0\r   Compiling foo v1.1.0\rerror: invalid\n  |\n";
        assert_eq!(
            compact("cargo build", text, false, true).unwrap(),
            "[2 Compiling rows]\nerror: invalid\n  |\n"
        );
        for cmd in [
            "cargo build | cat",
            "cargo build && test -d foo",
            "cargo build;echo ok",
            "cargo build\ntrue",
            "cargo build $(echo x)",
            "cat file",
            "docker logs foo",
        ] {
            assert!(compact(cmd, text, true, true).is_none(), "{cmd}");
        }
    }
}
