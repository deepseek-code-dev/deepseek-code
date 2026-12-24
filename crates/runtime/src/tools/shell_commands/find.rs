//! `find`, without running commands on what it finds.
use super::*;
use std::time::{Duration, SystemTime};

enum Test {
    Name(globset::GlobMatcher),
    Path(globset::GlobMatcher),
    Kind(String),
    Size(char, u64, u64),
    /// Age in units of so many seconds.
    Age(char, u64, u64),
    Newer(SystemTime),
    Empty,
    Constant(bool),
    Prune,
    Print(&'static str),
    Delete,
    Quit,
    Not(Box<Test>),
    All(Vec<Test>),
    Any(Vec<Test>),
}

struct Found<'a> {
    /// The name as it is printed.
    shown: &'a str,
    path: &'a Path,
    meta: &'a Metadata,
}

#[derive(Default)]
struct Search {
    least: usize,
    most: Option<usize>,
    /// Contents before the directory itself.
    depth: bool,
    acts: bool,
    prune: bool,
    quit: bool,
    status: u8,
}

struct Parser<'a> {
    args: std::iter::Peekable<std::slice::Iter<'a, String>>,
    search: Search,
    open: usize,
}

/// A set that matches names by any of the patterns.
pub(super) fn globs(patterns: &[String]) -> Run<globset::GlobSet> {
    let mut set = globset::GlobSetBuilder::new();
    for pattern in patterns {
        set.add(glob(pattern, false)?.glob().clone());
    }
    set.build().or_else(|_| unsupported("these patterns"))
}

fn glob(pattern: &str, ignore_case: bool) -> Run<globset::GlobMatcher> {
    // The shell's patterns have no alternatives in braces.
    let pattern = pattern.replace('{', "[{]").replace('}', "[}]");
    let glob = globset::GlobBuilder::new(&pattern)
        .case_insensitive(ignore_case)
        .literal_separator(false)
        .backslash_escape(true)
        .build();
    match glob {
        Ok(glob) => Ok(glob.compile_matcher()),
        Err(_) => unsupported(format!("the pattern {pattern}")),
    }
}

fn signed(text: &str) -> Run<(char, u64)> {
    let sign = text.chars().next().filter(|sign| "+-".contains(*sign));
    match text[sign.map_or(0, char::len_utf8)..].parse() {
        Ok(number) => Ok((sign.unwrap_or('='), number)),
        Err(_) => unsupported(format!("the number {text}")),
    }
}

impl Parser<'_> {
    fn value(&mut self, option: &str) -> Run<String> {
        match self.args.next() {
            Some(value) => Ok(value.clone()),
            None => unsupported(format!("{option} without a value")),
        }
    }

    fn any(&mut self, context: &Context<'_>) -> Run<Test> {
        let mut tests = vec![self.all(context)?];
        while self
            .args
            .next_if(|arg| matches!(arg.as_str(), "-o" | "-or"))
            .is_some()
        {
            tests.push(self.all(context)?);
        }
        Ok(Test::Any(tests))
    }

    fn all(&mut self, context: &Context<'_>) -> Run<Test> {
        let mut tests = vec![self.one(context)?];
        while let Some(next) = self.args.peek() {
            match next.as_str() {
                "-o" | "-or" | ")" => break,
                "-a" | "-and" => {
                    self.args.next();
                }
                _ => {}
            }
            tests.push(self.one(context)?);
        }
        Ok(Test::All(tests))
    }

    fn one(&mut self, context: &Context<'_>) -> Run<Test> {
        let Some(arg) = self.args.next() else {
            return unsupported("this expression");
        };
        Ok(match arg.as_str() {
            "!" | "-not" => Test::Not(Box::new(self.one(context)?)),
            "(" => {
                self.open += 1;
                let inner = self.any(context)?;
                if self.args.next().map(String::as_str) != Some(")") {
                    return unsupported("this expression");
                }
                self.open -= 1;
                inner
            }
            "-name" | "-iname" => Test::Name(glob(&self.value(arg)?, arg == "-iname")?),
            "-path" | "-wholename" | "-ipath" => {
                Test::Path(glob(&self.value(arg)?, arg == "-ipath")?)
            }
            "-type" => {
                let kinds = self.value(arg)?;
                if kinds.is_empty() || !kinds.split(',').all(|kind| matches!(kind, "f" | "d" | "l"))
                {
                    return unsupported(format!("-type {kinds}"));
                }
                Test::Kind(kinds)
            }
            "-size" => {
                let text = self.value(arg)?;
                let digits = text.trim_end_matches(|unit: char| unit.is_ascii_alphabetic());
                let unit = match &text[digits.len()..] {
                    "" | "b" => 512,
                    "c" => 1,
                    "w" => 2,
                    "k" => 1 << 10,
                    "M" => 1 << 20,
                    "G" => 1 << 30,
                    _ => return unsupported(format!("-size {text}")),
                };
                let (sign, number) = signed(digits)?;
                Test::Size(sign, number, unit)
            }
            "-mtime" | "-mmin" => {
                let (sign, number) = signed(&self.value(arg)?)?;
                Test::Age(sign, number, if arg == "-mmin" { 60 } else { 24 * 60 * 60 })
            }
            "-newer" => {
                let name = self.value(arg)?;
                match context
                    .path(&name)
                    .metadata()
                    .and_then(|meta| meta.modified())
                {
                    Ok(time) => Test::Newer(time),
                    Err(_) => return unsupported(format!("-newer {name}")),
                }
            }
            "-empty" => Test::Empty,
            "-true" => Test::Constant(true),
            "-false" => Test::Constant(false),
            "-prune" => Test::Prune,
            "-print" | "-print0" => {
                self.search.acts = true;
                Test::Print(if arg == "-print" { "\n" } else { "\0" })
            }
            "-delete" => {
                self.search.acts = true;
                self.search.depth = true;
                Test::Delete
            }
            "-quit" => Test::Quit,
            "-depth" => {
                self.search.depth = true;
                Test::Constant(true)
            }
            "-maxdepth" | "-mindepth" => {
                let Ok(depth) = self.value(arg)?.parse() else {
                    return unsupported("this depth");
                };
                if arg == "-maxdepth" {
                    self.search.most = Some(depth)
                } else {
                    self.search.least = depth
                }
                Test::Constant(true)
            }
            other => return unsupported(other),
        })
    }
}

pub(super) fn find(context: &mut Context<'_>, args: &[String]) -> Run {
    let split = args
        .iter()
        .position(|arg| (arg.starts_with('-') && arg.len() > 1) || arg == "(" || arg == "!")
        .unwrap_or(args.len());
    let (starts, rest) = args.split_at(split);
    let starts = if starts.is_empty() {
        vec![".".to_owned()]
    } else {
        starts.to_vec()
    };
    let mut parser = Parser {
        args: rest.iter().peekable(),
        search: Search::default(),
        open: 0,
    };
    let mut test = if rest.is_empty() {
        Test::Constant(true)
    } else {
        parser.any(context)?
    };
    if parser.args.next().is_some() || parser.open > 0 {
        return unsupported("this expression");
    }
    let mut search = parser.search;
    if !search.acts {
        test = Test::All(vec![test, Test::Print("\n")]);
    }
    for start in &starts {
        if !context.path(start).symlink_metadata().is_ok() && context.fallback {
            return unsupported(format!("'{start}', which does not exist"));
        }
    }
    let now = SystemTime::now();
    for start in &starts {
        let path = context.path(start);
        walk(context, &mut search, &test, start, &path, 0, now)?;
        if search.quit {
            break;
        }
    }
    Ok(search.status)
}

fn walk(
    context: &mut Context<'_>,
    search: &mut Search,
    test: &Test,
    shown: &str,
    path: &Path,
    depth: usize,
    now: SystemTime,
) -> Run<()> {
    context.check()?;
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) => {
            context.complain(format_args!("'{shown}': {}", reason(&error)))?;
            search.status = 1;
            return Ok(());
        }
    };
    let found = Found {
        shown,
        path,
        meta: &meta,
    };
    search.prune = false;
    if depth >= search.least && !search.depth {
        matches(context, search, test, &found, now)?;
    }
    let pruned = std::mem::take(&mut search.prune);
    if meta.is_dir() && !pruned && !search.quit && search.most.is_none_or(|most| depth < most) {
        match path.read_dir() {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let slash = if shown.ends_with('/') { "" } else { "/" };
                    let shown = format!("{shown}{slash}{}", name.to_string_lossy());
                    walk(context, search, test, &shown, &entry.path(), depth + 1, now)?;
                    if search.quit {
                        return Ok(());
                    }
                }
            }
            Err(error) => {
                context.complain(format_args!("'{shown}': {}", reason(&error)))?;
                search.status = 1;
            }
        }
    }
    if depth >= search.least && search.depth {
        matches(context, search, test, &found, now)?;
    }
    Ok(())
}

fn matches(
    context: &mut Context<'_>,
    search: &mut Search,
    test: &Test,
    found: &Found<'_>,
    now: SystemTime,
) -> Run<bool> {
    let compare = |sign: char, value: u64, number: u64| match sign {
        '+' => value > number,
        '-' => value < number,
        _ => value == number,
    };
    Ok(match test {
        Test::Name(glob) => {
            let trimmed = found.shown.trim_end_matches('/');
            let name = trimmed
                .rsplit('/')
                .next()
                .filter(|name| !name.is_empty())
                .unwrap_or("/");
            glob.is_match(name)
        }
        Test::Path(glob) => glob.is_match(found.shown),
        Test::Kind(kinds) => kinds.split(',').any(|kind| match kind {
            "f" => found.meta.is_file(),
            "d" => found.meta.is_dir(),
            _ => found.meta.is_symlink(),
        }),
        Test::Size(sign, number, unit) => compare(*sign, found.meta.len().div_ceil(*unit), *number),
        Test::Age(sign, number, unit) => {
            let Ok(modified) = found.meta.modified() else {
                return Ok(false);
            };
            let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
            compare(*sign, age.as_secs() / unit, *number)
        }
        Test::Newer(time) => found.meta.modified().is_ok_and(|modified| modified > *time),
        Test::Empty => {
            if found.meta.is_dir() {
                found
                    .path
                    .read_dir()
                    .is_ok_and(|mut entries| entries.next().is_none())
            } else {
                found.meta.is_file() && found.meta.len() == 0
            }
        }
        Test::Constant(value) => *value,
        Test::Prune => {
            search.prune = true;
            true
        }
        Test::Print(end) => {
            write!(context.out, "{}{end}", found.shown)?;
            true
        }
        Test::Delete => {
            if matches!(found.shown, "." | "..") {
                return Ok(true);
            }
            let removed = if found.meta.is_dir() {
                std::fs::remove_dir(found.path)
            } else {
                std::fs::remove_file(found.path)
            };
            if let Err(error) = removed {
                context.complain(format_args!(
                    "cannot delete '{}': {}",
                    found.shown,
                    reason(&error)
                ))?;
                search.status = 1;
                return Ok(false);
            }
            true
        }
        Test::Quit => {
            search.quit = true;
            true
        }
        Test::Not(test) => !matches(context, search, test, found, now)?,
        Test::All(tests) => {
            for test in tests {
                if search.quit || !matches(context, search, test, found, now)? {
                    return Ok(false);
                }
            }
            true
        }
        Test::Any(tests) => {
            for test in tests {
                if search.quit {
                    return Ok(false);
                }
                if matches(context, search, test, found, now)? {
                    return Ok(true);
                }
            }
            false
        }
    })
}
