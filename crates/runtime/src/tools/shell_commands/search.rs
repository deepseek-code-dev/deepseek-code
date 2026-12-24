//! `grep` and `sed`. Computers have their own, so these serve only where
//! programs are turned off.
use super::*;
use regex::bytes::Regex;
use std::collections::VecDeque;

struct Grep {
    pattern: Regex,
    invert: bool,
    show: Show,
    number: bool,
    names: bool,
    most: u64,
    before: usize,
    after: usize,
    text: bool,
    quiet_errors: bool,
    context: bool,
    printed: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Show {
    Lines,
    Matches,
    Count,
    With,
    Without,
    Nothing,
}

const GREP: &str = "nivclLorRwxFEGPqshHe:f:A:B:C:m:aIzV";

pub(super) fn grep(context: &mut Context<'_>, args: &[String]) -> Run {
    // `-3` is `-C 3`, and the values of repeated long options have to stay apart.
    let mut globs = (Vec::new(), Vec::new(), Vec::new());
    let mut rest = Vec::new();
    let mut open = true;
    for arg in args {
        open &= arg != "--";
        let value = |name: &str| arg.strip_prefix(name).map(str::to_owned).filter(|_| open);
        if let Some(glob) = value("--include=") {
            globs.0.push(glob);
        } else if let Some(glob) = value("--exclude=") {
            globs.1.push(glob);
        } else if let Some(glob) = value("--exclude-dir=") {
            globs.2.push(glob);
        } else if value("--color").is_some() || value("--colour").is_some() {
        } else if let Some(count) = value("-")
            .filter(|text| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
        {
            rest.push(format!("-C{count}"));
        } else {
            rest.push(arg.clone());
        }
    }
    let parsed = parse(
        &rest,
        GREP,
        &[
            ("line-number", 'n'),
            ("ignore-case", 'i'),
            ("invert-match", 'v'),
            ("count", 'c'),
            ("files-with-matches", 'l'),
            ("files-without-match", 'L'),
            ("only-matching", 'o'),
            ("recursive", 'r'),
            ("word-regexp", 'w'),
            ("line-regexp", 'x'),
            ("fixed-strings", 'F'),
            ("extended-regexp", 'E'),
            ("basic-regexp", 'G'),
            ("perl-regexp", 'P'),
            ("quiet", 'q'),
            ("silent", 'q'),
            ("no-messages", 's'),
            ("no-filename", 'h'),
            ("with-filename", 'H'),
            ("regexp", 'e'),
            ("after-context", 'A'),
            ("before-context", 'B'),
            ("context", 'C'),
            ("max-count", 'm'),
            ("text", 'a'),
        ],
    )?;
    for option in ['f', 'z', 'V'] {
        if parsed.has(option) {
            return unsupported(format!("option -{option}"));
        }
    }
    let mut names = parsed.operands.clone();
    let mut patterns: Vec<String> = parsed
        .options
        .iter()
        .filter(|(option, _)| *option == 'e')
        .map(|(_, text)| text.clone())
        .collect();
    if patterns.is_empty() {
        if names.is_empty() {
            return unsupported("no pattern");
        }
        patterns.push(names.remove(0));
    }
    let recursive = parsed.has('r') || parsed.has('R');
    if names.is_empty() {
        names.push(if recursive { "." } else { "-" }.into());
    }
    context.readable(&names)?;
    let number = |option: char| -> Run<Option<usize>> {
        match parsed.value(option).map(str::parse) {
            None => Ok(None),
            Some(Ok(number)) => Ok(Some(number)),
            Some(Err(_)) => unsupported(format!("this value for -{option}")),
        }
    };
    let around = number('C')?.unwrap_or(0);
    let mut grep = Grep {
        pattern: pattern::any(
            &patterns,
            parsed.last("FEGP").unwrap_or('G'),
            parsed.has('i'),
            parsed.has('w'),
            parsed.has('x'),
        )?,
        invert: parsed.has('v'),
        show: match () {
            () if parsed.has('q') => Show::Nothing,
            () if parsed.has('l') || parsed.has('L') => {
                if parsed.last("lL") == Some('l') {
                    Show::With
                } else {
                    Show::Without
                }
            }
            () if parsed.has('c') => Show::Count,
            () if parsed.has('o') => Show::Matches,
            () => Show::Lines,
        },
        number: parsed.has('n'),
        names: match parsed.last("hH") {
            Some(option) => option == 'H',
            None => {
                names.len() > 1 || recursive && names.iter().any(|name| context.path(name).is_dir())
            }
        },
        most: number('m')?.map_or(u64::MAX, |most| most as u64),
        before: number('B')?.unwrap_or(around),
        after: number('A')?.unwrap_or(around),
        text: parsed.has('a'),
        quiet_errors: parsed.has('s'),
        context: parsed.last("ABC").is_some(),
        printed: false,
    };
    let globs = (
        find::globs(&globs.0)?,
        find::globs(&globs.1)?,
        find::globs(&globs.2)?,
    );
    let mut found = false;
    let mut failed = false;
    let bare = parsed.operands.len() + usize::from(parsed.has('e')) == 1 && recursive;
    let mut queue: Vec<(String, bool)> = names.into_iter().rev().map(|name| (name, true)).collect();
    while let Some((name, given)) = queue.pop() {
        context.check()?;
        let path = context.path(&name);
        let last = name
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(&name)
            .to_owned();
        if name != "-" && path.is_dir() {
            if !recursive {
                if !grep.quiet_errors {
                    context.complain(format_args!("{name}: Is a directory"))?;
                }
                failed = true;
                continue;
            }
            if !given && globs.2.is_match(&last) {
                continue;
            }
            let mut below = match path.read_dir() {
                Ok(entries) => entries
                    .flatten()
                    // Links are followed only when given by name, or with -R.
                    .filter(|entry| {
                        parsed.has('R') || entry.file_type().is_ok_and(|kind| !kind.is_symlink())
                    })
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect::<Vec<_>>(),
                Err(error) => {
                    context.complain(format_args!("{name}: {}", reason(&error)))?;
                    failed = true;
                    continue;
                }
            };
            below.sort();
            let folder = if bare && name == "." {
                String::new()
            } else {
                format!("{}/", name.trim_end_matches('/'))
            };
            queue.extend(
                below
                    .into_iter()
                    .rev()
                    .map(|entry| (format!("{folder}{entry}"), false)),
            );
            continue;
        }
        if !globs.0.is_empty() && !globs.0.is_match(&last) || globs.1.is_match(&last) {
            continue;
        }
        // One found on the way that cannot be read safely is passed over.
        if !given && context.readable(&[name.clone()]).is_err() {
            continue;
        }
        let mut input = match context.open(&name) {
            Ok(input) => input,
            Err(error) => {
                if !grep.quiet_errors {
                    context.complain(format_args!("{name}: {}", reason(&error)))?;
                }
                failed = true;
                continue;
            }
        };
        let shown = if name == "-" {
            "(standard input)"
        } else {
            &name
        };
        found |= grep_file(context, &mut grep, &mut input, shown)?;
        if found && grep.show == Show::Nothing {
            return Ok(0);
        }
    }
    Ok(match (found, failed) {
        (_, true) => 2,
        (true, false) => 0,
        (false, false) => 1,
    })
}

fn grep_file(
    context: &mut Context<'_>,
    grep: &mut Grep,
    input: &mut Input,
    name: &str,
) -> Run<bool> {
    let mut count = 0u64;
    let mut line_number = 0u64;
    let mut held: VecDeque<(u64, Vec<u8>)> = VecDeque::new();
    let mut after = 0;
    let mut last_shown = 0u64;
    let mut binary = false;
    let head = |out: &mut dyn Write, number: u64, mark: char| -> io::Result<()> {
        if grep.names {
            write!(out, "{name}{mark}")?;
        }
        if grep.number {
            write!(out, "{number}{mark}")?;
        }
        Ok(())
    };
    let show = grep.show;
    let done = std::cell::Cell::new(false);
    let mut printed = grep.printed;
    let read = text::lines_until(context, input, &done, |context, line, _| {
        line_number += 1;
        binary |= !grep.text && line.contains(&0);
        let hit = count < grep.most && grep.pattern.is_match(line) != grep.invert;
        if !hit {
            if show == Show::Lines && after > 0 {
                after -= 1;
                last_shown = line_number;
                head(&mut context.out, line_number, '-')?;
                context.out.write_all(line)?;
                context.out.write_all(b"\n")?;
            } else if count >= grep.most {
                done.set(true);
            } else if show == Show::Lines && grep.before > 0 {
                if held.len() == grep.before {
                    held.pop_front();
                }
                held.push_back((line_number, line.to_vec()));
            }
            return Ok(());
        }
        count += 1;
        match show {
            Show::Nothing | Show::With | Show::Without => done.set(true),
            Show::Count => {}
            Show::Lines | Show::Matches if binary => done.set(true),
            Show::Matches if grep.invert => {}
            Show::Matches => {
                for part in grep.pattern.find_iter(line).filter(|part| !part.is_empty()) {
                    head(&mut context.out, line_number, ':')?;
                    context.out.write_all(part.as_bytes())?;
                    context.out.write_all(b"\n")?;
                }
            }
            Show::Lines => {
                let first = held.front().map_or(line_number, |(number, _)| *number);
                if grep.context && printed && (last_shown == 0 || first > last_shown + 1) {
                    context.out.write_all(b"--\n")?;
                }
                for (number, line) in held.drain(..) {
                    head(&mut context.out, number, '-')?;
                    context.out.write_all(&line)?;
                    context.out.write_all(b"\n")?;
                }
                head(&mut context.out, line_number, ':')?;
                context.out.write_all(line)?;
                context.out.write_all(b"\n")?;
                printed = true;
                last_shown = line_number;
                after = grep.after;
            }
        }
        if count >= grep.most && after == 0 {
            done.set(true);
        }
        Ok(())
    })?;
    grep.printed = printed;
    if let Err(error) = read {
        if !grep.quiet_errors {
            context.complain(format_args!("{name}: {}", reason(&error)))?;
        }
    }
    let hit = count > 0;
    match show {
        Show::With if hit => writeln!(context.out, "{name}")?,
        Show::Without if !hit => writeln!(context.out, "{name}")?,
        Show::Count if grep.names => writeln!(context.out, "{name}:{count}")?,
        Show::Count => writeln!(context.out, "{count}")?,
        Show::Lines | Show::Matches if hit && binary => {
            context.complain(format_args!("{name}: binary file matches"))?;
        }
        _ => {}
    }
    Ok(if show == Show::Without { !hit } else { hit })
}

enum Address {
    Line(u64),
    Last,
    Every(u64, u64),
    Match(Regex),
}

struct Command {
    from: Option<Address>,
    to: Option<Address>,
    /// `,+N` after the first address.
    more: Option<u64>,
    negate: bool,
    action: Action,
    /// The line that ends a range that is open.
    open: Option<u64>,
}

enum Action {
    Replace {
        pattern: Regex,
        with: Vec<Piece>,
        all: bool,
        nth: usize,
        print: bool,
    },
    Delete,
    Print,
    Quit(u8, bool),
    Number,
    Next,
    Append,
    Map(Vec<(char, char)>),
    After(String),
    Before(String),
    Change(String),
    /// Commands up to this one belong to the block.
    Block(usize),
}

enum Piece {
    Text(Vec<u8>),
    Group(usize),
}

struct Script<'a> {
    chars: Vec<char>,
    at: usize,
    extended: bool,
    commands: &'a mut Vec<Command>,
}

impl Script<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn take(&mut self, wanted: impl Fn(char) -> bool) -> bool {
        let found = self.peek().is_some_and(wanted);
        self.at += usize::from(found);
        found
    }

    fn blanks(&mut self) {
        while self.take(|char| char == ' ' || char == '\t') {}
    }

    fn number(&mut self) -> Option<u64> {
        let start = self.at;
        while self.take(|char| char.is_ascii_digit()) {}
        self.chars[start..self.at]
            .iter()
            .collect::<String>()
            .parse()
            .ok()
    }

    /// Text up to the delimiter, which `\` makes an ordinary character.
    fn until(&mut self, delimiter: char, pattern: bool) -> Run<String> {
        let mut text = String::new();
        let mut set = false;
        while let Some(char) = self.peek() {
            self.at += 1;
            match char {
                char if char == delimiter && !set => return Ok(text),
                '\\' if !set => {
                    let Some(next) = self.peek() else { break };
                    self.at += 1;
                    if next != delimiter || (pattern && "|(){}+?.*[]^$".contains(next)) {
                        text.push('\\');
                    }
                    text.push(next);
                }
                char => {
                    if pattern {
                        // A delimiter inside brackets is itself.
                        if char == '[' && !set {
                            set = true;
                            text.push(char);
                            if self.take(|char| char == '^') {
                                text.push('^');
                            }
                            if self.take(|char| char == ']') {
                                text.push(']');
                            }
                            continue;
                        }
                        set &= char != ']';
                    }
                    text.push(char);
                }
            }
        }
        unsupported("a script with an open expression")
    }

    fn address(&mut self) -> Run<Option<Address>> {
        Ok(Some(match self.peek() {
            Some('$') => {
                self.at += 1;
                Address::Last
            }
            Some(char) if char.is_ascii_digit() => {
                let line = self.number().unwrap_or(0);
                if self.take(|char| char == '~') {
                    Address::Every(line, self.number().unwrap_or(0))
                } else {
                    Address::Line(line)
                }
            }
            Some(char @ ('/' | '\\')) => {
                self.at += 1;
                let delimiter = match char {
                    '\\' => {
                        self.at += 1;
                        self.chars.get(self.at - 1).copied().unwrap_or('/')
                    }
                    char => char,
                };
                let text = self.until(delimiter, true)?;
                if text.is_empty() {
                    return unsupported("an empty pattern");
                }
                let ignore_case = self.take(|char| char == 'I');
                Address::Match(pattern::compile(&text, self.extended, ignore_case)?)
            }
            _ => return Ok(None),
        }))
    }

    /// The text of `a`, `i` and `c`: the rest of the line, or the next lines.
    fn text(&mut self) -> String {
        self.blanks();
        if self.take(|char| char == '\\') {
            self.blanks();
            self.take(|char| char == '\n');
        }
        let mut text = String::new();
        while let Some(char) = self.peek() {
            self.at += 1;
            match char {
                '\n' => break,
                '\\' => {
                    text.extend(self.peek());
                    self.at += 1;
                }
                char => text.push(char),
            }
        }
        text
    }

    fn commands(&mut self) -> Run<()> {
        let mut blocks = Vec::new();
        loop {
            while self.take(|char| char.is_whitespace() || char == ';') {}
            if self.peek() == Some('#') {
                while self.take(|char| char != '\n') {}
                continue;
            }
            if self.peek().is_none() {
                break;
            }
            let from = self.address()?;
            let (mut to, mut more) = (None, None);
            self.blanks();
            if from.is_some() && self.take(|char| char == ',') {
                self.blanks();
                if self.take(|char| char == '+') {
                    more = self.number();
                } else {
                    to = self.address()?;
                }
                if to.is_none() && more.is_none() || matches!(to, Some(Address::Every(..))) {
                    return unsupported("this address");
                }
            }
            self.blanks();
            let negate = self.take(|char| char == '!');
            self.blanks();
            let Some(name) = self.peek() else {
                return unsupported("an address without a command");
            };
            self.at += 1;
            let action = match name {
                '}' => {
                    let Some(block) = blocks.pop() else {
                        return unsupported("an extra }");
                    };
                    let end = self.commands.len();
                    let block: &mut Command = &mut self.commands[block];
                    block.action = Action::Block(end);
                    continue;
                }
                '{' => {
                    blocks.push(self.commands.len());
                    Action::Block(0)
                }
                's' => self.replace()?,
                'y' => self.map()?,
                'd' => Action::Delete,
                'p' => Action::Print,
                '=' => Action::Number,
                'n' => Action::Next,
                'N' => Action::Append,
                'q' | 'Q' => {
                    self.blanks();
                    Action::Quit(self.number().unwrap_or(0) as u8, name == 'q')
                }
                'a' => Action::After(self.text()),
                'i' => Action::Before(self.text()),
                'c' => Action::Change(self.text()),
                other => return unsupported(format!("the command {other}")),
            };
            let block = matches!(action, Action::Block(_));
            let text = matches!(
                action,
                Action::After(_) | Action::Before(_) | Action::Change(_)
            );
            self.commands.push(Command {
                from,
                to,
                more,
                negate,
                action,
                open: None,
            });
            self.blanks();
            if !block && !text && !matches!(self.peek(), None | Some(';' | '\n' | '}' | '#')) {
                return unsupported("text after a command");
            }
        }
        if !blocks.is_empty() {
            return unsupported("an open {");
        }
        Ok(())
    }

    fn replace(&mut self) -> Run<Action> {
        let Some(delimiter) = self.peek() else {
            return unsupported("s without a pattern");
        };
        self.at += 1;
        let pattern = self.until(delimiter, true)?;
        let with = self.until(delimiter, false)?;
        let (mut all, mut print, mut nth, mut ignore_case) = (false, false, 1, false);
        loop {
            match self.peek() {
                Some('g') => all = true,
                Some('p') => print = true,
                Some('i' | 'I') => ignore_case = true,
                Some(char) if char.is_ascii_digit() => {
                    nth = self.number().unwrap_or(1).max(1) as usize;
                    continue;
                }
                None | Some(';' | '\n' | '}' | ' ' | '\t' | '#') => break,
                Some(other) => return unsupported(format!("the flag {other} of s")),
            }
            self.at += 1;
        }
        if pattern.is_empty() {
            return unsupported("an empty pattern");
        }
        let pattern = pattern::compile(&pattern, self.extended, ignore_case)?;
        let mut pieces = Vec::new();
        let mut text = Vec::new();
        let mut chars = with.chars();
        while let Some(char) = chars.next() {
            let group = match char {
                '&' => 0,
                '\\' => match chars.next() {
                    Some(digit @ '0'..='9') => digit as usize - '0' as usize,
                    Some('n') => {
                        text.push(b'\n');
                        continue;
                    }
                    Some('t') => {
                        text.push(b'\t');
                        continue;
                    }
                    Some(char) if char.is_ascii_alphabetic() => {
                        return unsupported(format!("\\{char} in a replacement"));
                    }
                    Some(char) => {
                        text.extend(char.to_string().bytes());
                        continue;
                    }
                    None => return unsupported("a replacement ending in \\"),
                },
                char => {
                    text.extend(char.to_string().bytes());
                    continue;
                }
            };
            if group >= pattern.captures_len() {
                return unsupported(format!("the group \\{group}, which the pattern lacks"));
            }
            pieces.push(Piece::Text(std::mem::take(&mut text)));
            pieces.push(Piece::Group(group));
        }
        pieces.push(Piece::Text(text));
        Ok(Action::Replace {
            pattern,
            with: pieces,
            all,
            nth,
            print,
        })
    }

    fn map(&mut self) -> Run<Action> {
        let Some(delimiter) = self.peek() else {
            return unsupported("y without characters");
        };
        self.at += 1;
        let (from, to) = (self.until(delimiter, false)?, self.until(delimiter, false)?);
        if from.contains('\\') || to.contains('\\') || from.chars().count() != to.chars().count() {
            return unsupported("these characters of y");
        }
        Ok(Action::Map(from.chars().zip(to.chars()).collect()))
    }
}

fn substitute(
    line: &[u8],
    pattern: &Regex,
    with: &[Piece],
    all: bool,
    nth: usize,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut end = 0;
    for (at, found) in pattern.captures_iter(line).enumerate().skip(nth - 1) {
        if at >= nth && !all {
            break;
        }
        let whole = found.get(0)?;
        out.extend_from_slice(&line[end..whole.start()]);
        for piece in with {
            match piece {
                Piece::Text(text) => out.extend_from_slice(text),
                Piece::Group(group) => {
                    out.extend_from_slice(
                        found.get(*group).map_or(&[][..], |part| part.as_bytes()),
                    );
                }
            }
        }
        end = whole.end();
        if end == whole.start() && end == line.len() {
            break;
        }
    }
    if out.is_empty() && end == 0 && !pattern.is_match(line) {
        return None;
    }
    if pattern.find_iter(line).nth(nth - 1).is_none() {
        return None;
    }
    out.extend_from_slice(&line[end..]);
    Some(out)
}

impl Command {
    fn selects(&mut self, line: &[u8], number: u64, last: bool) -> bool {
        let is = |address: &Address| match address {
            Address::Line(wanted) => number == *wanted,
            Address::Last => last,
            Address::Every(first, 0) => number == *first,
            Address::Every(first, step) => number >= *first && (number - first) % step == 0,
            Address::Match(pattern) => pattern.is_match(line),
        };
        let selected = match (&self.from, &self.to, self.more) {
            (None, ..) => true,
            (Some(from), None, None) => is(from),
            (Some(from), to, more) => {
                if let Some(end) = self.open {
                    let ends = match to {
                        Some(Address::Line(_)) | None => number >= end,
                        Some(to) => is(to),
                    };
                    if ends {
                        self.open = None;
                    }
                    // A range whose last line has gone by was only one line.
                    !(matches!(to, Some(Address::Line(_))) && number > end)
                } else if is(from) || matches!((from, to), (Address::Line(0), _)) && number == 1 {
                    let end = match (to, more) {
                        (Some(Address::Line(end)), _) => *end,
                        (_, Some(more)) => number + more,
                        _ => u64::MAX,
                    };
                    if end > number && !(last && matches!(to, Some(Address::Last))) {
                        self.open = Some(end);
                    }
                    true
                } else {
                    false
                }
            }
        };
        selected != self.negate
    }
}

pub(super) fn sed(context: &mut Context<'_>, args: &[String]) -> Run {
    // `-i.bak` keeps a copy; its value is never a separate argument.
    let mut suffix = None;
    let mut rest = Vec::new();
    for arg in args {
        match arg
            .strip_prefix("-i")
            .or_else(|| arg.strip_prefix("--in-place"))
        {
            Some(text) => suffix = Some(text.trim_start_matches('=').to_owned()),
            None => rest.push(arg.clone()),
        }
    }
    let parsed = parse(
        &rest,
        "nErse:",
        &[
            ("quiet", 'n'),
            ("silent", 'n'),
            ("regexp-extended", 'E'),
            ("expression", 'e'),
            ("separate", 's'),
        ],
    )?;
    let mut names = parsed.operands.clone();
    let mut script: Vec<&str> = parsed
        .options
        .iter()
        .filter(|(option, _)| *option == 'e')
        .map(|(_, text)| text.as_str())
        .collect();
    let first;
    if script.is_empty() {
        if names.is_empty() {
            return unsupported("no script");
        }
        first = names.remove(0);
        script.push(&first);
    }
    let mut commands = Vec::new();
    Script {
        chars: script.join("\n").chars().collect(),
        at: 0,
        extended: parsed.has('E') || parsed.has('r'),
        commands: &mut commands,
    }
    .commands()?;
    if names.is_empty() {
        if suffix.is_some() {
            return unsupported("-i without files");
        }
        names.push("-".into());
    }
    context.readable(&names)?;
    let mut status = 0;
    let mut lines: Vec<(Vec<u8>, bool)> = Vec::new();
    let mut groups = Vec::new();
    for name in names {
        let mut data = Vec::new();
        let read = match context.open(&name) {
            Ok(input) if input.meta.as_ref().is_some_and(Metadata::is_dir) => {
                context.complain(format_args!("couldn't edit {name}: not a regular file"))?;
                status = 4;
                continue;
            }
            Ok(mut input) => context.read_all(&mut input, &mut data, context.memory)?,
            Err(error) => Err(error),
        };
        if let Err(error) = read {
            context.complain(format_args!("can't read {name}: {}", reason(&error)))?;
            status = 2;
            continue;
        }
        let own = data.split_inclusive(|byte| *byte == b'\n').map(|line| {
            match line.strip_suffix(b"\n") {
                Some(line) => (line.to_vec(), true),
                None => (line.to_vec(), false),
            }
        });
        if suffix.is_some() || parsed.has('s') {
            groups.push((Some(name), own.collect()));
        } else {
            // A file without a newline at its end gets one if more follows.
            if let Some(last) = lines.last_mut() {
                last.1 = true;
            }
            lines.extend(own);
        }
    }
    if groups.is_empty() {
        groups.push((None, lines));
    }
    for (name, lines) in groups {
        commands.iter_mut().for_each(|command| command.open = None);
        let Some((suffix, name)) = suffix.as_ref().zip(name) else {
            let mut out = Vec::new();
            let end = edit(context, &mut commands, &lines, parsed.has('n'), &mut out)?;
            context.out.write_all(&out)?;
            if let Some(code) = end {
                return Ok(code);
            }
            continue;
        };
        let mut out = Vec::new();
        let end = edit(context, &mut commands, &lines, parsed.has('n'), &mut out)?;
        let path = context.path(&name);
        let saved = if suffix.is_empty() {
            Ok(0)
        } else {
            std::fs::copy(&path, context.path(&format!("{name}{suffix}")))
        };
        if let Err(error) = saved.and_then(|_| std::fs::write(&path, &out)) {
            context.complain(format_args!("couldn't write {name}: {}", reason(&error)))?;
            return Ok(4);
        }
        if let Some(code) = end {
            return Ok(code);
        }
    }
    Ok(status)
}

/// Applies the script to all lines. Returns the status `q` gave.
fn edit(
    context: &Context<'_>,
    commands: &mut [Command],
    lines: &[(Vec<u8>, bool)],
    quiet: bool,
    out: &mut Vec<u8>,
) -> Run<Option<u8>> {
    let mut index = 0;
    // Only the very last line may lack its newline.
    let put = |out: &mut Vec<u8>, line: &[u8], index: usize| {
        out.extend_from_slice(line);
        if lines.get(index).is_none_or(|(_, ended)| *ended) {
            out.push(b'\n');
        }
    };
    while index < lines.len() {
        if index % 1024 == 0 {
            context.check()?;
        }
        let mut line = lines[index].0.clone();
        let mut after: Vec<String> = Vec::new();
        let mut quit = None;
        let mut print = !quiet;
        let mut at = 0;
        while at < commands.len() {
            let command = &mut commands[at];
            at += 1;
            let selected = command.selects(&line, index as u64 + 1, index + 1 == lines.len());
            match &command.action {
                Action::Block(end) => {
                    if !selected {
                        at = *end;
                    }
                }
                _ if !selected => {}
                Action::Replace {
                    pattern,
                    with,
                    all,
                    nth,
                    print,
                } => {
                    if let Some(changed) = substitute(&line, pattern, with, *all, *nth) {
                        line = changed;
                        if *print {
                            put(out, &line, index);
                        }
                    }
                }
                Action::Delete => {
                    print = false;
                    break;
                }
                Action::Print => put(out, &line, index),
                Action::Quit(code, show) => {
                    quit = Some(*code);
                    print &= *show;
                    break;
                }
                Action::Number => out.extend_from_slice(format!("{}\n", index + 1).as_bytes()),
                Action::Next => {
                    if index + 1 == lines.len() {
                        break;
                    }
                    if !quiet {
                        put(out, &line, index);
                    }
                    for text in after.drain(..) {
                        out.extend_from_slice(text.as_bytes());
                        out.push(b'\n');
                    }
                    index += 1;
                    line.clone_from(&lines[index].0);
                }
                Action::Append => {
                    if index + 1 == lines.len() {
                        break;
                    }
                    index += 1;
                    line.push(b'\n');
                    line.extend_from_slice(&lines[index].0);
                }
                Action::Map(map) => {
                    let text = String::from_utf8_lossy(&line);
                    let changed: String = text
                        .chars()
                        .map(|char| {
                            map.iter()
                                .find(|(from, _)| *from == char)
                                .map_or(char, |(_, to)| *to)
                        })
                        .collect();
                    line = changed.into_bytes();
                }
                Action::After(text) => after.push(text.clone()),
                Action::Before(text) => {
                    out.extend_from_slice(text.as_bytes());
                    out.push(b'\n');
                }
                Action::Change(text) => {
                    // A range is replaced once, at its end.
                    if command.open.is_none() || command.negate {
                        out.extend_from_slice(text.as_bytes());
                        out.push(b'\n');
                    }
                    print = false;
                    break;
                }
            }
        }
        if print {
            put(out, &line, index);
        }
        for text in after {
            if out.last().is_some_and(|byte| *byte != b'\n') {
                out.push(b'\n');
            }
            out.extend_from_slice(text.as_bytes());
            out.push(b'\n');
        }
        if quit.is_some() {
            return Ok(quit);
        }
        index += 1;
    }
    Ok(None)
}
