//! Recognising shell commands that a dedicated tool would serve better.
use super::*;

/// Detects a **standalone** foreground `grep`/`egrep`/`fgrep`/`rg` command that
/// the built-in `Grep` tool can directly replace in a single call:
/// - Optional leading `cd ... &&` segments.
/// - No multi-command chaining (`;`, `&&`, `||`, multiple lines) or control flow.
/// - At most one optional trailing pipe stage whose command is `head` or `tail`.
/// - No unsupported flags (`-v`/`--invert-match`, `-f`/`--file`, `-L`/`--files-without-match`,
///   `-P`/`--perl-regexp`, `-z`/`--null-data`, `-q`/`--quiet`/`--silent`).
/// - At most one explicit target path (since `Grep` takes a single `path`).
pub(super) fn is_standalone_grep_command(command: &str) -> bool {
    struct ShellToken {
        text: String,
        has_unquoted_redir: bool,
    }

    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }

    // Parse top-level `&&`-chained units, each consisting of `|`-separated pipeline stages.
    let mut and_units: Vec<Vec<Vec<ShellToken>>> = Vec::new();
    let mut current_pipeline: Vec<Vec<ShellToken>> = Vec::new();
    let mut current_stage: Vec<ShellToken> = Vec::new();
    let mut current_word = String::new();
    let mut current_has_unquoted_redir = false;
    let mut in_word = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut after_first_newline: Option<&str> = None;

    let flush_word =
        |stage: &mut Vec<ShellToken>, word: &mut String, redir: &mut bool, in_w: &mut bool| {
            if *in_w {
                stage.push(ShellToken {
                    text: std::mem::take(word),
                    has_unquoted_redir: *redir,
                });
                *redir = false;
                *in_w = false;
            }
        };

    let mut chars = trimmed.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if escaped {
            current_word.push(ch);
            in_word = true;
            escaped = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current_word.push(ch);
            }
            continue;
        }
        if in_double {
            if ch == '\\' {
                if let Some(&(_, next)) = chars.peek() {
                    if matches!(next, '"' | '\\' | '$' | '`' | '\n') {
                        chars.next();
                        current_word.push(next);
                        continue;
                    }
                }
                current_word.push(ch);
            } else if ch == '"' {
                in_double = false;
            } else {
                current_word.push(ch);
            }
            continue;
        }

        match ch {
            '\\' => {
                escaped = true;
                in_word = true;
            }
            '\'' => {
                in_single = true;
                in_word = true;
            }
            '"' => {
                in_double = true;
                in_word = true;
            }
            '#' if !in_word => {
                for (next_idx, next_ch) in chars.by_ref() {
                    if next_ch == '\n' {
                        after_first_newline = Some(&trimmed[next_idx + 1..]);
                        break;
                    }
                }
                break;
            }
            '\n' => {
                after_first_newline = Some(&trimmed[idx + 1..]);
                break;
            }
            ';' | '(' | ')' | '{' | '}' => {
                return false;
            }
            '|' => {
                // Reject `||` logical OR.
                if chars.peek().is_some_and(|&(_, next)| next == '|') {
                    return false;
                }
                flush_word(
                    &mut current_stage,
                    &mut current_word,
                    &mut current_has_unquoted_redir,
                    &mut in_word,
                );
                if current_stage.is_empty() {
                    return false;
                }
                current_pipeline.push(std::mem::take(&mut current_stage));
            }
            '&' => {
                if chars.peek().is_some_and(|&(_, next)| next == '&') {
                    chars.next();
                    flush_word(
                        &mut current_stage,
                        &mut current_word,
                        &mut current_has_unquoted_redir,
                        &mut in_word,
                    );
                    if current_stage.is_empty() {
                        return false;
                    }
                    current_pipeline.push(std::mem::take(&mut current_stage));
                    and_units.push(std::mem::take(&mut current_pipeline));
                } else if current_word.ends_with('>') {
                    // Redirection like `2>&1` or `>&2`.
                    current_word.push(ch);
                    current_has_unquoted_redir = true;
                    in_word = true;
                } else {
                    return false;
                }
            }
            '>' | '<' => {
                current_word.push(ch);
                current_has_unquoted_redir = true;
                in_word = true;
            }
            c if c.is_whitespace() => {
                flush_word(
                    &mut current_stage,
                    &mut current_word,
                    &mut current_has_unquoted_redir,
                    &mut in_word,
                );
            }
            _ => {
                current_word.push(ch);
                in_word = true;
            }
        }
    }

    if in_single || in_double || escaped {
        return false;
    }

    flush_word(
        &mut current_stage,
        &mut current_word,
        &mut current_has_unquoted_redir,
        &mut in_word,
    );
    if !current_stage.is_empty() {
        current_pipeline.push(current_stage);
    } else if !current_pipeline.is_empty() {
        // Trailing `|` with nothing after it.
        return false;
    }
    if !current_pipeline.is_empty() {
        and_units.push(current_pipeline);
    }

    // Any non-empty, non-comment line after newline is another command.
    if let Some(rest) = after_first_newline {
        if rest.lines().any(|line| {
            let t = line.trim();
            !t.is_empty() && !t.starts_with('#')
        }) {
            return false;
        }
    }

    if and_units.is_empty() {
        return false;
    }

    // Strip any leading simple `cd ...` units; reject any other leading unit.
    let mut non_cd = and_units.iter().skip_while(|pipeline| {
        pipeline.len() == 1
            && pipeline[0]
                .iter()
                .find(|tok| !is_shell_env_assignment(&tok.text))
                .is_some_and(|tok| tok.text == "cd")
    });
    let Some(target_pipeline) = non_cd.next() else {
        return false;
    };
    // Must NOT be chained with any other commands after the grep pipeline.
    if non_cd.next().is_some() {
        return false;
    }

    // Allow at most one optional trailing pipe stage (`head` or `tail`).
    if target_pipeline.is_empty() || target_pipeline.len() > 2 {
        return false;
    }
    if let Some(pipe_stage) = target_pipeline.get(1) {
        if pipe_stage
            .iter()
            .any(|tok| tok.has_unquoted_redir && tok.text != "2>/dev/null" && tok.text != "2>&1")
        {
            return false;
        }
        let Some(pipe_cmd) = pipe_stage
            .iter()
            .find(|tok| {
                !is_shell_env_assignment(&tok.text)
                    && !matches!(tok.text.as_str(), "env" | "command")
            })
            .map(|tok| {
                let base = tok.text.rsplit(['/', '\\']).next().unwrap_or(&tok.text);
                let lower = base.to_ascii_lowercase();
                lower.strip_suffix(".exe").unwrap_or(&lower).to_owned()
            })
        else {
            return false;
        };
        if !matches!(pipe_cmd.as_str(), "head" | "tail") {
            return false;
        }
    }

    let grep_stage = &target_pipeline[0];
    let mut idx = 0;
    while idx < grep_stage.len() {
        let word = grep_stage[idx].text.as_str();
        if matches!(word, "env" | "command") || is_shell_env_assignment(word) {
            idx += 1;
            continue;
        }
        break;
    }
    let Some(cmd_tok) = grep_stage.get(idx) else {
        return false;
    };
    if cmd_tok.has_unquoted_redir {
        return false;
    }
    let cmd_base = cmd_tok
        .text
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&cmd_tok.text)
        .to_ascii_lowercase();
    let cmd_stem = cmd_base.strip_suffix(".exe").unwrap_or(&cmd_base);
    if !matches!(cmd_stem, "grep" | "egrep" | "fgrep" | "rg") {
        return false;
    }

    let mut after_double_dash = false;
    let mut expect_option_arg = false;
    let mut has_explicit_pattern = false;
    let mut positional_count = 0usize;
    let mut i = idx + 1;
    while i < grep_stage.len() {
        let tok = &grep_stage[i];
        let arg = tok.text.as_str();

        if tok.has_unquoted_redir {
            if arg == "2>/dev/null" || arg == "2>&1" {
                i += 1;
                continue;
            }
            if arg == "2>"
                && grep_stage
                    .get(i + 1)
                    .is_some_and(|next| next.text == "/dev/null")
            {
                i += 2;
                continue;
            }
            return false;
        }

        if expect_option_arg {
            expect_option_arg = false;
            i += 1;
            continue;
        }

        if after_double_dash {
            positional_count += 1;
            i += 1;
            continue;
        }

        if arg == "--" {
            after_double_dash = true;
            i += 1;
            continue;
        }

        if arg.starts_with("--") {
            let flag_name = arg.split_once('=').map_or(arg, |(name, _)| name);
            if matches!(
                flag_name,
                "--invert-match"
                    | "--file"
                    | "--files-without-match"
                    | "--perl-regexp"
                    | "--pcre2"
                    | "--null-data"
                    | "--quiet"
                    | "--silent"
            ) {
                return false;
            }
            if flag_name == "--regexp" {
                has_explicit_pattern = true;
                if !arg.contains('=') {
                    expect_option_arg = true;
                }
            } else if !arg.contains('=')
                && matches!(
                    flag_name,
                    "--include"
                        | "--exclude"
                        | "--exclude-dir"
                        | "--exclude-from"
                        | "--max-count"
                        | "--after-context"
                        | "--before-context"
                        | "--context"
                        | "--glob"
                        | "--iglob"
                        | "--type"
                        | "--type-not"
                        | "--color"
                        | "--colour"
                        | "--label"
                        | "--binary-files"
                        | "--directories"
                        | "--devices"
                        | "--max-depth"
                        | "--max-filesize"
                        | "--encoding"
                        | "--sort"
                        | "--sortr"
                )
            {
                expect_option_arg = true;
            }
            i += 1;
            continue;
        }

        if arg.starts_with('-') && arg.len() > 1 {
            let mut chars = arg[1..].chars().peekable();
            while let Some(ch) = chars.next() {
                if matches!(ch, 'v' | 'f' | 'L' | 'P' | 'z' | 'q') {
                    return false;
                }
                if matches!(
                    ch,
                    'e' | 'm' | 'A' | 'B' | 'C' | 'd' | 'D' | 'g' | 't' | 'T' | 'M' | 'j'
                ) {
                    if ch == 'e' {
                        has_explicit_pattern = true;
                    }
                    if chars.peek().is_none() {
                        expect_option_arg = true;
                    }
                    // Remaining characters in this short-option cluster are the option's value.
                    break;
                }
            }
            i += 1;
            continue;
        }

        positional_count += 1;
        i += 1;
    }

    if expect_option_arg {
        return false;
    }

    if has_explicit_pattern {
        positional_count <= 1
    } else {
        (1..=2).contains(&positional_count)
    }
}

fn command_has_powershell_wrapper(command: &str) -> bool {
    for segment in split_shell_segments(command) {
        let mut iter = segment.iter().peekable();
        while let Some(word) = iter.peek() {
            if is_shell_env_assignment(word)
                || matches!(
                    word.as_str(),
                    "then" | "do" | "else" | "elif" | "!" | "command" | "env"
                )
            {
                iter.next();
            } else {
                break;
            }
        }
        let Some(cmd) = iter.next() else {
            continue;
        };
        let base = cmd
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(cmd.as_str())
            .to_ascii_lowercase();
        if !matches!(
            base.as_str(),
            "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe"
        ) {
            continue;
        }
        if iter.any(|arg| {
            matches!(
                arg.to_ascii_lowercase().as_str(),
                "-command" | "-c" | "-encodedcommand" | "-enc" | "-ec" | "/command" | "/c"
            )
        }) {
            return true;
        }
    }
    false
}

pub(super) fn has_wrapped_powershell_command(input: &Value, command: &str) -> bool {
    if let Some(shell) = input.get("shell").and_then(Value::as_str) {
        let lower = shell.trim().to_ascii_lowercase();
        if !lower.is_empty() && !matches!(lower.as_str(), "bash" | "sh") {
            return false;
        }
    }
    command_has_powershell_wrapper(command)
}

pub(super) fn has_nested_powershell_command(input: &Value, command: &str) -> bool {
    let Some(shell) = input.get("shell").and_then(Value::as_str) else {
        return false;
    };
    let lower = shell.trim().to_ascii_lowercase();
    if !matches!(lower.as_str(), "powershell" | "pwsh") {
        return false;
    }
    command_has_powershell_wrapper(command)
}

/// Detects a foreground `mysql`, `psql` or `sqlite3` CLI call in `Bash` with 0 or 1 top-level
/// pipe (e.g. `mysql ... 2>&1 | grep -v Warning`). Multi-pipe commands (`>= 2` pipes) return `None`.
pub(super) fn detect_standalone_db_cli_tool(command: &str) -> Option<&'static str> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Split on top-level single `|` (ignoring `||`, quotes, and comments).
    let mut pipe_stages: Vec<&str> = Vec::new();
    let mut stage_start = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'\\' => escaped = true,
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b'\n' => {
                // Multi-line scripts are not standalone DB CLI calls.
                if trimmed[i + 1..].lines().any(|l| {
                    let t = l.trim();
                    !t.is_empty() && !t.starts_with('#')
                }) {
                    return None;
                }
                break;
            }
            b'|' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'|' {
                    // `||` chaining disqualifies standalone DB CLI.
                    return None;
                }
                pipe_stages.push(&trimmed[stage_start..i]);
                stage_start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    pipe_stages.push(&trimmed[stage_start..]);
    // Allow 0 or 1 pipe; skip multi-pipe (`>= 2` pipes).
    if pipe_stages.len() > 2 {
        return None;
    }

    let first_stage = pipe_stages[0].trim();
    // Parse `first_stage` into `;`/`&&` segments while treating `2>&1` / `>&2` redirections as ordinary words.
    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut current_seg: Vec<String> = Vec::new();
    let mut current_word = String::new();
    let mut in_word = false;
    let mut s_single = false;
    let mut s_double = false;
    let mut s_escaped = false;
    let mut chars = first_stage.chars().peekable();
    while let Some(ch) = chars.next() {
        if s_escaped {
            current_word.push(ch);
            in_word = true;
            s_escaped = false;
            continue;
        }
        if s_single {
            if ch == '\'' {
                s_single = false;
            } else {
                current_word.push(ch);
            }
            continue;
        }
        if s_double {
            if ch == '\\' {
                s_escaped = true;
            } else if ch == '"' {
                s_double = false;
            } else {
                current_word.push(ch);
            }
            continue;
        }
        match ch {
            '\\' => {
                s_escaped = true;
                in_word = true;
            }
            '\'' => {
                s_single = true;
                in_word = true;
            }
            '"' => {
                s_double = true;
                in_word = true;
            }
            ';' => {
                if in_word {
                    current_seg.push(std::mem::take(&mut current_word));
                    in_word = false;
                }
                if !current_seg.is_empty() {
                    segments.push(std::mem::take(&mut current_seg));
                }
            }
            '&' => {
                if chars.peek().is_some_and(|&next| next == '&') {
                    chars.next();
                    if in_word {
                        current_seg.push(std::mem::take(&mut current_word));
                        in_word = false;
                    }
                    if !current_seg.is_empty() {
                        segments.push(std::mem::take(&mut current_seg));
                    }
                } else if current_word.ends_with('>') || chars.peek().is_some_and(|&next| next == '>') {
                    current_word.push(ch);
                    in_word = true;
                } else {
                    return None;
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    current_seg.push(std::mem::take(&mut current_word));
                    in_word = false;
                }
            }
            _ => {
                current_word.push(ch);
                in_word = true;
            }
        }
    }
    if in_word {
        current_seg.push(current_word);
    }
    if !current_seg.is_empty() {
        segments.push(current_seg);
    }

    let mut non_cd = segments.iter().skip_while(|seg| {
        seg.iter()
            .find(|word| !is_shell_env_assignment(word))
            .is_some_and(|cmd| cmd == "cd")
    });
    let db_seg = non_cd.next()?;
    if non_cd.next().is_some() {
        return None;
    }
    let mut iter = db_seg.iter().peekable();
    while let Some(word) = iter.peek() {
        if is_shell_env_assignment(word)
            || matches!(word.as_str(), "env" | "command" | "exec")
        {
            iter.next();
        } else {
            break;
        }
    }
    let cmd = iter.next()?;
    let base = cmd
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(cmd.as_str())
        .to_ascii_lowercase();
    let stem = base.strip_suffix(".exe").unwrap_or(base.as_str());
    match stem {
        "mysql" => Some("MySQL"),
        "psql" => Some("Postgres"),
        "sqlite3" | "sqlite" => Some("SQLite"),
        _ => None,
    }
}

/// For coaching only: look at command positions, not quoted text or comments.
/// Unlike database coaching, a remote command in a compound script also counts.
pub(super) fn has_ssh_command(command: &str) -> bool {
    command.contains("ssh") && split_shell_segments(command).iter().any(|words| {
        let mut args = words.iter().skip_while(|word| {
            is_shell_env_assignment(word)
                || matches!(word.as_str(), "env" | "command" | "exec" | "then" | "do")
        });
        args.next().is_some_and(|cmd| {
            matches!(cmd.rsplit(['/', '\\']).next(), Some("ssh" | "ssh.exe"))
        }) && ssh_runs_a_command(args)
    })
}

/// Whether `ssh` arguments name a host and a command. Tunnels, terminals and
/// other special uses have no equivalent in the `SSH` tool.
fn ssh_runs_a_command<'a>(mut args: impl Iterator<Item = &'a String>) -> bool {
    while let Some(arg) = args.next() {
        let Some(option) = arg.strip_prefix('-') else {
            return args.next().is_some();
        };
        let Some(first) = option.chars().next() else {
            return false;
        };
        if option.contains(['N', 'f', 't', 'W', 'G', 'V']) && !matches!(first, 'o' | 'i' | 'l' | 'F' | 'J' | 'p')
            || matches!(first, 'L' | 'R' | 'D')
        {
            return false;
        }
        let takes_value = matches!(first, 'b' | 'c' | 'E' | 'e' | 'F' | 'I' | 'i' | 'J' | 'l' | 'm' | 'O' | 'o' | 'p' | 'Q' | 'S' | 'w');
        if takes_value && option.len() == 1 {
            args.next();
        }
    }
    false
}

fn is_shell_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn is_sleep_duration_arg(arg: &str) -> bool {
    let trimmed = arg.trim();
    if trimmed.is_empty() {
        return false;
    }
    let numeric = trimmed
        .strip_suffix(['s', 'm', 'h', 'd', 'S', 'M', 'H', 'D'])
        .unwrap_or(trimmed);
    if numeric.is_empty() {
        return false;
    }
    let mut seen_digit = false;
    let mut seen_dot = false;
    for ch in numeric.chars() {
        if ch.is_ascii_digit() {
            seen_digit = true;
        } else if ch == '.' && !seen_dot {
            seen_dot = true;
        } else {
            return false;
        }
    }
    seen_digit
}

/// Resolve a single explore in the shell's reported working directory. Avoid
/// guessing when a later cd or a second explore makes attribution ambiguous.
pub(super) fn codegraph_explore_project(
    command: &str,
    cwd: &std::path::Path,
) -> Option<std::path::PathBuf> {
    let mut project = None;
    for words in split_shell_segments(command) {
        if project.is_some()
            && words
                .first()
                .is_some_and(|w| matches!(w.as_str(), "cd" | "pushd" | "popd"))
        {
            return None;
        }
        if !matches!(words.as_slice(), [exe, sub, ..] if exe == "codegraph" && sub == "explore") {
            continue;
        }
        if project.is_some() {
            return None;
        }
        let mut args = words[2..].iter();
        let mut path = cwd.to_owned();
        while let Some(arg) = args.next() {
            if matches!(arg.as_str(), "--path" | "-p") {
                path = cwd.join(args.next()?);
            } else if let Some(value) = arg.strip_prefix("--path=") {
                path = cwd.join(value);
            }
        }
        project = Some(path);
    }
    project
}

pub(super) fn split_shell_segments(command: &str) -> Vec<Vec<String>> {
    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut current_segment: Vec<String> = Vec::new();
    let mut current_word = String::new();
    let mut in_word = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        if escaped {
            current_word.push(ch);
            in_word = true;
            escaped = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current_word.push(ch);
            }
            continue;
        }
        if in_double {
            if ch == '\\' {
                if let Some(&next) = chars.peek() {
                    if matches!(next, '"' | '\\' | '$' | '`' | '\n') {
                        chars.next();
                        current_word.push(next);
                        continue;
                    }
                }
                current_word.push(ch);
            } else if ch == '"' {
                in_double = false;
            } else {
                current_word.push(ch);
            }
            continue;
        }

        match ch {
            '\\' => {
                escaped = true;
                in_word = true;
            }
            '\'' => {
                in_single = true;
                in_word = true;
            }
            '"' => {
                in_double = true;
                in_word = true;
            }
            '#' if !in_word => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        if !current_segment.is_empty() {
                            segments.push(std::mem::take(&mut current_segment));
                        }
                        break;
                    }
                }
            }
            ';' | '\n' | '|' | '&' | '(' | ')' | '{' | '}' => {
                if in_word {
                    current_segment.push(std::mem::take(&mut current_word));
                    in_word = false;
                }
                if !current_segment.is_empty() {
                    segments.push(std::mem::take(&mut current_segment));
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    current_segment.push(std::mem::take(&mut current_word));
                    in_word = false;
                }
            }
            _ => {
                current_word.push(ch);
                in_word = true;
            }
        }
    }
    if in_word {
        current_segment.push(current_word);
    }
    if !current_segment.is_empty() {
        segments.push(current_segment);
    }
    segments
}

/// Detects foreground `sleep` invocations (with a numeric/duration argument or
/// inside a `for`/`while`/`until` wait loop) while ignoring quoted strings,
/// comments, arguments to other commands (`echo sleep 5`, `grep sleep`), and
/// unrelated identifiers (`asleep`, `sleeper`).
pub(super) fn has_foreground_sleep_command(command: &str) -> bool {
    let mut loop_depth = 0usize;
    let segments = split_shell_segments(command);
    let mut pause = None;
    for (index, segment) in segments.iter().enumerate() {
        let mut idx = 0;
        while idx < segment.len() {
            let word = segment[idx].as_str();
            if matches!(word, "for" | "while" | "until") {
                loop_depth += 1;
                break;
            }
            if word == "done" {
                loop_depth = loop_depth.saturating_sub(1);
                break;
            }
            if matches!(
                word,
                "do" | "then"
                    | "else"
                    | "elif"
                    | "!"
                    | "time"
                    | "command"
                    | "builtin"
                    | "exec"
                    | "env"
            ) || is_shell_env_assignment(word)
            {
                idx += 1;
                continue;
            }
            if word == "sleep" || word.ends_with("/sleep") {
                let args = &segment[idx + 1..];
                if args.iter().any(|arg| is_sleep_duration_arg(arg))
                    || (loop_depth > 0 && !args.is_empty())
                {
                    if loop_depth > 0 || pause.replace(index).is_some() {
                        return true;
                    }
                }
            }
            break;
        }
    }
    let Some(index) = pause else { return false };
    // One interval between reads of the same CPU counter measures a delta.
    !segments[..index].iter().flatten().any(|word| {
        word.starts_with("/proc/")
            && word.ends_with("/stat")
            && segments[index + 1..]
                .iter()
                .flatten()
                .any(|next| next == word)
    })
}

fn is_python_executable(word: &str) -> bool {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
    let lower = base.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    stem == "python"
        || stem == "py"
        || stem.strip_prefix("python").is_some_and(|rest| {
            !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit() || c == '.')
        })
}

fn parse_heredoc_delimiter(raw: &str) -> Option<(String, bool)> {
    let rest = raw.strip_prefix("<<")?;
    if rest.starts_with('<') {
        return None;
    }
    let (strip_tabs, rest) = match rest.strip_prefix('-') {
        Some(stripped) => (true, stripped),
        None => (false, rest),
    };
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    let unquoted = rest
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .or_else(|| rest.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
        .unwrap_or(rest)
        .replace('\\', "");
    (!unquoted.is_empty()).then_some((unquoted, strip_tabs))
}

/// Detects a **standalone** foreground inline Python invocation (`python`/`python3`/`py`
/// with `-c` or a heredoc `<<`), optionally preceded by `cd ... &&`, with NO top-level
/// pipe `|` and NOT chained with other non-`cd` shell commands.
pub(super) fn is_standalone_inline_python_command(command: &str) -> bool {
    standalone_inline_command(command, InlineInterpreter::Python)
}

pub(super) fn is_standalone_inline_node_command(command: &str) -> bool {
    // Most Bash calls need no second pass through the shell scanner.
    (command.contains("node") || (cfg!(windows) && command.to_ascii_lowercase().contains("node")))
        && standalone_inline_command(command, InlineInterpreter::Node)
}

enum InlineInterpreter {
    Python,
    Node,
}

fn node_arguments(mut words: &[String]) -> Option<&[String]> {
    while words.first().is_some_and(|s| is_shell_env_assignment(s)) {
        words = &words[1..];
    }
    if matches!(words.first().map(String::as_str), Some("command" | "exec")) {
        words = &words[1..];
    }
    if words.first().is_some_and(|s| s == "env") {
        words = &words[1..];
        while words.first().is_some_and(|s| is_shell_env_assignment(s)) {
            words = &words[1..];
        }
    }
    let (executable, args) = words.split_first()?;
    let base = executable.rsplit(std::path::is_separator).next()?;
    let is_node = if cfg!(windows) {
        base.eq_ignore_ascii_case("node") || base.eq_ignore_ascii_case("node.exe")
    } else {
        matches!(base, "node" | "node.exe")
    };
    is_node.then_some(args)
}

/// The shell expands unquoted heredocs even inside JavaScript string literals.
/// Accept only one literal body, never another redirect or trailing command.
fn node_heredoc(source: &str) -> bool {
    let Some((header, body)) = source.split_once('\n') else {
        return false;
    };
    let header = header.trim_end_matches('\r');
    let Some((delimiter, strip_tabs)) = parse_heredoc_delimiter(header) else {
        return false;
    };
    if !delimiter
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return false;
    }
    let quoted = header.contains(['\'', '"', '\\']);
    let mut nonempty = false;
    let mut lines = body.lines();
    while let Some(line) = lines.next() {
        let line = if strip_tabs {
            line.trim_start_matches('\t')
        } else {
            line
        };
        if line == delimiter {
            return nonempty
                && lines.all(|s| s.trim().is_empty() || s.trim_start().starts_with('#'));
        }
        if !quoted && (line.contains(['$', '`']) || line.ends_with('\\')) {
            return false;
        }
        nonempty |= !line.trim().is_empty();
    }
    false
}

fn standalone_inline_command(command: &str, interpreter: InlineInterpreter) -> bool {
    let node = matches!(interpreter, InlineInterpreter::Node);
    // Trailing spaces on the closing delimiter make a Node heredoc incomplete.
    let trimmed = if node {
        command.trim_start()
    } else {
        command.trim()
    };
    if trimmed.is_empty() {
        return false;
    }

    // Parse the first top-level command line (respecting quotes/escapes) and track
    // whether there is any top-level pipe/chaining or a heredoc body after the first newline.
    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut current_segment: Vec<String> = Vec::new();
    let mut current_word = String::new();
    let mut in_word = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut heredoc: Option<(String, bool)> = None;
    let mut expect_heredoc_delim: Option<bool> = None;
    let mut after_first_newline: Option<&str> = None;

    let mut chars = trimmed.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if escaped {
            current_word.push(ch);
            in_word = true;
            escaped = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current_word.push(ch);
            }
            continue;
        }
        if in_double {
            if ch == '\\' {
                if let Some(&(_, next)) = chars.peek() {
                    if matches!(next, '"' | '\\' | '$' | '`' | '\n') {
                        chars.next();
                        current_word.push(next);
                        continue;
                    }
                }
                current_word.push(ch);
            } else if ch == '"' {
                in_double = false;
            } else if node && matches!(ch, '$' | '`') {
                return false;
            } else {
                current_word.push(ch);
            }
            continue;
        }

        match ch {
            '$' | '`' | ';' | '>' | '(' | ')' | '*' | '?' | '[' | '{' | '~' if node => {
                return false;
            }
            '<' if node => {
                if in_word {
                    current_segment.push(current_word);
                }
                return node_arguments(&current_segment).is_some_and(|args| {
                    (args.is_empty() || args == ["-"]) && node_heredoc(&trimmed[idx..])
                });
            }
            '\\' => {
                escaped = true;
                in_word = true;
            }
            '\'' => {
                in_single = true;
                in_word = true;
            }
            '"' => {
                in_double = true;
                in_word = true;
            }
            '#' if !in_word => {
                for (next_idx, next_ch) in chars.by_ref() {
                    if next_ch == '\n' {
                        after_first_newline = Some(&trimmed[next_idx + 1..]);
                        break;
                    }
                }
                break;
            }
            '\n' => {
                after_first_newline = Some(&trimmed[idx + 1..]);
                break;
            }
            '|' => {
                // Any top-level pipe `|` or `||` disqualifies standalone inline python.
                return false;
            }
            ';' => {
                if in_word {
                    let word = std::mem::take(&mut current_word);
                    if let Some(strip_tabs) = expect_heredoc_delim.take() {
                        heredoc = Some((word.clone(), strip_tabs));
                    }
                    current_segment.push(word);
                    in_word = false;
                }
                if !current_segment.is_empty() {
                    segments.push(std::mem::take(&mut current_segment));
                }
            }
            '&' => {
                if chars.peek().is_some_and(|&(_, next)| next == '&') {
                    chars.next();
                    if in_word {
                        let word = std::mem::take(&mut current_word);
                        if let Some(strip_tabs) = expect_heredoc_delim.take() {
                            heredoc = Some((word.clone(), strip_tabs));
                        }
                        current_segment.push(word);
                        in_word = false;
                    }
                    if node {
                        if !matches!(current_segment.as_slice(), [cd, dir]
                            if cd == "cd" && !dir.is_empty() && !dir.starts_with('-'))
                        {
                            return false;
                        }
                        current_segment.clear();
                    } else if !current_segment.is_empty() {
                        segments.push(std::mem::take(&mut current_segment));
                    }
                } else if current_word.ends_with('>') {
                    // Redirection like `2>&1` or `>&2`.
                    current_word.push(ch);
                    in_word = true;
                } else {
                    return false;
                }
            }
            '<' if !in_word && chars.peek().is_some_and(|&(_, next)| next == '<') => {
                chars.next();
                if chars.peek().is_some_and(|&(_, next)| next == '<') {
                    // `<<<` here-string, keep as ordinary word.
                    chars.next();
                    current_word.push_str("<<<");
                    in_word = true;
                } else {
                    let strip_tabs = if chars.peek().is_some_and(|&(_, next)| next == '-') {
                        chars.next();
                        true
                    } else {
                        false
                    };
                    // Capture raw delimiter (may be immediately attached or after whitespace).
                    let mut raw_delim = String::new();
                    while let Some(&(_, next)) = chars.peek() {
                        if next.is_whitespace() || matches!(next, ';' | '|' | '&' | '\n') {
                            break;
                        }
                        raw_delim.push(next);
                        chars.next();
                    }
                    if raw_delim.is_empty() {
                        expect_heredoc_delim = Some(strip_tabs);
                    } else {
                        let candidate = if strip_tabs {
                            format!("<<-{raw_delim}")
                        } else {
                            format!("<<{raw_delim}")
                        };
                        if let Some(parsed) = parse_heredoc_delimiter(&candidate) {
                            heredoc = Some(parsed);
                        }
                        current_segment.push(candidate);
                    }
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    let word = std::mem::take(&mut current_word);
                    if let Some(strip_tabs) = expect_heredoc_delim.take() {
                        heredoc = Some((word.clone(), strip_tabs));
                    }
                    current_segment.push(word);
                    in_word = false;
                }
            }
            _ => {
                current_word.push(ch);
                in_word = true;
            }
        }
    }
    if node && (escaped || in_single || in_double) {
        return false;
    }
    if in_word {
        let word = std::mem::take(&mut current_word);
        if let Some(strip_tabs) = expect_heredoc_delim.take() {
            heredoc = Some((word.clone(), strip_tabs));
        }
        current_segment.push(word);
    }
    if !current_segment.is_empty() {
        segments.push(current_segment);
    }

    // Validate anything after the first unquoted newline.
    if let Some(rest) = after_first_newline {
        if let Some((ref delim, strip_tabs)) = heredoc {
            let mut closed = false;
            for line in rest.lines() {
                let candidate = line.trim_end_matches('\r');
                if !closed {
                    let matched = if strip_tabs {
                        candidate.trim_start_matches('\t') == delim
                    } else {
                        candidate == delim
                    };
                    if matched {
                        closed = true;
                    }
                } else {
                    let after_trim = candidate.trim();
                    if !after_trim.is_empty() && !after_trim.starts_with('#') {
                        // Another shell command follows the heredoc.
                        return false;
                    }
                }
            }
        } else {
            // No heredoc: any non-empty, non-comment line after newline is another command.
            if rest.lines().any(|line| {
                let t = line.trim();
                !t.is_empty() && !t.starts_with('#')
            }) {
                return false;
            }
        }
    }

    if node {
        return match segments.first().and_then(|words| node_arguments(words)) {
            Some([flag, source]) => {
                matches!(flag.as_str(), "-e" | "--eval" | "-p" | "--print")
                    && !source.trim().is_empty()
                    && !source.starts_with('-')
            }
            Some([arg]) => arg
                .strip_prefix("--eval=")
                .is_some_and(|s| !s.trim().is_empty()),
            _ => false,
        };
    }

    // Strip any leading `cd ...` segments.
    let mut non_cd = segments.iter().skip_while(|seg| {
        seg.iter()
            .find(|word| !is_shell_env_assignment(word))
            .is_some_and(|cmd| cmd == "cd")
    });
    let Some(py_seg) = non_cd.next() else {
        return false;
    };
    // Must NOT be chained with any other non-`cd` shell commands.
    if non_cd.next().is_some() {
        return false;
    }

    let mut idx = 0;
    while idx < py_seg.len() {
        let word = py_seg[idx].as_str();
        if matches!(word, "env" | "command" | "exec") || is_shell_env_assignment(word) {
            idx += 1;
            continue;
        }
        break;
    }
    let Some(cmd) = py_seg.get(idx) else {
        return false;
    };
    if !is_python_executable(cmd) {
        return false;
    }

    if heredoc.is_some() {
        return true;
    }

    let args = &py_seg[idx + 1..];
    for (i, arg) in args.iter().enumerate() {
        if arg == "-m" {
            return false;
        }
        if arg == "-c" {
            return i + 1 < args.len();
        }
        if arg.starts_with("-c") && arg.len() > 2 {
            return true;
        }
    }
    false
}

#[cfg(test)]
#[test]
fn inline_node_matches_only_literal_standalone_snippets() {
    for command in [
        "node -e \"console.log('a|b && c;')\"",
        "node --eval 'console.log(`$HOME`)'",
        "cd 'a b' && cd sub && node --eval=\"console.log(1)\"",
        "A=1 B=two env C='3 4' /usr/bin/node -p '6*7'",
        "command node.exe --print '6*7'",
        "exec './path with spaces/node' -p '1 +\n2' # trailing comment",
        "node <<'JS'\nconsole.log(`$HOME`)\nJS\n# done",
        "node - << \"JS\"\nconsole.log(42)\nJS",
        "node - <<-'JS'\n\tconsole.log(1)\n\tJS",
        "cd project && node << EOF\nconsole.log(1)\nEOF\n",
    ] {
        assert!(is_standalone_inline_node_command(command), "{command:?}");
    }
    for command in [
        "node", "node -e", "node -p ''", "node --eval=", "node -e '1' arg",
        "node -e '1' --", "node -pe '1'", "node -p6*7", "node --print=42",
        "node script.js", "node -- script.js", "node -i", "node --test",
        "node --run build", "node -c file", "node --check file", "node -m mod",
        "node --import x -e '1'", "node -r mod -e 1", "node --require mod -e 1",
        "node --input-type=module -e 1", "node --inspect -e 1", "node -p --help",
        "node.cmd -e 1", "node.bat -p 1", "npm exec node -e 1", "npx node -e 1",
        "nvm exec node -e 1", "echo 'node -e 1'", "cd dir; node -e 1",
        "cd dir && node file.js", "cd $DIR && node -e 1", "echo ok && node -p 2",
        "cat file | node -e 1", "node -p 1 | head", "node -p 1 &", "node -p 1;",
        "node -p 1 || true", "node -p 1 && echo", "node -p 1\necho x",
        "node -p 1>out", "node -p 1 2>&1", "node -e 1 <in", "node <<< '42'",
        "node -e \"$(cmd)\"", "node -e `cmd`", "$NODE -p 1", "node -e 'open",
        "node -e \"open", "node -p 1\\", "node <<JS\n42", "node <<JS\n42\nBAD",
        "node <<JS\n42\nJS ", "node <<JS\n\nJS", "node <<JS\n42\nJS\nls",
        "node <<JS\n$HOME\nJS", "node <<JS\n`cmd`\nJS", "node file <<JS\n42\nJS",
        "node <<'JS' >out\n42\nJS", "node <<'JS\n42\nJS", "node -p 1 <<JS\n42\nJS",
    ] {
        assert!(!is_standalone_inline_node_command(command), "{command:?}");
    }
    assert_eq!(is_standalone_inline_node_command("NODE.EXE -p 1"), cfg!(windows));
}
