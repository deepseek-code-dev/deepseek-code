//! Common shell commands that run in this process.
//!
//! The bundled coreutils read and write the standard streams and the working
//! directory of the whole process, so each of them runs in a process of its
//! own. That is slow on Windows and impossible on iOS. The commands here take
//! their streams and directory from the shell instead.
//!
//! They cover the usual options and print what the bundled versions print. One
//! that is asked for anything else says so before it reads or writes, and the
//! bundled version runs instead.
use std::cmp::Ordering;
use std::fs::{File, Metadata};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

mod files;
mod find;
mod list;
mod pattern;
mod search;
mod sort;
mod text;
mod time;
mod web;

/// Commands that always run here if they can.
const NAMES: &[&str] = &[
    "basename", "cat", "cp", "cut", "dirname", "find", "head", "ls", "mkdir", "mv", "rm", "rmdir",
    "sleep", "sort", "tail", "tee", "touch", "tr", "uniq", "wc",
];

/// Commands that computers have, so the versions here serve only where
/// programs are turned off.
const SPARE: &[&str] = &["curl", "date", "egrep", "fgrep", "grep", "sed", "seq"];

/// Whether [`run`] knows the command.
pub(super) fn has(name: &str) -> bool {
    NAMES.contains(&name) || crate::subprocess::off() && SPARE.contains(&name)
}

/// Every command there is where no program can be started.
pub(super) fn alone() -> impl Iterator<Item = &'static str> {
    NAMES.iter().chain(SPARE).copied()
}

/// What [`Context::memory`] is where another version can take over.
pub(super) const MEMORY: usize = 64 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;

/// How a command ended without an exit status of its own.
#[derive(Debug)]
pub(super) enum Stop {
    /// Nothing was read or written: another version has to run.
    Unsupported(String),
    /// The input is too large to hold. It is all in this file.
    TooLarge(File),
    /// The output is closed or cannot be written.
    Output(io::Error),
    /// The shell was told to end.
    Ended,
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Self::Output(error)
    }
}

type Run<T = u8> = Result<T, Stop>;

fn unsupported<T>(what: impl Into<String>) -> Run<T> {
    Err(Stop::Unsupported(what.into()))
}

/// Standard input. A regular file also has a position that later commands of
/// the script continue from.
pub(super) struct Stdin {
    pub read: Box<dyn Read>,
    pub file: Option<File>,
}

pub(super) struct Context<'a> {
    pub name: &'a str,
    pub cwd: &'a Path,
    pub stdin: Option<Stdin>,
    pub out: BufWriter<Box<dyn Write>>,
    pub err: Box<dyn Write>,
    pub ended: &'a dyn Fn() -> bool,
    /// Most input to hold in memory.
    pub memory: usize,
    /// Whether the bundled version can take over.
    pub fallback: bool,
    pub language: Language,
}

impl Context<'_> {
    /// Refuses to sort for a language this process was not started with.
    fn sortable(&self) -> Run<()> {
        if self.fallback && self.language == Language::Other {
            return unsupported("this language");
        }
        Ok(())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.cwd.join(name)
    }

    fn check(&self) -> Run<()> {
        if (self.ended)() {
            return Err(Stop::Ended);
        }
        Ok(())
    }

    /// Reports a problem in order with the output before it.
    fn complain(&mut self, message: impl std::fmt::Display) -> Run<()> {
        self.out.flush()?;
        let _ = writeln!(self.err, "{}: {message}", self.name);
        Ok(())
    }

    /// Refuses inputs that only a program of its own can read safely: devices
    /// and pipes can block, and closing a database drops SQLite's locks on it.
    fn readable(&self, names: &[String]) -> Run<()> {
        for name in names {
            if name == "-" {
                if self.stdin.is_none() {
                    return unsupported("a closed standard input");
                }
                continue;
            }
            let path = self.path(name);
            if let Ok(meta) = path.metadata() {
                if !meta.is_file() && !meta.is_dir() && !is_null(&path) {
                    return unsupported(format!("reading {name}"));
                }
            }
            if super::live_sqlite::in_use(&path) {
                return unsupported(format!("{name}, which {}", super::live_sqlite::REASON));
            }
        }
        Ok(())
    }

    fn open(&mut self, name: &str) -> io::Result<Input> {
        if name == "-" {
            // `cat - -` finds the second one at its end.
            return Ok(match self.stdin.take() {
                Some(stdin) => Input {
                    read: stdin.read,
                    stdin: stdin.file,
                    named: None,
                    meta: None,
                },
                None => Input {
                    read: Box::new(io::empty()),
                    stdin: None,
                    named: None,
                    meta: None,
                },
            });
        }
        let file = File::open(self.path(name))?;
        let meta = file.metadata()?;
        let named = file.try_clone().ok();
        Ok(Input {
            read: Box::new(file),
            stdin: None,
            named,
            meta: Some(meta),
        })
    }

    /// Reads up to `limit` bytes, or moves everything into a file.
    fn read_all(&self, input: &mut Input, data: &mut Vec<u8>, limit: usize) -> Run<io::Result<()>> {
        let mut chunk = vec![0; CHUNK];
        loop {
            self.check()?;
            let count = match input.read(&mut chunk) {
                Ok(0) => return Ok(Ok(())),
                Ok(count) => count,
                Err(error) => return Ok(Err(error)),
            };
            data.extend_from_slice(&chunk[..count]);
            if data.len() <= limit {
                continue;
            }
            let mut file = tempfile::tempfile()?;
            file.write_all(data)?;
            loop {
                self.check()?;
                match input.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(count) => file.write_all(&chunk[..count])?,
                    Err(error) => return Ok(Err(error)),
                }
            }
            io::Seek::rewind(&mut file)?;
            return Err(Stop::TooLarge(file));
        }
    }

    fn compare(&self, a: &[u8], b: &[u8]) -> Ordering {
        if self.language == Language::Collated {
            uucore::i18n::collator::locale_cmp(a, b)
        } else {
            a.cmp(b)
        }
    }
}

/// The rules names and lines sort by.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Language {
    /// By bytes.
    Plain,
    /// As in the language of this process.
    Collated,
    /// In one that only a process of its own can use.
    Other,
}

/// Variables that change what `ls` prints, which only the bundled version follows.
pub(super) const LIST_STYLES: [&str; 5] =
    ["QUOTING_STYLE", "TIME_STYLE", "LS_BLOCK_SIZE", "BLOCK_SIZE", "BLOCKSIZE"];

/// The language a command run with these variables has.
pub(super) fn language(variable: impl Fn(&str) -> Option<String>) -> Language {
    use uucore::i18n::{collator, get_locale_encoding, UEncoding};
    let locale = |variable: &dyn Fn(&str) -> Option<String>| {
        ["LC_ALL", "LC_COLLATE", "LANG"]
            .into_iter()
            .filter_map(variable)
            .find(|value| !value.is_empty())
            .unwrap_or_default()
    };
    static OWN: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        collator::init_locale_collation();
        collator::should_use_locale_collation() && get_locale_encoding() == UEncoding::Utf8
    });
    let wanted = locale(&variable);
    if matches!(wanted.split('.').next(), Some("" | "C" | "POSIX")) {
        Language::Plain
    } else if wanted != locale(&|name| std::env::var(name).ok()) {
        Language::Other
    } else if *OWN {
        Language::Collated
    } else {
        Language::Plain
    }
}

struct Input {
    read: Box<dyn Read>,
    /// Set for a standard input that is a file.
    stdin: Option<File>,
    /// The same open file as `read`, for one opened by name.
    named: Option<File>,
    meta: Option<Metadata>,
}

impl Input {
    /// Gives back bytes that were read ahead, for the next command to read.
    fn unread(&mut self, count: usize) {
        if let (Some(file), Ok(count)) = (&mut self.stdin, i64::try_from(count)) {
            let _ = io::Seek::seek(file, io::SeekFrom::Current(-count));
        }
    }
}

impl Read for Input {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.read.read(buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }
}

fn is_null(path: &Path) -> bool {
    path == Path::new("/dev/null")
}

/// The system's words for an error, without Rust's error number.
pub(super) fn reason(error: &io::Error) -> String {
    let text = error.to_string();
    match text.find(" (os error ") {
        Some(end) => text[..end].to_owned(),
        None => text,
    }
}

/// Options of a command, in order, and the other arguments.
struct Parsed {
    options: Vec<(char, String)>,
    operands: Vec<String>,
}

impl Parsed {
    fn has(&self, option: char) -> bool {
        self.options.iter().any(|(found, _)| *found == option)
    }

    fn value(&self, option: char) -> Option<&str> {
        self.options
            .iter()
            .rev()
            .find(|(found, _)| *found == option)
            .map(|(_, value)| value.as_str())
    }

    /// The option among `these` that was given last.
    fn last(&self, these: &str) -> Option<char> {
        self.options
            .iter()
            .rev()
            .map(|(found, _)| *found)
            .find(|found| these.contains(*found))
    }

    /// The operands, or standard input without any.
    fn inputs(&self) -> Vec<String> {
        if self.operands.is_empty() {
            return vec!["-".into()];
        }
        self.operands.clone()
    }
}

/// `spec` lists the short options, each followed by `:` if it takes a value.
/// Long options stand for a short one.
fn parse(args: &[String], spec: &str, long: &[(&str, char)]) -> Run<Parsed> {
    let kind = |option: char| {
        let at = spec.find(option).filter(|_| option != ':')?;
        Some(spec[at + option.len_utf8()..].starts_with(':'))
    };
    let mut parsed = Parsed {
        options: Vec::new(),
        operands: Vec::new(),
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            parsed.operands.extend(args.cloned());
            break;
        }
        if let Some(name) = arg.strip_prefix("--") {
            let (name, value) = match name.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (name, None),
            };
            let Some((_, option)) = long.iter().find(|(known, _)| *known == name) else {
                return unsupported(format!("option {arg}"));
            };
            let value = match (kind(*option) == Some(true), value) {
                (true, Some(value)) => value,
                (true, None) => match args.next() {
                    Some(value) => value.clone(),
                    None => return unsupported(format!("option {arg} without a value")),
                },
                (false, None) => String::new(),
                (false, Some(_)) => return unsupported(format!("option {arg}")),
            };
            parsed.options.push((*option, value));
            continue;
        }
        let Some(flags) = arg.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            parsed.operands.push(arg.clone());
            continue;
        };
        for (at, option) in flags.char_indices() {
            match kind(option) {
                None => return unsupported(format!("option -{option}")),
                Some(false) => parsed.options.push((option, String::new())),
                Some(true) => {
                    let rest = &flags[at + option.len_utf8()..];
                    let value = if rest.is_empty() {
                        match args.next() {
                            Some(value) => value.clone(),
                            None => {
                                return unsupported(format!("option -{option} without a value"))
                            }
                        }
                    } else {
                        rest.to_owned()
                    };
                    parsed.options.push((option, value));
                    break;
                }
            }
        }
    }
    Ok(parsed)
}

/// Runs a command that [`has`] knows. Everything it wrote is out when it returns.
pub(super) fn run(context: &mut Context<'_>, args: &[String]) -> Run {
    let status = match context.name {
        "basename" => files::basename(context, args),
        "cat" => text::cat(context, args),
        "cp" => files::cp(context, args),
        "curl" => web::curl(context, args),
        "cut" => text::cut(context, args),
        "date" => time::date(context, args),
        "dirname" => files::dirname(context, args),
        "egrep" => search::grep(context, &[&["-E".to_owned()], args].concat()),
        "fgrep" => search::grep(context, &[&["-F".to_owned()], args].concat()),
        "find" => find::find(context, args),
        "grep" => search::grep(context, args),
        "head" => text::head(context, args),
        "ls" => list::ls(context, args),
        "mkdir" => files::mkdir(context, args),
        "mv" => files::mv(context, args),
        "rm" => files::rm(context, args),
        "rmdir" => files::rmdir(context, args),
        "sed" => search::sed(context, args),
        "seq" => time::seq(context, args),
        "sleep" => time::sleep(context, args),
        "sort" => sort::sort(context, args),
        "tail" => text::tail(context, args),
        "tee" => text::tee(context, args),
        "touch" => files::touch(context, args),
        "tr" => text::tr(context, args),
        "uniq" => text::uniq(context, args),
        "wc" => text::wc(context, args),
        name => unsupported(name),
    }?;
    context.out.flush()?;
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(cwd: &Path, args: &[&str]) -> bool {
        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
        let mut context = Context {
            name: &args[0],
            cwd,
            stdin: Some(Stdin {
                read: Box::new(io::empty()),
                file: None,
            }),
            out: BufWriter::new(Box::new(io::sink())),
            err: Box::new(io::sink()),
            ended: &|| false,
            memory: MEMORY,
            fallback: true,
            language: Language::Plain,
        };
        matches!(run(&mut context, &args[1..]), Err(Stop::Unsupported(_)))
    }

    /// Closing a second handle to a database in use would drop SQLite's locks.
    #[test]
    fn databases_in_use_are_left_to_another_process() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db = rusqlite::Connection::open(root.join("live.db")).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x);")
            .unwrap();
        std::fs::create_dir(root.join("d")).unwrap();
        std::fs::write(root.join("plain"), "x\n").unwrap();
        for args in [
            &["cat", "live.db"][..],
            &["head", "-c1", "live.db"],
            &["tail", "live.db"],
            &["wc", "plain", "live.db"],
            &["sort", "live.db"],
            &["sort", "-o", "live.db", "plain"],
            &["uniq", "live.db"],
            &["cut", "-c1", "live.db"],
            &["tee", "live.db"],
            &["touch", "live.db"],
            &["cp", "live.db", "copy"],
            &["cp", "plain", "live.db"],
            &["cp", "live.db", "d"],
        ] {
            assert!(refused(root, args), "{args:?}");
        }
        assert!(!refused(root, &["cat", "plain"]));
        assert!(!root.join("copy").exists());
    }

    /// The bundled version starts over, so nothing may have changed by then.
    #[test]
    fn refused_commands_change_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("d")).unwrap();
        std::fs::write(root.join("a"), "a").unwrap();
        for args in [
            &["cp", "--sparse=never", "a", "b"][..],
            &["cp", "a", "a"],
            &["cp", "a", "d", "new"],
            &["mv", "a", "a"],
            &["mv", "d", "d/x"],
            &["rm", "-i", "a"],
            &["rm", "-r", "a", "."],
            &["rm", "-rf", "a", "/"],
            &["mkdir", "-m", "700", "n"],
            &["touch", "-t", "202001010000", "a"],
            &["find", ".", "-delete", "-exec", "true", ";"],
            &["tee", "b", "-"],
        ] {
            assert!(refused(root, args), "{args:?}");
            let mut names: Vec<_> = root
                .read_dir()
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            names.sort();
            assert_eq!(names, ["a", "d"], "{args:?}");
        }
    }
}
