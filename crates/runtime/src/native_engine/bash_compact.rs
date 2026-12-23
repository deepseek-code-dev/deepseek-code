//! Compact views of one complete Bash stream. Never used for the saved output.
use crate::performance::command_lines::build_progress::{kind, maven_shade, plain, records};
use regex::Regex;
use std::sync::LazyLock;

#[derive(Clone, Copy, PartialEq)]
enum Output {
    Search,
    Cargo,
    Node,
    Pytest,
    Maven,
    Startup,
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
    // Allow a Maven invocation after directory/JDK setup, but never infer the
    // tool from an arbitrary command list or from text inside a quoted string.
    static MAVEN_SETUP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"^(?:(?:cd[ \t]+|export[ \t]+(?:JAVA_HOME|PATH)=)"#,
            r#"(?:[\w./:$~+-]+|'[\w./:$~+ -]+'|"[\w./:$~+ -]+")"#,
            r#"[ \t]*&&[ \t]*)+((?:[\w./-]*/)?mvnw?(?:\.cmd)?(?:[ \t]+.*)?)$"#
        ))
        .unwrap()
    });
    let command = command.trim();
    let command = MAVEN_SETUP
        .captures(command)
        .and_then(|c| c.get(1))
        .map_or(command, |m| m.as_str());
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
        ("mvn" | "mvnw" | "mvn.cmd" | "mvnw.cmd", _) => Output::Maven,
        ("java", _) | ("docker", "logs") | ("kubectl", "logs") => Output::Startup,
        ("docker", "compose") if words.clone().next() == Some("logs") => Output::Startup,
        ("tail", _) if command.ends_with(".log") => Output::Startup,
        ("gradle" | "gradlew", _) => Output::Gradle,
        ("go", "test" | "build") => Output::Go,
        ("docker", "build" | "pull") => Output::Docker,
        ("docker", "buildx" | "compose") if words.next()? == "build" => Output::Docker,
        _ => return None,
    })
}

/// Share search formatting with terminal previews without folding build logs.
pub fn compact_search(command: &str, stdout: &str) -> Option<String> {
    compact(command, stdout, true, false)
}

/// Native Grep can mix numbered hits with context, batch headers and pagination.
pub fn compact_grep(content: &str) -> Option<String> {
    grouped_search(content, true, false)
}

pub(super) fn compact(command: &str, stdout: &str, search: bool, tests: bool) -> Option<String> {
    if (!search && !tests) || stdout.is_empty() || stdout.contains('\0') {
        return None;
    }
    let Some(tool) = command_kind(command) else {
        return search.then(|| mixed_search(command, stdout)).flatten();
    };
    match tool {
        Output::Search if search && has_context(command) => grouped_search(stdout, true, false),
        Output::Search if search => search_matches(stdout),
        Output::Search => None,
        tool if tests => build(tool, stdout),
        _ => None,
    }
}

// In compound scripts, fold only adjacent numbered matches with the same
// file-like prefix. Never treat the rest of the stream as search output.
fn has_context(command: &str) -> bool {
    static CONTEXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\s(?:-[a-zA-Z]*[ABC]\s*|--(?:after-context|before-context|context)(?:=|\s+))[0-9]+(?:\s|$|[;|&])").unwrap()
    });
    CONTEXT.is_match(command)
}

fn mixed_search(command: &str, text: &str) -> Option<String> {
    static SEARCH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:^|[;&\n])\s*(?:rg|(?:git\s+)?grep)\s").unwrap());
    if !SEARCH.is_match(command) {
        return None;
    }
    grouped_search(text, has_context(command), true)
}

fn grouped_search(text: &str, context: bool, mixed: bool) -> Option<String> {
    // Anchor on a match, not a hyphen: the path itself can contain `-123-`.
    static HIT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^((?:[A-Za-z]:[\\/])?[^:\r\n\x1b]+):[1-9][0-9]*:").unwrap());
    static FILE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:[A-Za-z]:[\\/])?[\w./\\ -]+\.\w+$").unwrap());
    static ROW: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(:[1-9][0-9]*:|-[1-9][0-9]*-)").unwrap());
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    let mut out = String::new();
    let mut pending = 0;
    let mut i = 0;
    while i < lines.len() {
        let hit = i;
        i += 1;
        let Some((_, [path])) = HIT.captures(lines[hit]).map(|c| c.extract()) else {
            continue;
        };
        if (mixed && !FILE.is_match(path))
            || path.trim().is_empty()
            || path.bytes().all(|b| b.is_ascii_digit())
        {
            continue;
        }
        let same = |line: &str| {
            line.strip_prefix(path)
                .is_some_and(|s| (context || s.starts_with(':')) && ROW.is_match(s))
        };
        let mut start = hit;
        while context && start > pending && same(lines[start - 1]) {
            start -= 1;
        }
        while i < lines.len() && same(lines[i]) {
            i += 1;
        }
        if i - start < if context { 2 } else { 3 } {
            continue;
        }
        out.extend(lines[pending..start].iter().copied());
        out.push_str(path);
        out.push_str(":\n");
        for line in &lines[start..i] {
            out.push_str(&line[path.len() + 1..]);
        }
        pending = i;
    }
    out.extend(lines[pending..].iter().copied());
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

// Only fold known framework initialization chatter. Keep application messages,
// profiles, bound addresses, readiness and shutdown evidence verbatim.
fn startup(line: &str) -> bool {
    static INIT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:\S+\s+\|\s+)?(?:\d{4}-\d\d-\d\d[T ]\S+\s+)?(?:\[INFO\]|INFO)\s+",
            r"(?:.*?\s+:\s+)?(?:Starting service \[Tomcat\]|Starting Servlet engine: \[Apache Tomcat/[^\]]+\]|",
            r"Initializing Spring embedded WebApplicationContext|Root WebApplicationContext: initialization completed in \d+ ms|",
            r"Bootstrapping Spring Data \S+ repositories in \w+ mode\.|Finished Spring Data repository scanning in \d+ ms\. Found \d+ \S+ repository interfaces?\.|",
            r"HikariPool-\d+ - Start(?:ing\.\.\.| completed\.))$"
        )).unwrap()
    });
    INIT.is_match(line)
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
    static MAVEN_PHASE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^\[INFO\](?: --- [\w.:-]+ \([\w.-]+\) @ [\w.-]+ ---|",
            r" Copying \d+ resources?(?: from \S+ to \S+)?| Nothing to compile - all classes are up to date\.?|",
            r" -{10,}| T E S T S)?$"
        )).unwrap()
    });
    static MAVEN_SUITE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^\[INFO\] (?:Running [\w.$]+|Tests run: [1-9]\d*, Failures: 0, Errors: 0, Skipped: 0",
            r"(?:,| --) Time elapsed: [\d.,]+ s(?:ec)? -{1,2} in [\w.$]+)$"
        ))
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
    // The exact passing Surefire record itself contains "Errors: 0".
    if tool == Output::Maven && MAVEN_SUITE.is_match(line) {
        return Some("Maven suite");
    }
    if DIAGNOSTIC.is_match(line) {
        return None;
    }
    match tool {
        Output::Cargo if RUST.is_match(line) => Some("passed"),
        Output::Node if NODE.is_match(line) => Some("passed"),
        Output::Pytest if PY.is_match(line) => Some("passed"),
        Output::Go if GO.is_match(line) => Some("passed"),
        Output::Maven if MAVEN.is_match(line) => Some("downloads"),
        Output::Maven if maven_shade(line) || MAVEN_PHASE.is_match(line) => Some("Maven phase"),
        Output::Startup | Output::Maven | Output::Gradle if startup(line) => Some("startup"),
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

// Surefire repeats class counts in a module footer. Never add them up. Only
// collapse suites immediately before a literal Results block with a count.
fn maven_results(rest: &str) -> bool {
    let mut lines = records(rest)
        .map(plain)
        .filter(|s| !matches!(s.trim(), "" | "[INFO]"));
    lines.next().is_some_and(|s| s.trim() == "[INFO] Results:")
        && lines
            .next()
            .is_some_and(|s| test_count(Output::Maven, s.trim()).is_some_and(|n| n > 0))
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
        if count > 1 && (label != "Maven suite" || maven_results(&text[offset..])) {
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
    fn context_groups_keep_markers_columns_and_unrelated_output() {
        let raw = "src/a-123-b.py-8-  before\nsrc/a-123-b.py:9:3:hit\nsrc/a-123-b.py-10-\n--\nC:\\src\\b.rs:1:hit\nC:\\src\\b.rs-2-  after\npython output";
        for cmd in [
            "rg hit src -A 6 | head -40; python -",
            "grep -nB2 hit src",
            "git grep --context=2 hit",
        ] {
            assert_eq!(compact_search(cmd, raw).unwrap(), "src/a-123-b.py:\n8-  before\n9:3:hit\n10-\n--\nC:\\src\\b.rs:\n1:hit\n2-  after\npython output");
        }
        assert!(compact_search("rg -C2 hit", "a.rs-1-before\na.rs-2-after").is_none());
        assert!(compact_search("python -A 6", raw).is_none());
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
    fn maven_preserves_module_totals_without_counting_suites_twice() {
        let suites = concat!(
            "[INFO] Running pkg.One\r\n",
            "[INFO] Tests run: 2, Failures: 0, Errors: 0, Skipped: 0 -- Time elapsed: 0.3 s -- in pkg.One\r\n",
            "[INFO] Running pkg.Two\r\n",
            "[INFO] Tests run: 3, Failures: 0, Errors: 0, Skipped: 0, Time elapsed: 0.02 s - in pkg.Two\r\n"
        );
        let footer = concat!(
            "[INFO] \r\n[INFO] Results:\r\n[INFO]\r\n",
            "[\x1b[32mINFO\x1b[m] Tests run: 5, Failures: 0, Errors: 0, Skipped: 0\r\n"
        );
        let raw = format!("{suites}{footer}{suites}{footer}[INFO] BUILD SUCCESS");
        let view = compact("./mvnw verify", &raw, false, true).unwrap();
        assert_eq!(
            view,
            format!(
                "[4 Maven suite rows]\n{footer}[4 Maven suite rows]\n{footer}[INFO] BUILD SUCCESS"
            )
        );
        assert!(compact("mvn test", suites, false, true).is_none());
        assert!(compact("mvn test", &raw, true, false).is_none());
    }

    #[test]
    fn maven_shade_after_jdk_setup_is_not_a_general_command_list() {
        let cmd = r#"cd /work/app && export JAVA_HOME=/opt/jdk-21 && export PATH="$JAVA_HOME/bin:$PATH" && mvn -o -pl api package"#;
        let row = "[\x1b[34mINFO\x1b[m] Including org.example:core:jar:1.2.3 in the shaded jar.\n";
        let raw = format!("{row}{row}[WARNING] overlapping classes\n[INFO] BUILD SUCCESS");
        assert_eq!(
            compact(cmd, &raw, false, true).unwrap(),
            "[2 Maven phase rows]\n[WARNING] overlapping classes\n[INFO] BUILD SUCCESS"
        );
        for mixed in [
            format!("{cmd} && echo ok"),
            format!("pwd && {cmd}"),
            format!("{cmd} | cat"),
        ] {
            assert!(compact(&mixed, &raw, true, true).is_none());
        }
    }

    #[test]
    fn maven_keeps_build_failure_and_root_cause() {
        let phases = "[INFO] --- resources:3.3.1:resources (default-resources) @ app ---\n[INFO] Copying 2 resources from src/main/resources to target/classes\n";
        let failure = concat!(
            "[WARNING] Invalid profile\n[ERROR] Tests run: 6, Failures: 1, Errors: 0, Skipped: 1\n",
            "[ERROR] AppTest.start:42 expected: <true> but was: <false>\n",
            "Caused by: java.net.BindException: Address already in use\n\tat app.Main.run(Main.java:21)\n",
            "[INFO] BUILD FAILURE\n[ERROR] Failed to execute goal surefire:test"
        );
        assert_eq!(
            compact("mvn test", &format!("{phases}{failure}"), false, true).unwrap(),
            format!("[2 Maven phase rows]\n{failure}")
        );
    }

    #[test]
    fn startup_preserves_readiness_addresses_and_late_failures() {
        let init = concat!(
            "2026-01-01T01:02:03Z  INFO 7 --- [main] o.a.c.core.StandardService : Starting service [Tomcat]\n",
            "2026-01-01T01:02:03Z  INFO 7 --- [main] o.a.c.core.StandardEngine : Starting Servlet engine: [Apache Tomcat/10.1]\n"
        );
        let details = concat!(
            "INFO Tomcat started on port 8080 (http)\nINFO Started App in 1.7 seconds\n",
            "INFO custom migration 3\nWARN db unavailable\nERROR Application run failed\n",
            "Caused by: connection refused\n"
        );
        let raw = format!("{init}{details}");
        for cmd in [
            "java -jar app.jar",
            "mvn spring-boot:run",
            "docker compose logs app",
            "tail -n 200 app.log",
        ] {
            assert_eq!(
                compact(cmd, &raw, false, true).unwrap(),
                format!("[2 startup rows]\n{details}")
            );
            assert!(compact(cmd, &raw, true, false).is_none());
        }
        for cmd in ["cat app.log", "java -jar app.jar | tee app.log"] {
            assert!(compact(cmd, &raw, true, true).is_none());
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
