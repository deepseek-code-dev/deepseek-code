//! Conservative recognition of shell commands that only read. Ask and
//! accept-edits modes permit these when every path stays in the workspace.
//! The same classification determines which shell calls may run concurrently.

/// Programs that never write files or run other commands with ordinary arguments.
const READ_ONLY_PROGRAMS: &[&str] = &[
    "ls", "dir", "cat", "head", "tail", "wc", "pwd", "echo", "grep", "egrep", "fgrep", "dc-read",
    "dc-glob", "stat", "du", "df", "which", "whereis", "type", "printenv", "uname",
    "whoami", "id", "cut", "diff", "cmp", "basename", "dirname", "realpath",
    "readlink", "nl", "column", "jq", "true", "false", "test",
];

/// PowerShell cmdlets and aliases that only read (compared case-insensitively).
const READ_ONLY_CMDLETS: &[&str] = &[
    "get-childitem", "gci", "get-content", "gc", "select-string", "sls", "get-location", "gl",
    "test-path", "get-item", "gi", "get-itemproperty", "resolve-path", "select-object", "select",
    "format-table", "ft", "format-list", "fl", "format-wide", "out-string", "measure-object",
    "measure", "sort-object", "get-command", "gcm", "get-date", "get-filehash", "get-psdrive",
    "write-output", "write-host", "convertto-json", "convertfrom-json", "join-path",
    "split-path",
];

/// Git subcommands that only inspect the repository.
const READ_ONLY_GIT: &[&str] = &[
    "status", "log", "diff", "show", "rev-parse", "ls-files", "ls-tree", "blame", "describe",
    "shortlog", "grep", "cat-file", "rev-list", "merge-base", "show-ref", "for-each-ref",
];

pub fn is_read_only(command: &str) -> bool {
    refused_part(command).is_none()
}

/// The first part of `command` that is not known to only read, or `None` for a
/// read-only command.
pub fn refused_part(command: &str) -> Option<String> {
    refused_by(command, segment_read_only)
}

/// Like [`refused_part`] for a read-only agent, which may also look up this
/// machine's repositories and read GitHub. These are not free of approval
/// elsewhere: they leave the workspace and use the user's sign-in.
pub fn refused_for_agent(command: &str) -> Option<String> {
    refused_by(command, |words| {
        segment_read_only(words)
            || match words.split_first() {
                Some((program, _)) if program == "dc-repos" => true,
                Some((program, arguments)) if program == "codegraph" => codegraph_query(arguments),
                Some((program, arguments)) if program == "gh" => gh_read_only(arguments),
                _ => false,
            }
    })
}

fn refused_by(command: &str, read_only: impl Fn(&Vec<String>) -> bool) -> Option<String> {
    let segments = match segments(command) {
        Ok(segments) if segments.is_empty() => return Some("an empty command".into()),
        Ok(segments) => segments,
        Err(reason) => return Some(reason.into()),
    };
    segments.iter().find(|words| !read_only(words)).map(|words| words.join(" "))
}

/// Splits a command line into simple commands and their unquoted words. Anything
/// that could write, run something else or be read differently by another shell
/// is an error; the caller does not know which shell runs the command.
fn segments(command: &str) -> Result<Vec<Vec<String>>, &'static str> {
    // cmd.exe does not treat single quotes as quotes, and PowerShell also
    // accepts typographic ones.
    let windows = cfg!(windows);
    if windows && command.contains(['\u{2018}', '\u{2019}', '\u{201c}', '\u{201d}']) {
        return Err("typographic quotes");
    }
    let chars: Vec<char> = command.chars().collect();
    let mut segments = vec![Vec::new()];
    let mut word: Option<String> = None;
    let mut at = 0;
    while at < chars.len() {
        let char = chars[at];
        let next = chars.get(at + 1).copied();
        let mut end_word = false;
        let mut end_segment = false;
        match char {
            '\'' => {
                let text = word.get_or_insert_with(String::new);
                loop {
                    at += 1;
                    match chars.get(at) {
                        None => return Err("an unclosed quote"),
                        Some('\'') => break,
                        Some('|' | '&' | '>' | '<' | '\n') if windows => {
                            return Err("an operator inside single quotes")
                        }
                        Some(char) => text.push(*char),
                    }
                }
            }
            '"' => {
                let text = word.get_or_insert_with(String::new);
                loop {
                    at += 1;
                    match (chars.get(at), chars.get(at + 1)) {
                        (None, _) => return Err("an unclosed quote"),
                        (Some('"'), _) => break,
                        (Some('`'), _) | (Some('$'), Some('(' | '{')) => {
                            return Err("a command or parameter substitution")
                        }
                        (Some('\\'), Some('"')) => return Err("an escaped quote"),
                        (Some('\\'), Some('\\')) if !windows => {
                            at += 1;
                            text.push('\\');
                        }
                        (Some(char), _) => text.push(*char),
                    }
                }
            }
            '`' => return Err("a command substitution"),
            '$' | '@' if matches!(next, Some('\'' | '"')) => return Err("a special quoted string"),
            '$' if next == Some('(') => return Err("a command substitution"),
            '{' | '}' => {
                return Err("unquoted braces (including brace expansion like src/{a,b}). List paths explicitly or use rg -g with quoted globs")
            }
            '(' | ')' => return Err("a group, substitution or script block"),
            '\\' if !windows => {
                at += 1;
                match chars.get(at) {
                    None | Some('\'' | '"') => return Err("an escaped quote"),
                    Some('\n') => {}
                    Some(char) => word.get_or_insert_with(String::new).push(*char),
                }
            }
            '#' if word.is_none() => {
                if windows {
                    return Err("a comment");
                }
                while chars.get(at + 1).is_some_and(|char| *char != '\n') {
                    at += 1;
                }
            }
            '>' => {
                // `2>` names a stream. `a2>` is the word `a2` before a redirection.
                if word.as_deref().is_some_and(|word| matches!(word, "1" | "2")) {
                    word = None;
                }
                at = discarded(&chars, at)?;
                end_word = true;
            }
            '<' => {
                if matches!(next, Some('<' | '(' | '>' | '&')) {
                    return Err("a here-document or process substitution");
                }
                end_word = true;
            }
            '&' => {
                if next != Some('&') {
                    return Err("a background command");
                }
                at += 1;
                end_segment = true;
            }
            '|' | ';' | '\n' => end_segment = true,
            char if char.is_whitespace() => end_word = true,
            char => word.get_or_insert_with(String::new).push(char),
        }
        if end_word || end_segment {
            segments.last_mut().unwrap().extend(word.take());
        }
        if end_segment {
            segments.push(Vec::new());
        }
        at += 1;
    }
    segments.last_mut().unwrap().extend(word);
    segments.retain(|words| !words.is_empty());
    Ok(segments)
}

/// Accepts only redirections that discard or merge output, starting at `>`.
/// Returns the index of the last character that belongs to the redirection.
fn discarded(chars: &[char], at: usize) -> Result<usize, &'static str> {
    const REFUSED: &str = "a redirection to a file";
    let mut start = at + 1;
    if chars.get(start) != Some(&'&') {
        while chars.get(start) == Some(&' ') {
            start += 1;
        }
    }
    let target: String = chars[start..]
        .iter()
        .take_while(|char| !char.is_whitespace() && !matches!(char, '|' | ';'))
        .collect();
    // `>/dev/null&&next` and `>/dev/null&` both end the target at `&`.
    let target = match target.char_indices().skip(1).find(|(_, char)| *char == '&') {
        Some((end, _)) => &target[..end],
        None => &target,
    };
    if !matches!(target, "&1" | "&2" | "/dev/null" | "$null") {
        return Err(REFUSED);
    }
    Ok(start + target.chars().count() - 1)
}

fn segment_read_only(words: &Vec<String>) -> bool {
    let Some(program) = words.first() else {
        return true;
    };
    let program = match program.rsplit_once(['/', '\\']) {
        // A program of the same name elsewhere can do anything.
        Some((directory, _)) if !cfg!(windows) && !matches!(directory, "/bin" | "/usr/bin") => {
            return false
        }
        Some((_, name)) => name,
        None => program,
    };
    let lower = program.to_ascii_lowercase();
    let lower = lower.strip_suffix(".exe").unwrap_or(&lower);
    let arguments = &words[1..];
    if arguments.len() == 1 && matches!(arguments[0].as_str(), "--version" | "-V" | "-v" | "version") {
        return true;
    }
    let has = |prefixes: &[&str]| {
        arguments.iter().any(|argument| prefixes.iter().any(|prefix| argument.starts_with(prefix)))
    };
    match lower {
        "git" => git_read_only(arguments),
        "find" => !has(&["-exec", "-ok", "-fprint", "-fls", "-delete"]),
        "sort" => !has(&["-o", "--o", "--compress-program", "--files0-from"]) && !short_option(arguments, 'o'),
        // These run another program for each file or to find the host name.
        "rg" => !has(&["--pre", "--hostname-bin"]),
        "tree" => !has(&["-o", "--output"]) && !short_option(arguments, 'o'),
        "date" => !has(&["-s", "--s"]) && !short_option(arguments, 's'),
        "file" => !has(&["-C", "--compile"]) && !short_option(arguments, 'C'),
        // A second operand is the output file.
        "uniq" => arguments.iter().filter(|argument| !argument.starts_with('-')).count() < 2,
        "hostname" => arguments.iter().all(|argument| argument.starts_with('-')) && !has(&["-F", "--file", "-b"]),
        "sed" => sed_prints_lines(arguments),
        _ => READ_ONLY_PROGRAMS.contains(&lower) || READ_ONLY_CMDLETS.contains(&lower),
    }
}

/// Whether a group of short options such as `-ro` contains `option`.
fn short_option(arguments: &[String], option: char) -> bool {
    arguments.iter().any(|argument| {
        argument.starts_with('-') && !argument.starts_with("--") && argument.contains(option)
    })
}

/// Only `sed -n 'N,Mp' FILE...`: other scripts can write files or run commands.
fn sed_prints_lines(arguments: &[String]) -> bool {
    let [flag, script, files @ ..] = arguments else {
        return false;
    };
    let address = |text: &str| text == "$" || (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()));
    flag == "-n"
        && files.iter().all(|file| !file.starts_with('-'))
        && script.split(';').all(|print| {
            print.trim().strip_suffix('p').is_some_and(|range| {
                range.split_once(',').map_or_else(|| address(range), |(from, to)| address(from) && address(to))
            })
        })
}

/// Only index lookups, never index management, daemon control or installation.
/// Do not allow a project override or silently accept new CLI options.
fn codegraph_query(arguments: &[String]) -> bool {
    let mut args = arguments.iter().map(String::as_str);
    if !matches!(
        args.next(),
        Some("explore" | "query" | "node" | "callers" | "callees" | "impact" | "implementations")
    ) {
        return false;
    }
    while let Some(arg) = args.next() {
        match arg {
            "--json" | "-j" | "--symbols-only" | "--help" | "-h" => {}
            "--file" | "-f" | "--kind" | "-k" => {
                let Some(value) = args.next() else {
                    return false;
                };
                if value.starts_with(['-', '~', '/', '\\'])
                    || value.contains([':', '$', '%'])
                    || value.split(['/', '\\']).any(|part| part == "..")
                {
                    return false;
                }
            }
            "--limit" | "-l" | "--offset" | "--depth" | "-d" | "--max-files" => {
                if !args.next().is_some_and(|n| n.parse::<u32>().is_ok()) {
                    return false;
                }
            }
            _ if arg.starts_with('-') || arg.contains(['$', '%']) => return false,
            _ => {}
        }
    }
    true
}

fn gh_read_only(arguments: &[String]) -> bool {
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match arguments.as_slice() {
        ["api", rest @ ..] => gh_api_read_only(rest),
        ["search", _, rest @ ..]
        | ["repo" | "issue" | "pr" | "release" | "run" | "workflow", "view" | "list", rest @ ..]
        | ["pr", "diff" | "checks", rest @ ..] => {
            // `--web` opens a browser. `-w` also filters runs, but not worth telling apart.
            !rest.iter().any(|option| {
                option.starts_with("--web")
                    || (option.starts_with('-') && !option.starts_with("--") && option.contains('w'))
            })
        }
        _ => false,
    }
}

/// Every option must be known: `gh api` sends a POST as soon as it has a field.
fn gh_api_read_only(arguments: &[&str]) -> bool {
    let (mut get, mut fields, mut endpoints) = (false, false, 0);
    let mut rest = arguments.iter();
    while let Some(argument) = rest.next() {
        let (name, inline) = match argument.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value)),
            _ => (*argument, None),
        };
        let mut value = || inline.or_else(|| rest.next().copied()).unwrap_or_default();
        match name {
            "--paginate" | "--slurp" | "--include" | "-i" if inline.is_none() => {}
            "--jq" | "-q" | "--template" | "-t" => drop(value()),
            "--method" | "-X" if value() == "GET" => get = true,
            "--header" | "-H" if value().to_ascii_lowercase().starts_with("accept:") => {}
            "--raw-field" | "-f" => {
                value();
                fields = true;
            }
            // The sign-in goes to the host in a full address.
            endpoint if !endpoint.starts_with('-') && !argument.contains("://") => endpoints += 1,
            _ => return false,
        }
    }
    endpoints == 1 && (get || !fields) && !arguments.contains(&"graphql")
}

fn git_read_only(arguments: &[String]) -> bool {
    let mut rest = arguments.iter().map(String::as_str);
    // Other global options can change the configuration and so run programs.
    let subcommand = loop {
        match rest.next() {
            Some("-C") => drop(rest.next()),
            Some("--no-pager" | "--no-optional-locks") => {}
            Some(subcommand) => break subcommand,
            None => return false,
        }
    };
    let options: Vec<&str> = rest.collect();
    // These write a file or start a program.
    if options.iter().any(|option| {
        ["--o", "--ext-diff", "-O", "--open"].iter().any(|bad| option.starts_with(bad))
            && !matches!(*option, "--oneline" | "--only-matching" | "--others")
            && !(subcommand != "grep" && option.starts_with("-O"))
    }) {
        return false;
    }
    match subcommand {
        "branch" | "tag" => options.iter().all(|option| {
            matches!(*option, "-a" | "-r" | "-v" | "-vv" | "--list" | "-l" | "--all" | "--show-current")
        }),
        "remote" => options.iter().all(|option| matches!(*option, "-v" | "--verbose" | "show" | "get-url"))
            || options.first() == Some(&"show"),
        "config" => options.iter().any(|option| matches!(*option, "--get" | "--list" | "-l" | "--get-all")),
        "stash" => options.first().is_some_and(|option| matches!(*option, "list" | "show")),
        subcommand => READ_ONLY_GIT.contains(&subcommand),
    }
}

/// A read-only command whose path arguments all stay inside `workspace`, as
/// the reference CLI runs without asking in its default mode. Home-relative
/// paths and variable expansions are treated as outside.
pub fn reads_only_inside(command: &str, workspace: &std::path::Path) -> bool {
    if !is_read_only(command) {
        return false;
    }
    segments(command)
        .unwrap_or_default()
        .iter()
        .flat_map(|words| words.iter().skip(1).map(String::as_str))
        .flat_map(|word| [Some(word), word.split_once('=').map(|(_, value)| value)])
        .flatten()
        .all(|word| path_inside(word, workspace))
}

fn path_inside(word: &str, workspace: &std::path::Path) -> bool {
    use std::path::{Component, Path, PathBuf};
    if word.contains('$') || word.starts_with('~') || word.starts_with('%') {
        return false;
    }
    let drive = word.len() >= 2 && word.as_bytes()[1] == b':' && word.as_bytes()[0].is_ascii_alphabetic();
    let path = Path::new(word);
    let absolute = path.is_absolute() || drive || word.starts_with('\\') || word.starts_with('/');
    if !absolute && !path.components().any(|part| matches!(part, Component::ParentDir)) {
        return true;
    }
    let joined = if absolute { path.to_path_buf() } else { workspace.join(path) };
    let mut normal = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                if !normal.pop() {
                    return false;
                }
            }
            Component::CurDir => {}
            other => normal.push(other.as_os_str()),
        }
    }
    normal.starts_with(workspace)
}

#[cfg(test)]
mod tests {
    use super::is_read_only;

    #[test]
    fn default_mode_reads_must_stay_in_the_workspace() {
        let workspace = std::path::Path::new("/work/project");
        for command in ["ls -la src", "cat ./README.md", "git diff --stat", "grep -rn TODO /work/project/src", "ls src/../docs"] {
            assert!(super::reads_only_inside(command, workspace), "{command}");
        }
        for command in ["cat /etc/passwd", "ls ..", "cat ~/.ssh/id_rsa", "cat $HOME/.netrc", "ls ../other", "grep -r x --file=/etc/shadow", "rm -rf src"] {
            assert!(!super::reads_only_inside(command, workspace), "{command}");
        }
    }


    #[test]
    fn read_only_agent_explains_unsupported_brace_paths() {
        for command in ["rg key src/{a,b}", "cd repo && cat src/{a,b}.rs"] {
            let reason = super::refused_for_agent(command).unwrap();
            assert!(reason.contains("brace expansion") && reason.contains("rg -g"));
        }
        assert_eq!(super::refused_for_agent("cat src/a.rs src/b.rs"), None);
        assert_eq!(super::refused_for_agent("rg -g '{a,b}.rs' key src"), None);
        for command in ["{ touch x; }", "(rm x)", "rg key src > out"] {
            assert!(super::refused_for_agent(command).is_some());
        }
    }

    #[test]
    fn read_only_agent_can_query_but_not_manage_codegraph() {
        for command in [
            "codegraph explore 'chat settings' --max-files 4 | head -40",
            "codegraph node save --file src/mobile/ChatSetting.vue",
            "codegraph node -f src/chat.rs --offset 2 --limit 10",
            "codegraph callers save --json && codegraph callees save -l 5",
            "codegraph query save --kind function; codegraph impact save -d 3",
        ] {
            assert_eq!(super::refused_for_agent(command), None, "{command}");
            assert!(!is_read_only(command), "asks elsewhere: {command}");
        }
        for command in [
            "codegraph init -y",
            "codegraph sync",
            "codegraph uninit",
            "codegraph daemon",
            "codegraph install",
            "codegraph node save --path ../other",
            "codegraph node -f ../other/src.rs",
            "codegraph node --file=/etc/passwd",
            "codegraph node -f $FILE",
            "codegraph explore --output=result",
            "codegraph node save > result",
            "codegraph impact save | sh",
            "codegraph callers save && codegraph index",
            "./codegraph query save",
        ] {
            assert!(super::refused_for_agent(command).is_some(), "{command}");
        }
    }

    #[test]
    fn an_agent_may_look_up_repositories_and_read_github() {
        let jq = r#"'.[] | select(.name|test("^(a|b)$")) | [.name] | @tsv'"#;
        for command in [
            "dc-repos io-nexus | rg 'tio-boot'",
            &format!("gh api 'orgs/x/repos?type=public&per_page=100' --paginate --jq {jq}"),
            &format!("gh api --method GET 'orgs/x/repos' --jq {jq}"),
            "gh api -X GET search/code -f q=foo",
            "gh api repos/x/y/readme -H 'Accept: application/vnd.github.raw' 2>/dev/null",
            "gh repo view x/y --json name,description",
            "gh search repos moss-kb --limit 20 --json fullName",
            "gh pr diff 3 && gh run view 5 --log-failed",
        ] {
            let refused = super::refused_for_agent(command);
            assert_eq!(refused, None, "{command}");
            assert!(!is_read_only(command), "asks elsewhere: {command}");
        }
        for command in [
            "gh api repos/x/y -X DELETE",
            "gh api repos/x/y -XDELETE",
            "gh api repos/x/y -iX DELETE",
            "gh api --method=PATCH repos/x/y",
            "gh api repos/x/y/issues -f title=x",
            "gh api repos/x/y/issues --field title=x",
            "gh api repos/x/y --input body.json",
            "gh api repos/x/y -H 'X-HTTP-Method-Override: DELETE'",
            "gh api graphql -f query=x",
            "gh api --method GET graphql -f query=x",
            "gh api https://example.org/x",
            "gh api --hostname example.org x",
            "gh api",
            "gh repo delete x/y",
            "gh repo view x/y --web",
            "gh repo clone x/y",
            "gh auth token",
            "gh release download v1",
            "/tmp/gh api x",
            "/tmp/dc-repos",
            "GH_PAGER=./run gh repo view",
            "gh api x > out.json",
            "gh api x | sh",
        ] {
            assert!(super::refused_for_agent(command).is_some(), "{command}");
        }
    }

    #[test]
    fn inspection_commands_and_pipelines_are_read_only() {
        for command in [
            "ls -la",
            "git status",
            "git log --oneline -5 && git diff --stat",
            "cat package.json | head -20",
            "grep -rn TODO src 2>/dev/null",
            "find . -name '*.rs' | wc -l",
            "Get-ChildItem -Force | Select-Object Name, Mode | Format-Table -AutoSize | Out-String -Width 200",
            "Get-Content -LiteralPath 'package.json' -Encoding UTF8",
            "node --version",
            "git branch -a",
            "echo hello",
            "ls >/dev/null 2>&1; pwd",
            "git -C sub --no-pager log --oneline",
            "sed -n '10,20p' src/lib.rs && sed -n '$p;3p' a",
            "dc-read src/lib.rs --offset 1",
            "rg -n \"foo|bar\" src -g \"*.rs\" | head -40",
            "cat a || echo \"a & b; c > d {e}\"",
        ] {
            assert!(is_read_only(command), "{command}: {:?}", super::refused_part(command));
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn operators_inside_quotes_are_text() {
        for command in [
            r#"ls crates/src/ && rg -n "composer|input_bar|TextEdit" crates/src -g "*.rs" | head -40"#,
            r#"rg -n "send_text|write\(" a.rs | head -30 && rg -n "key|Key::" a.rs | head -30"#,
            "grep -E 'a|b && c; d > e `x` $(y)' file",
            "# list them\nfind . \\( -name '*.rs' -o -name '*.md' \\)",
        ] {
            assert!(is_read_only(command), "{command}: {:?}", super::refused_part(command));
        }
        assert!(super::reads_only_inside("rg 'a|b' src", std::path::Path::new("/w")));
        assert!(!super::reads_only_inside("rg 'a|b' '/etc'", std::path::Path::new("/w")));
        assert!(!super::reads_only_inside("cat < /etc/passwd", std::path::Path::new("/w")));
        assert_eq!(super::refused_part("ls | xargs rm").as_deref(), Some("xargs rm"));
    }

    #[test]
    fn quoting_does_not_hide_commands_or_writes() {
        for command in [
            "rg 'a' ; rm x ; echo 'b'",
            "echo \"$(rm x)\"",
            "echo \"`rm x`\"",
            "echo \"${x@P}\"",
            "echo \"a\\\" ; rm x ; echo \"",
            "echo $'a\\'' ; rm x ; echo ''",
            "echo (Remove-Item x)",
            "cat <<EOF\n'\nEOF\nrm x\n'",
            "ls # '\nrm x # '",
            "ls 'unclosed",
            "ls >/dev/null/../x",
            "ls >/dev/nullx",
            "ls 2> err.txt",
            "ls &>out",
            "find . -ex''ec rm {} +",
            "rg --pre ./run x",
            "git -c core.pager=./run log",
            "git diff --output=x",
            "git grep -O./run x",
            "/tmp/evil/ls",
            "sed -n '1w out' a",
            "sed -i s/a/b/ a",
            "sort -uo out in",
            "uniq in out",
            "date -s 10:00",
        ] {
            if cfg!(windows) && command.starts_with("/tmp") {
                continue;
            }
            assert!(!is_read_only(command), "{command}");
        }
    }

    #[test]
    fn writes_executions_and_unknown_programs_need_approval() {
        for command in [
            "rm -rf build",
            "echo hi > notes.txt",
            "cat a >> b",
            "git commit -m x",
            "git branch -D old",
            "git config user.name x",
            "find . -name '*.tmp' -delete",
            "find . -exec rm {} \\;",
            "ls; rm x",
            "ls && npm install",
            "cat $(which sh)",
            "sleep 10 &",
            "Get-ChildItem | Where-Object { Remove-Item $_ }",
            "Remove-Item x",
            "cargo build",
            "sort -o out.txt in.txt",
            "",
        ] {
            assert!(!is_read_only(command), "{command}");
        }
    }
}
