//! Coarse guesses about what a shell command does. They only choose a wait
//! time or a reminder, never a permission.

/// Splits a command into pipelines of stages, outside quotes. `None` when it
/// writes to a file through a redirection.
fn pipelines(command: &str) -> Option<Vec<Vec<String>>> {
    let mut pipelines = vec![vec![String::new()]];
    let mut quote = None;
    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        let stage = pipelines.last_mut()?.last_mut()?;
        if let Some(open) = quote {
            stage.push(ch);
            if ch == '\\' && open == '"' {
                stage.extend(chars.next());
            } else if ch == open {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                stage.push(ch);
            }
            '\\' => {
                stage.push(ch);
                stage.extend(chars.next());
            }
            '>' => {
                // Merging streams or discarding one writes nothing.
                while chars.next_if(|c| matches!(c, '>' | ' ')).is_some() {}
                let mut target = String::new();
                while let Some(c) = chars.next_if(|c| !c.is_whitespace() && !";|)".contains(*c)) {
                    target.push(c);
                }
                if !matches!(target.as_str(), "&1" | "&2" | "/dev/null") {
                    return None;
                }
                // The descriptor number belonged to the redirection.
                if stage.ends_with(" 1") || stage.ends_with(" 2") || stage.ends_with('&') {
                    stage.pop();
                }
                stage.push(' ');
            }
            '&' if chars.peek() == Some(&'>') => stage.push(ch),
            '|' if chars.next_if_eq(&'|').is_none() => {
                pipelines.last_mut()?.push(String::new());
            }
            '|' | ';' | '\n' | '&' => pipelines.push(vec![String::new()]),
            _ => stage.push(ch),
        }
    }
    Some(pipelines)
}

/// The words of a stage from its program name on, without loop keywords,
/// wrappers and leading assignments.
fn program_words(stage: &str) -> Vec<&str> {
    let assignment = |word: &str| {
        word.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
    };
    stage
        .split_whitespace()
        .skip_while(|word| {
            matches!(
                *word,
                "do" | "then" | "else" | "if" | "while" | "!" | "{" | "(" | "time" | "sudo"
                    | "nohup" | "npx" | "exec" | "command"
            ) || assignment(word)
        })
        .collect()
}

fn name(program: &str) -> &str {
    program.rsplit(['/', '\\']).next().unwrap_or(program)
}

/// Whether a command copies files over the network, so it can take minutes
/// and needs nobody to wait for it.
pub(super) fn is_file_transfer(command: &str) -> bool {
    // Redirections do not matter here: `curl URL > file` is a download as well.
    command.split([';', '\n', '|', '&']).any(|stage| {
        let words = program_words(stage);
        let Some((program, args)) = words.split_first() else {
            return false;
        };
        let has = |names: &[&str]| args.iter().any(|arg| names.contains(arg));
        match name(program) {
            "scp" | "rsync" | "aria2c" | "wget" | "yt-dlp" | "youtube-dl" => true,
            "rclone" => has(&["copy", "copyto", "copyurl", "move", "moveto", "sync", "bisync"]),
            "curl" => args.iter().enumerate().any(|(i, arg)| {
                let short = arg.starts_with('-') && !arg.starts_with("--");
                let output = *arg == "--output" || (short && arg.ends_with('o'));
                matches!(*arg, "--upload-file" | "--remote-name" | "--remote-name-all")
                    || (short && arg.ends_with(['T', 'O']))
                    || (output && args.get(i + 1).is_some_and(|f| !matches!(*f, "-" | "/dev/null")))
            }),
            "cf" | "wrangler" => {
                has(&["r2"]) && has(&["object", "objects"]) && has(&["put", "get"])
            }
            "aws" => has(&["s3"]) && has(&["cp", "mv", "sync"]),
            "gsutil" => has(&["cp", "mv", "rsync"]),
            "gcloud" => has(&["storage"]) && has(&["cp", "mv", "rsync"]),
            "az" => args
                .iter()
                .any(|arg| arg.starts_with("upload") || arg.starts_with("download")),
            "gh" => has(&["release", "run"]) && has(&["upload", "download"]),
            "hf" | "huggingface-cli" => has(&["upload", "download"]),
            "docker" | "podman" => has(&["push", "pull"]),
            _ => false,
        }
    })
}

/// Whether a command only looks something up: reads files, prints help or
/// lists what a command-line client knows.
pub(crate) fn is_query(command: &str) -> bool {
    if command.contains("$(") || command.contains('`') {
        return false;
    }
    let Some(pipelines) = pipelines(command) else {
        return false;
    };
    let mut found = false;
    for pipeline in &pipelines {
        for (i, stage) in pipeline.iter().enumerate() {
            let words = program_words(stage);
            let Some((program, args)) = words.split_first() else {
                continue;
            };
            let program = name(program);
            if matches!(program, "echo" | "printf" | "cd" | "for" | "done" | "fi" | "true" | "}" | ")") {
                continue;
            }
            if !(is_query_stage(program, args) || (i > 0 && is_filter(program, args))) {
                return false;
            }
            found = true;
        }
    }
    found
}

fn is_filter(program: &str, args: &[&str]) -> bool {
    match program {
        "sed" => !args.iter().any(|arg| arg.starts_with("-i")),
        "sort" | "uniq" | "cut" | "tr" | "awk" | "column" => true,
        _ => false,
    }
}

fn is_query_stage(program: &str, args: &[&str]) -> bool {
    if args.iter().any(|arg| matches!(*arg, "--help" | "--version")) {
        return true;
    }
    match program {
        "cat" | "head" | "tail" | "grep" | "rg" | "ls" | "wc" | "file" | "stat" | "du" | "df"
        | "which" | "type" | "printenv" | "ps" | "uname" | "id" | "whoami" | "date" | "pwd"
        | "tree" | "jq" | "ffprobe" | "sha256sum" | "md5sum" | "dc-read" | "dc-glob" | "dc-repos" => {
            true
        }
        // With arguments, `env` starts a program.
        "env" => args.is_empty(),
        "find" => !args.iter().any(|arg| matches!(*arg, "-delete" | "-exec" | "-execdir" | "-ok")),
        "sed" => args.contains(&"-n") && is_filter(program, args),
        "curl" => args.iter().any(|arg| {
            *arg == "--head" || (arg.starts_with('-') && !arg.starts_with("--") && arg.ends_with('I'))
        }),
        "yt-dlp" => args.iter().any(|arg| matches!(*arg, "-F" | "-J" | "--list-formats")),
        "git" | "gh" | "glab" | "cf" | "wrangler" | "docker" | "podman" | "kubectl" | "helm"
        | "npm" | "pnpm" | "yarn" | "cargo" | "pip" | "brew" | "apt" | "systemctl" | "aws"
        | "gcloud" | "az" => args
            .iter()
            .filter(|arg| !arg.starts_with('-'))
            .take(6)
            .find_map(|arg| match *arg {
                "list" | "ls" | "get" | "show" | "status" | "log" | "diff" | "view" | "describe"
                | "info" | "search" | "whoami" | "inspect" | "ps" | "images" | "version"
                | "tree" | "blame" | "rev-parse" | "schema" => Some(true),
                "create" | "delete" | "put" | "set" | "add" | "rm" | "remove" | "push"
                | "commit" | "apply" | "update" | "install" | "run" | "exec" | "deploy"
                | "replace" | "edit" | "build" | "test" => Some(false),
                _ => None,
            })
            .unwrap_or(false),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uploads_and_downloads_are_transfers() {
        for command in [
            "cf r2 objects put --bucket-name b --file f key 2>&1 | tail -5",
            "set -e\nfor e in 1 2; do\n  cf r2 objects put --file \"f.$e\" k\ndone",
            "npx wrangler r2 object put b/k --file f",
            "curl -fsSL -o app.zip https://example.org/app.zip && unzip app.zip",
            "curl -T big.iso https://example.org/up",
            "HTTPS_PROXY=http://p rsync -a src host:dst",
            "/usr/bin/scp a host:b",
            "aws s3 cp f s3://b/k",
            "yt-dlp https://example.org/v",
            "docker pull debian",
        ] {
            assert!(is_file_transfer(command), "{command}");
        }
        for command in [
            "curl -s https://example.org/api",
            "curl -s -o /dev/null -w '%{http_code}' https://example.org",
            "cf r2 buckets list",
            "rclone lsf remote:",
            "cargo build --release",
            "grep -rn rsync docs",
            "docker ps",
            "echo scp",
        ] {
            assert!(!is_file_transfer(command), "{command}");
        }
    }

    #[test]
    fn lookups_are_queries_and_changes_are_not() {
        for command in [
            "cf r2 objects put --help 2>&1 | head -60; echo ---; cf cli search \"presign url\" 2>&1 | head -30",
            "for b in x y; do echo \"== $b\"; cf r2 buckets domains custom list --bucket-name $b 2>&1 | head; done",
            "which cf 7z 2>&1; env | grep -i -E 'cf_|r2_' | sed 's/=.*/=<set>/'",
            "rg -n \"a|b > c\" src 2>/dev/null",
            "git log --oneline | head -3 && git status --short",
            "sed -n '1,9p' a.rs",
            "curl -sSI https://example.org | head -8",
        ] {
            assert!(is_query(command), "{command}");
        }
        for command in [
            "cf r2 buckets create --name list",
            "cat a > b",
            "cat a >> b",
            "cargo test 2>&1 | tail -5",
            "git commit -m 'show status'",
            "find . -name x -delete",
            "cat $(make list)",
            "sed -i 's/a/b/' f",
            "echo done",
            "ls | xargs rm",
        ] {
            assert!(!is_query(command), "{command}");
        }
    }
}
