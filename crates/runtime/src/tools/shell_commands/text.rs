//! Commands that read text and write some of it.
use super::*;
use std::collections::VecDeque;
use std::io::{Seek, SeekFrom};

/// Calls `each` with every line, without its newline and whether it had one.
fn lines(
    context: &mut Context<'_>,
    input: &mut Input,
    each: impl FnMut(&mut Context<'_>, &[u8], bool) -> Run<()>,
) -> Run<io::Result<()>> {
    lines_until(context, input, &std::cell::Cell::new(false), each)
}

/// As [`lines`], until `each` sets `done`.
pub(super) fn lines_until(
    context: &mut Context<'_>,
    input: &mut Input,
    done: &std::cell::Cell<bool>,
    mut each: impl FnMut(&mut Context<'_>, &[u8], bool) -> Run<()>,
) -> Run<io::Result<()>> {
    let mut chunk = vec![0; CHUNK];
    let mut rest: Vec<u8> = Vec::new();
    loop {
        context.check()?;
        let count = match input.read(&mut chunk) {
            Ok(count) => count,
            Err(error) => return Ok(Err(error)),
        };
        if count == 0 {
            if !rest.is_empty() {
                each(context, &rest, false)?;
            }
            return Ok(Ok(()));
        }
        let mut data = &chunk[..count];
        while let Some(end) = memchr(data) {
            if rest.is_empty() {
                each(context, &data[..end], true)?;
            } else {
                rest.extend_from_slice(&data[..end]);
                each(context, &rest, true)?;
                rest.clear();
            }
            data = &data[end + 1..];
            if done.get() {
                input.unread(data.len());
                return Ok(Ok(()));
            }
        }
        rest.extend_from_slice(data);
    }
}

fn memchr(data: &[u8]) -> Option<usize> {
    data.iter().position(|byte| *byte == b'\n')
}

pub(super) fn cat(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(
        args,
        "nbsETAvetu",
        &[
            ("number", 'n'),
            ("number-nonblank", 'b'),
            ("squeeze-blank", 's'),
            ("show-ends", 'E'),
            ("show-tabs", 'T'),
            ("show-all", 'A'),
            ("show-nonprinting", 'v'),
        ],
    )?;
    let has = |options: &str| options.chars().any(|option| parsed.has(option));
    let (ends, tabs, visible) = (has("EAe"), has("TAt"), has("vAet"));
    let nonblank = parsed.has('b');
    let number = nonblank || parsed.has('n');
    let squeeze = parsed.has('s');
    let inputs = parsed.inputs();
    context.readable(&inputs)?;
    let mut status = 0;
    let mut count = 0u64;
    let mut blank = false;
    let mut open_line = false;
    for name in &inputs {
        let mut input = match context.open(name) {
            Ok(input) if input.meta.as_ref().is_some_and(Metadata::is_dir) => {
                context.complain(format_args!("{name}: Is a directory"))?;
                status = 1;
                continue;
            }
            Ok(input) => input,
            Err(error) => {
                context.complain(format_args!("{name}: {}", reason(&error)))?;
                status = 1;
                continue;
            }
        };
        let read = if ends || tabs || visible || number || squeeze {
            lines(context, &mut input, |context, line, ended| {
                if !open_line {
                    let empty = line.is_empty() && ended;
                    if squeeze && empty && blank {
                        return Ok(());
                    }
                    blank = empty;
                    if number && !(nonblank && empty) {
                        count += 1;
                        write!(context.out, "{count:6}\t")?;
                    }
                }
                open_line = !ended;
                if tabs || visible {
                    show(&mut context.out, line, tabs, visible)?;
                } else {
                    context.out.write_all(line)?;
                }
                if ended {
                    context.out.write_all(if ends { b"$\n" } else { b"\n" })?;
                }
                Ok(())
            })?
        } else {
            let mut chunk = vec![0; CHUNK];
            loop {
                context.check()?;
                match input.read(&mut chunk) {
                    Ok(0) => break Ok(()),
                    Ok(count) => context.out.write_all(&chunk[..count])?,
                    Err(error) => break Err(error),
                }
                // The next read may wait, so what is here has to be seen now.
                context.out.flush()?;
            }
        };
        if let Err(error) = read {
            context.complain(format_args!("{name}: {}", reason(&error)))?;
            status = 1;
        }
    }
    Ok(status)
}

/// Writes control and high bytes the way `cat -v` does.
fn show(out: &mut impl Write, line: &[u8], tabs: bool, visible: bool) -> io::Result<()> {
    for &byte in line {
        match byte {
            b'\t' if tabs => out.write_all(b"^I")?,
            b'\t' => out.write_all(b"\t")?,
            _ if !visible => out.write_all(&[byte])?,
            _ => {
                let mut low = byte;
                if low >= 128 {
                    out.write_all(b"M-")?;
                    low -= 128;
                }
                match low {
                    0..32 => out.write_all(&[b'^', low + 64])?,
                    127 => out.write_all(b"^?")?,
                    _ => out.write_all(&[low])?,
                }
            }
        }
    }
    Ok(())
}

/// Turns the old `-20` into `-n 20`.
fn old_count(args: &[String]) -> Vec<String> {
    let mut args = args.to_vec();
    if let Some(first) = args.first_mut() {
        if first.len() > 1
            && first[1..].bytes().all(|byte| byte.is_ascii_digit())
            && first.starts_with('-')
        {
            *first = format!("-n{}", &first[1..]);
        }
    }
    args
}

struct Part {
    count: u64,
    sign: Option<char>,
    bytes: bool,
}

fn part(parsed: &Parsed) -> Run<Part> {
    let (bytes, text) = match parsed.last("nc") {
        Some(option) => (option == 'c', parsed.value(option).unwrap_or_default()),
        None => (false, "10"),
    };
    let sign = text.chars().next().filter(|sign| "+-".contains(*sign));
    let digits = &text[sign.map_or(0, char::len_utf8)..];
    match digits.parse() {
        Ok(count) if digits.bytes().all(|byte| byte.is_ascii_digit()) => {
            Ok(Part { count, sign, bytes })
        }
        _ => unsupported(format!("a count of {text}")),
    }
}

const PART_OPTIONS: &[(&str, char)] = &[
    ("lines", 'n'),
    ("bytes", 'c'),
    ("quiet", 'q'),
    ("silent", 'q'),
    ("verbose", 'v'),
];

/// Runs `each` for every input under the `==> name <==` headers of head and tail.
fn parts(
    context: &mut Context<'_>,
    parsed: &Parsed,
    mut each: impl FnMut(&mut Context<'_>, &mut Input) -> Run<io::Result<()>>,
) -> Run {
    let inputs = parsed.inputs();
    context.readable(&inputs)?;
    for name in &inputs {
        if context.path(name).is_dir() && name != "-" {
            return unsupported(format!("the directory {name}"));
        }
    }
    let headers = match parsed.last("qv") {
        Some(option) => option == 'v',
        None => inputs.len() > 1,
    };
    let mut status = 0;
    let mut first = true;
    for name in &inputs {
        let mut input = match context.open(name) {
            Ok(input) => input,
            Err(error) => {
                context.complain(format_args!(
                    "cannot open '{name}' for reading: {}",
                    reason(&error)
                ))?;
                status = 1;
                continue;
            }
        };
        if headers {
            let shown = if name == "-" { "standard input" } else { name };
            writeln!(
                context.out,
                "{}==> {shown} <==",
                if first { "" } else { "\n" }
            )?;
            first = false;
        }
        if let Err(error) = each(context, &mut input)? {
            context.complain(format_args!("error reading '{name}': {}", reason(&error)))?;
            status = 1;
        }
    }
    Ok(status)
}

pub(super) fn head(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(&old_count(args), "n:c:qv", PART_OPTIONS)?;
    let part = part(&parsed)?;
    if part.sign == Some('+') || (part.sign.is_some() && part.bytes) {
        return unsupported("this count");
    }
    parts(context, &parsed, |context, input| {
        if part.sign.is_some() {
            // All but the last lines: hold that many back.
            let mut held: VecDeque<(Vec<u8>, bool)> = VecDeque::new();
            return lines(context, input, |context, line, ended| {
                held.push_back((line.to_vec(), ended));
                if held.len() as u64 > part.count {
                    if let Some((line, ended)) = held.pop_front() {
                        context.out.write_all(&line)?;
                        if ended {
                            context.out.write_all(b"\n")?;
                        }
                    }
                }
                Ok(())
            });
        }
        let mut left = part.count;
        let mut chunk = vec![0; CHUNK];
        while left > 0 {
            context.check()?;
            let count = match input.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => count,
                Err(error) => return Ok(Err(error)),
            };
            let mut used = 0;
            if part.bytes {
                used = usize::try_from(left).unwrap_or(usize::MAX).min(count);
                left -= used as u64;
            } else {
                while left > 0 && used < count {
                    match memchr(&chunk[used..count]) {
                        Some(end) => {
                            used += end + 1;
                            left -= 1;
                        }
                        None => used = count,
                    }
                }
            }
            context.out.write_all(&chunk[..used])?;
            context.out.flush()?;
            input.unread(count - used);
        }
        Ok(Ok(()))
    })
}

pub(super) fn tail(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(&old_count(args), "n:c:qv", PART_OPTIONS)?;
    let part = part(&parsed)?;
    parts(context, &parsed, |context, input| {
        if part.sign == Some('+') {
            return skip(context, input, part.count.saturating_sub(1), part.bytes);
        }
        if part.count == 0 {
            return Ok(Ok(()));
        }
        // The end of a file is found without reading the rest.
        if let Some(meta) = input
            .meta
            .as_ref()
            .filter(|meta| meta.is_file() && meta.len() > 0)
        {
            let len = meta.len();
            if let Err(error) = seek_tail(input, len, &part) {
                return Ok(Err(error));
            }
            return copy(context, input);
        }
        let mut kept: VecDeque<u8> = VecDeque::new();
        let mut newlines = 0u64;
        let mut chunk = vec![0; CHUNK];
        loop {
            context.check()?;
            let count = match input.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => count,
                Err(error) => return Ok(Err(error)),
            };
            kept.extend(&chunk[..count]);
            if part.bytes {
                let extra = (kept.len() as u64).saturating_sub(part.count) as usize;
                kept.drain(..extra);
                continue;
            }
            newlines += chunk[..count].iter().filter(|byte| **byte == b'\n').count() as u64;
            // A last line without a newline counts too, so one more is kept.
            while newlines > part.count {
                let Some(end) = kept.iter().position(|byte| *byte == b'\n') else {
                    break;
                };
                kept.drain(..=end);
                newlines -= 1;
            }
        }
        if !part.bytes && newlines == part.count && kept.back() != Some(&b'\n') {
            if let Some(end) = kept.iter().position(|byte| *byte == b'\n') {
                kept.drain(..=end);
            }
        }
        let (a, b) = kept.as_slices();
        context.out.write_all(a)?;
        context.out.write_all(b)?;
        Ok(Ok(()))
    })
}

fn copy(context: &mut Context<'_>, input: &mut Input) -> Run<io::Result<()>> {
    skip(context, input, 0, true)
}

fn skip(
    context: &mut Context<'_>,
    input: &mut Input,
    mut count: u64,
    bytes: bool,
) -> Run<io::Result<()>> {
    let mut chunk = vec![0; CHUNK];
    loop {
        context.check()?;
        let read = match input.read(&mut chunk) {
            Ok(0) => return Ok(Ok(())),
            Ok(read) => read,
            Err(error) => return Ok(Err(error)),
        };
        let mut from = 0;
        while count > 0 && from < read {
            if bytes {
                let step = usize::try_from(count)
                    .unwrap_or(usize::MAX)
                    .min(read - from);
                from += step;
                count -= step as u64;
            } else if let Some(end) = memchr(&chunk[from..read]) {
                from += end + 1;
                count -= 1;
            } else {
                from = read;
            }
        }
        context.out.write_all(&chunk[from..read])?;
    }
}

/// Moves to where the last lines or bytes of a file of `len` bytes begin.
fn seek_tail(input: &mut Input, len: u64, part: &Part) -> io::Result<()> {
    let Some(file) = &mut input.named else {
        return Ok(());
    };
    let mut start = 0;
    if part.bytes {
        start = len.saturating_sub(part.count);
    } else {
        let mut end = len;
        let mut found = 0;
        let mut chunk = vec![0; CHUNK];
        'search: while end > 0 {
            let from = end.saturating_sub(CHUNK as u64);
            let size = (end - from) as usize;
            file.seek(SeekFrom::Start(from))?;
            file.read_exact(&mut chunk[..size])?;
            for at in (0..size).rev() {
                let position = from + at as u64;
                if chunk[at] == b'\n' && position != len - 1 {
                    found += 1;
                    if found == part.count {
                        start = position + 1;
                        break 'search;
                    }
                }
            }
            end = from;
        }
    }
    file.seek(SeekFrom::Start(start)).map(|_| ())
}

pub(super) fn tee(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(args, "a", &[("append", 'a')])?;
    context.readable(&["-".into()])?;
    context.readable(&parsed.operands)?;
    if parsed.operands.iter().any(|name| name == "-") {
        return unsupported("the file -");
    }
    let mut status = 0;
    let mut files = Vec::new();
    for name in &parsed.operands {
        let mut options = File::options();
        options.create(true);
        if parsed.has('a') {
            options.append(true)
        } else {
            options.write(true).truncate(true)
        };
        match options.open(context.path(name)) {
            Ok(file) => files.push((name, file)),
            Err(error) => {
                context.complain(format_args!("{name}: {}", reason(&error)))?;
                status = 1;
            }
        }
    }
    let mut input = context.open("-")?;
    let mut chunk = vec![0; CHUNK];
    loop {
        context.check()?;
        let count = match input.read(&mut chunk) {
            Ok(0) => return Ok(status),
            Ok(count) => count,
            Err(error) => {
                context.complain(format_args!("{}", reason(&error)))?;
                return Ok(1);
            }
        };
        let mut failed = Vec::new();
        for (at, (name, file)) in files.iter_mut().enumerate() {
            if let Err(error) = file.write_all(&chunk[..count]) {
                failed.push((at, format!("{name}: {}", reason(&error))));
            }
        }
        for (at, message) in failed.into_iter().rev() {
            files.remove(at);
            context.complain(message)?;
            status = 1;
        }
        context.out.write_all(&chunk[..count])?;
        context.out.flush()?;
    }
}

#[derive(Clone, Copy, Default)]
struct Counts {
    lines: u64,
    words: u64,
    chars: u64,
    bytes: u64,
}

pub(super) fn wc(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(
        args,
        "lwmc",
        &[
            ("lines", 'l'),
            ("words", 'w'),
            ("chars", 'm'),
            ("bytes", 'c'),
        ],
    )?;
    let every = parsed.options.is_empty();
    let shown = |counts: &Counts| {
        [
            (every || parsed.has('l'), counts.lines),
            (every || parsed.has('w'), counts.words),
            (parsed.has('m'), counts.chars),
            (every || parsed.has('c'), counts.bytes),
        ]
        .into_iter()
        .filter_map(|(wanted, count)| wanted.then_some(count))
        .collect::<Vec<_>>()
    };
    let columns = shown(&Counts::default()).len();
    let inputs = parsed.inputs();
    context.readable(&inputs)?;
    // Columns are as wide as the size of all files, or 7 with any other input.
    let mut size = 0;
    let mut width = 1;
    for name in &inputs {
        match (name == "-")
            .then_some(None)
            .unwrap_or_else(|| context.path(name).metadata().ok())
        {
            Some(meta) if meta.is_file() => size += meta.len(),
            Some(meta) if meta.is_dir() => return unsupported(format!("the directory {name}")),
            Some(_) => width = 7,
            None if name == "-" => width = 7,
            None => {}
        }
    }
    width = if inputs.len() == 1 && columns == 1 {
        1
    } else {
        width.max(size.to_string().len())
    };
    let mut status = 0;
    let mut total = Counts::default();
    let row = |context: &mut Context<'_>, counts: &Counts, name: Option<&str>| -> Run<()> {
        let numbers: Vec<_> = shown(counts)
            .iter()
            .map(|count| format!("{count:width$}"))
            .collect();
        write!(context.out, "{}", numbers.join(" "))?;
        Ok(match name {
            Some(name) => writeln!(context.out, " {name}")?,
            None => writeln!(context.out)?,
        })
    };
    for name in &inputs {
        let mut input = match context.open(name) {
            Ok(input) => input,
            Err(error) => {
                context.complain(format_args!("{name}: {}", reason(&error)))?;
                status = 1;
                continue;
            }
        };
        let (counts, read) = count(
            context,
            &mut input,
            every || parsed.has('w') || parsed.has('m'),
        )?;
        total.lines += counts.lines;
        total.words += counts.words;
        total.chars += counts.chars;
        total.bytes += counts.bytes;
        row(
            context,
            &counts,
            (!parsed.operands.is_empty()).then_some(name.as_str()),
        )?;
        if let Err(error) = read {
            context.complain(format_args!("{name}: {}", reason(&error)))?;
            status = 1;
        }
    }
    if inputs.len() > 1 {
        row(context, &total, Some("total"))?;
    }
    Ok(status)
}

fn count(context: &Context<'_>, input: &mut Input, text: bool) -> Run<(Counts, io::Result<()>)> {
    let mut counts = Counts::default();
    let mut chunk = vec![0; CHUNK];
    let mut held = 0;
    let mut in_word = false;
    loop {
        context.check()?;
        let read = match input.read(&mut chunk[held..]) {
            Ok(read) => read,
            Err(error) => return Ok((counts, Err(error))),
        };
        counts.bytes += read as u64;
        let data = &chunk[..held + read];
        counts.lines += data[held..].iter().filter(|byte| **byte == b'\n').count() as u64;
        held = 0;
        if text {
            let mut rest = data;
            while !rest.is_empty() {
                let (valid, bad) = match std::str::from_utf8(rest) {
                    Ok(valid) => (valid, None),
                    Err(error) => (
                        std::str::from_utf8(&rest[..error.valid_up_to()]).unwrap_or_default(),
                        Some(error.error_len()),
                    ),
                };
                for char in valid.chars() {
                    counts.chars += 1;
                    if char.is_whitespace() {
                        in_word = false;
                    } else if !in_word {
                        in_word = true;
                        counts.words += 1;
                    }
                }
                rest = &rest[valid.len()..];
                match bad {
                    Some(Some(len)) => rest = &rest[len..],
                    // A character may continue in the next chunk.
                    Some(None) if read > 0 => {
                        held = rest.len();
                        break;
                    }
                    _ => break,
                }
            }
        }
        if read == 0 {
            return Ok((counts, Ok(())));
        }
        let end = data.len();
        chunk.copy_within(end - held..end, 0);
    }
}

pub(super) fn uniq(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(
        args,
        "cdui",
        &[
            ("count", 'c'),
            ("repeated", 'd'),
            ("unique", 'u'),
            ("ignore-case", 'i'),
        ],
    )?;
    if parsed.operands.len() > 1 {
        return unsupported("an output file");
    }
    let inputs = parsed.inputs();
    context.readable(&inputs)?;
    let mut input = match context.open(&inputs[0]) {
        Ok(input) if input.meta.as_ref().is_some_and(Metadata::is_dir) => {
            return unsupported("a directory");
        }
        Ok(input) => input,
        Err(error) => {
            context.complain(format_args!("{}: {}", inputs[0], reason(&error)))?;
            return Ok(1);
        }
    };
    let same = |a: &[u8], b: &[u8]| {
        if parsed.has('i') {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    let print = |context: &mut Context<'_>, line: &[u8], count: u64| -> Run<()> {
        if (parsed.has('d') && count < 2) || (parsed.has('u') && count > 1) {
            return Ok(());
        }
        if parsed.has('c') {
            write!(context.out, "{count:7} ")?;
        }
        context.out.write_all(line)?;
        context.out.write_all(b"\n")?;
        Ok(())
    };
    let mut current: Option<(Vec<u8>, u64)> = None;
    let read = lines(context, &mut input, |context, line, _| {
        if let Some((found, count)) = &mut current {
            if same(found, line) {
                *count += 1;
                return Ok(());
            }
            print(context, found, *count)?;
        }
        current = Some((line.to_vec(), 1));
        Ok(())
    })?;
    if let Some((line, count)) = current {
        print(context, &line, count)?;
    }
    if let Err(error) = read {
        context.complain(format_args!("{}: {}", inputs[0], reason(&error)))?;
        return Ok(1);
    }
    Ok(0)
}

/// The ranges of `cut`, from 1, sorted and joined.
fn ranges(text: &str) -> Run<Vec<(usize, usize)>> {
    let mut ranges = Vec::new();
    for item in text.split(',') {
        let number = |text: &str, open: usize| match text {
            "" => Some(open),
            text => text.parse().ok().filter(|number| *number > 0),
        };
        let range = match item.split_once('-') {
            _ if item.is_empty() || item == "-" => None,
            Some((from, to)) => number(from, 1).zip(number(to, usize::MAX)),
            None => number(item, 1).map(|number| (number, number)),
        };
        match range.filter(|(from, to)| from <= to) {
            Some(range) => ranges.push(range),
            None => return unsupported(format!("the list {text}")),
        }
    }
    ranges.sort_unstable();
    let mut joined: Vec<(usize, usize)> = Vec::new();
    for (from, to) in ranges {
        match joined.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => joined.push((from, to)),
        }
    }
    Ok(joined)
}

pub(super) fn cut(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(
        args,
        "d:f:c:b:sO:",
        &[
            ("delimiter", 'd'),
            ("fields", 'f'),
            ("characters", 'c'),
            ("bytes", 'b'),
            ("only-delimited", 's'),
            ("output-delimiter", 'O'),
        ],
    )?;
    let lists: Vec<_> = parsed
        .options
        .iter()
        .filter(|(option, _)| "fcb".contains(*option))
        .collect();
    let [(kind, list)] = lists[..] else {
        return unsupported("these lists");
    };
    let fields = *kind == 'f';
    let ranges = ranges(list)?;
    let delimiter = parsed.value('d').unwrap_or("\t");
    if delimiter.len() != 1 || (!fields && (parsed.has('d') || parsed.has('s') || parsed.has('O')))
    {
        return unsupported("these options together");
    }
    let delimiter = delimiter.as_bytes()[0];
    let joiner = parsed
        .value('O')
        .map_or_else(|| vec![delimiter], |text| text.as_bytes().to_vec());
    let inputs = parsed.inputs();
    context.readable(&inputs)?;
    let mut status = 0;
    for name in &inputs {
        let mut input = match context.open(name) {
            Ok(input) if input.meta.as_ref().is_some_and(Metadata::is_dir) => {
                context.complain(format_args!("{name}: Is a directory"))?;
                status = 1;
                continue;
            }
            Ok(input) => input,
            Err(error) => {
                context.complain(format_args!("{name}: {}", reason(&error)))?;
                status = 1;
                continue;
            }
        };
        let read = lines(context, &mut input, |context, line, _| {
            if !fields {
                for (from, to) in &ranges {
                    if *from <= line.len() {
                        context
                            .out
                            .write_all(&line[from - 1..(*to).min(line.len())])?;
                    }
                }
            } else if !line.contains(&delimiter) {
                if parsed.has('s') {
                    return Ok(());
                }
                context.out.write_all(line)?;
            } else {
                let mut wanted = ranges.iter().peekable();
                let mut first = true;
                for (at, field) in line.split(|byte| *byte == delimiter).enumerate() {
                    while wanted.next_if(|(_, to)| *to < at + 1).is_some() {}
                    match wanted.peek() {
                        None => break,
                        Some((from, _)) if *from > at + 1 => continue,
                        Some(_) => {}
                    }
                    if !first {
                        context.out.write_all(&joiner)?;
                    }
                    first = false;
                    context.out.write_all(field)?;
                }
            }
            context.out.write_all(b"\n")?;
            Ok(())
        })?;
        if let Err(error) = read {
            context.complain(format_args!("{name}: {}", reason(&error)))?;
            status = 1;
        }
    }
    Ok(status)
}

/// The bytes a `tr` set stands for.
fn set(text: &str) -> Run<Vec<u8>> {
    if !text.is_ascii() {
        return unsupported("characters outside ASCII");
    }
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut at = 0;
    // Reads one character and whether a `-` after it makes a range.
    let one = |at: &mut usize| -> Run<u8> {
        let byte = bytes[*at];
        *at += 1;
        if byte != b'\\' {
            return Ok(byte);
        }
        let Some(&next) = bytes.get(*at) else {
            return unsupported("a set ending in \\");
        };
        *at += 1;
        Ok(match next {
            b'n' => b'\n',
            b't' => b'\t',
            b'r' => b'\r',
            b'a' => 7,
            b'b' => 8,
            b'v' => 11,
            b'f' => 12,
            b'\\' => b'\\',
            b'0'..=b'7' => {
                let mut value = u32::from(next - b'0');
                for _ in 0..2 {
                    match bytes.get(*at) {
                        Some(digit @ b'0'..=b'7') if value * 8 + u32::from(digit - b'0') < 256 => {
                            value = value * 8 + u32::from(digit - b'0');
                            *at += 1;
                        }
                        _ => break,
                    }
                }
                value as u8
            }
            other if other.is_ascii_alphanumeric() => return unsupported("this escape"),
            other => other,
        })
    };
    while at < bytes.len() {
        if text[at..].starts_with("[:") {
            let Some(end) = text[at..].find(":]") else {
                return unsupported("this set");
            };
            let class: fn(&u8) -> bool = match &text[at + 2..at + end] {
                "alpha" => u8::is_ascii_alphabetic,
                "digit" => u8::is_ascii_digit,
                "alnum" => u8::is_ascii_alphanumeric,
                "upper" => u8::is_ascii_uppercase,
                "lower" => u8::is_ascii_lowercase,
                "punct" => u8::is_ascii_punctuation,
                "space" => |byte| matches!(byte, b' ' | 9..=13),
                "blank" => |byte| matches!(byte, b' ' | b'\t'),
                _ => return unsupported("this class"),
            };
            out.extend((0..=255).filter(class));
            at += end + 2;
            continue;
        }
        if text[at..].starts_with("[=") || (bytes[at] == b'[' && text[at..].contains('*')) {
            return unsupported("this set");
        }
        let from = one(&mut at)?;
        if at + 1 < bytes.len() && bytes[at] == b'-' {
            at += 1;
            let to = one(&mut at)?;
            if to < from {
                return unsupported("a reversed range");
            }
            out.extend(from..=to);
        } else {
            out.push(from);
        }
    }
    Ok(out)
}

pub(super) fn tr(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(
        args,
        "dscC",
        &[
            ("delete", 'd'),
            ("squeeze-repeats", 's'),
            ("complement", 'c'),
        ],
    )?;
    let (delete, squeeze) = (parsed.has('d'), parsed.has('s'));
    let complement = parsed.has('c') || parsed.has('C');
    let wanted = match (delete, squeeze) {
        (true, false) => 1..=1,
        (true, true) | (false, false) => 2..=2,
        (false, true) => 1..=2,
    };
    if !wanted.contains(&parsed.operands.len()) {
        return unsupported("these sets");
    }
    context.readable(&["-".into()])?;
    let mut first = set(&parsed.operands[0])?;
    let second = parsed.operands.get(1).map(|text| set(text)).transpose()?;
    if complement {
        first = (0..=255).filter(|byte| !first.contains(byte)).collect();
    }
    let member = |set: &[u8]| {
        let mut found = [false; 256];
        set.iter().for_each(|byte| found[usize::from(*byte)] = true);
        found
    };
    let removed = if delete { member(&first) } else { [false; 256] };
    let mut map: [u8; 256] = std::array::from_fn(|byte| byte as u8);
    if let (false, Some(second)) = (delete, &second) {
        let Some(last) = second.last() else {
            return unsupported("an empty set");
        };
        // Only letter case may pair two classes.
        let classes = |text: &str| text.contains("[:");
        if classes(&parsed.operands[1])
            && !matches!(
                (parsed.operands[0].as_str(), parsed.operands[1].as_str()),
                ("[:upper:]", "[:lower:]") | ("[:lower:]", "[:upper:]")
            )
        {
            return unsupported("these classes");
        }
        for (at, byte) in first.iter().enumerate() {
            map[usize::from(*byte)] = *second.get(at).unwrap_or(last);
        }
    }
    let squeezed = match (squeeze, &second) {
        (false, _) => [false; 256],
        (true, Some(second)) => member(second),
        (true, None) => member(&first),
    };
    let mut input = context.open("-")?;
    let mut chunk = vec![0; CHUNK];
    let mut kept = Vec::with_capacity(CHUNK);
    let mut last = None;
    loop {
        context.check()?;
        let count = match input.read(&mut chunk) {
            Ok(0) => return Ok(0),
            Ok(count) => count,
            Err(error) => {
                context.complain(format_args!("{}", reason(&error)))?;
                return Ok(1);
            }
        };
        kept.clear();
        for &byte in &chunk[..count] {
            if removed[usize::from(byte)] {
                continue;
            }
            let byte = map[usize::from(byte)];
            if squeezed[usize::from(byte)] && last == Some(byte) {
                continue;
            }
            last = Some(byte);
            kept.push(byte);
        }
        context.out.write_all(&kept)?;
        context.out.flush()?;
    }
}
