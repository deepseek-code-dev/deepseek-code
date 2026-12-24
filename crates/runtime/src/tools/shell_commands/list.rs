//! `ls`, as it prints to a file or a pipe.
use super::*;
use std::time::SystemTime;

struct Entry {
    name: String,
    path: PathBuf,
    /// Of the link itself, unless it was asked to be followed.
    meta: Metadata,
}

struct Style {
    long: bool,
    all: bool,
    almost: bool,
    human: bool,
    kind: Option<char>,
    sort: char,
    reverse: bool,
    recursive: bool,
}

pub(super) fn ls(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(
        args,
        "1laAhtSUrRdFp",
        &[
            ("all", 'a'),
            ("almost-all", 'A'),
            ("human-readable", 'h'),
            ("reverse", 'r'),
            ("recursive", 'R'),
            ("directory", 'd'),
        ],
    )?;
    context.sortable()?;
    let long = parsed.has('l');
    if long && !cfg!(unix) {
        return unsupported("option -l");
    }
    let style = Style {
        long,
        all: parsed.last("aA") == Some('a'),
        almost: parsed.last("aA") == Some('A'),
        human: parsed.has('h'),
        kind: parsed.last("Fp"),
        sort: parsed.last("tSU").unwrap_or('n'),
        reverse: parsed.has('r'),
        recursive: parsed.has('R'),
    };
    let names = if parsed.operands.is_empty() {
        vec![".".into()]
    } else {
        parsed.operands.clone()
    };
    let mut status = 0;
    let (mut files, mut dirs) = (Vec::new(), Vec::new());
    for name in &names {
        let path = context.path(name);
        // A link given by name is followed to a directory, but not for -l or -F.
        let own = path.symlink_metadata();
        let follow =
            !parsed.has('d') && (name.ends_with('/') || !(long || style.kind == Some('F')));
        let meta = match own {
            Ok(own) if own.is_symlink() && follow => path.metadata().or(Ok(own)),
            other => other,
        };
        match meta {
            Ok(meta) => {
                let entry = Entry {
                    name: name.clone(),
                    path,
                    meta,
                };
                if entry.meta.is_dir() && !parsed.has('d') {
                    dirs.push(entry)
                } else {
                    files.push(entry)
                }
            }
            Err(error) => {
                context.complain(format_args!("cannot access '{name}': {}", reason(&error)))?;
                status = 2;
            }
        }
    }
    sort(context, &style, &mut files);
    sort(context, &style, &mut dirs);
    print(context, &style, &files, false)?;
    let mut first = files.is_empty();
    let headers = names.len() > 1 || style.recursive;
    let mut queue: Vec<Entry> = dirs.into_iter().rev().collect();
    while let Some(dir) = queue.pop() {
        context.check()?;
        if headers {
            writeln!(
                context.out,
                "{}{}:",
                if first { "" } else { "\n" },
                dir.name
            )?;
        }
        first = false;
        let mut entries = match read(&dir, &style) {
            Ok(entries) => entries,
            Err(error) => {
                context.complain(format_args!(
                    "cannot open directory '{}': {}",
                    dir.name,
                    reason(&error)
                ))?;
                status = status.max(if names.contains(&dir.name) { 2 } else { 1 });
                continue;
            }
        };
        sort(context, &style, &mut entries);
        print(context, &style, &entries, true)?;
        if style.recursive {
            let below = entries
                .into_iter()
                .filter(|entry| entry.meta.is_dir() && entry.name != "." && entry.name != "..");
            queue.extend(
                below
                    .rev()
                    .map(|entry| Entry {
                        name: format!("{}/{}", dir.name.trim_end_matches('/'), entry.name),
                        ..entry
                    })
                    .collect::<Vec<_>>(),
            );
        }
    }
    Ok(status)
}

fn read(dir: &Entry, style: &Style) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    if style.all {
        for name in [".", ".."] {
            let path = dir.path.join(name);
            entries.push(Entry {
                name: name.into(),
                meta: path.metadata()?,
                path,
            });
        }
    }
    for entry in dir.path.read_dir()? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') && !style.all && !style.almost {
            continue;
        }
        // One removed since then is no longer there to list.
        if let Ok(meta) = entry.metadata() {
            entries.push(Entry {
                name,
                path: entry.path(),
                meta,
            });
        }
    }
    Ok(entries)
}

fn sort(context: &Context<'_>, style: &Style, entries: &mut [Entry]) {
    if style.sort != 'U' {
        entries.sort_by(|a, b| {
            let by_name = || context.compare(a.name.as_bytes(), b.name.as_bytes());
            match style.sort {
                't' => modified(&b.meta).cmp(&modified(&a.meta)).then_with(by_name),
                'S' => b.meta.len().cmp(&a.meta.len()).then_with(by_name),
                _ => by_name(),
            }
        });
    }
    if style.reverse {
        entries.reverse();
    }
}

fn modified(meta: &Metadata) -> SystemTime {
    meta.modified().unwrap_or(SystemTime::UNIX_EPOCH)
}

fn suffix(kind: Option<char>, meta: &Metadata) -> &'static str {
    match kind {
        Some(_) if meta.is_dir() => "/",
        Some('F') if meta.is_symlink() => "@",
        #[cfg(unix)]
        Some('F') => {
            use std::os::unix::fs::{FileTypeExt, PermissionsExt};
            let kind = meta.file_type();
            if kind.is_fifo() {
                "|"
            } else if kind.is_socket() {
                "="
            } else if meta.is_file() && meta.permissions().mode() & 0o111 != 0 {
                "*"
            } else {
                ""
            }
        }
        _ => "",
    }
}

/// A size as `ls -h` prints it: one decimal below 10, always rounded up.
fn human(size: u64) -> String {
    if size < 1024 {
        return size.to_string();
    }
    let mut unit = 0;
    let mut base = 1u128;
    let size = u128::from(size);
    while size >= base * 1024 {
        base *= 1024;
        unit += 1;
    }
    let tenths = (size * 10).div_ceil(base);
    let (number, unit) = if tenths < 100 {
        (format!("{}.{}", tenths / 10, tenths % 10), unit)
    } else {
        match size.div_ceil(base) {
            1024 => ("1.0".into(), unit + 1),
            whole => (whole.to_string(), unit),
        }
    };
    format!("{number}{}", char::from(b" KMGTPE"[unit]))
}

#[cfg(not(unix))]
fn print_long(_: &mut Context<'_>, _: &Style, _: &[Entry], _: bool) -> Run<()> {
    unsupported("option -l")
}

#[cfg(unix)]
fn print_long(context: &mut Context<'_>, style: &Style, entries: &[Entry], total: bool) -> Run<()> {
    use std::collections::HashMap;
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    let size = |bytes: u64| {
        if style.human {
            human(bytes)
        } else {
            bytes.to_string()
        }
    };
    if total {
        let blocks: u64 = entries.iter().map(|entry| entry.meta.blocks()).sum();
        let shown = if style.human {
            human(blocks * 512)
        } else {
            blocks.div_ceil(2).to_string()
        };
        writeln!(context.out, "total {shown}")?;
    }
    let (mut users, mut groups) = (HashMap::new(), HashMap::new());
    let now = chrono::Local::now();
    let mut rows = Vec::new();
    for entry in entries {
        let meta = &entry.meta;
        let kind = meta.file_type();
        if kind.is_block_device() || kind.is_char_device() {
            return unsupported("a device");
        }
        let mode = meta.permissions().mode();
        let mut text = String::from(match () {
            () if kind.is_dir() => "d",
            () if kind.is_symlink() => "l",
            () if kind.is_fifo() => "p",
            () if kind.is_socket() => "s",
            () => "-",
        });
        for (shift, special, set, unset) in [
            (6, 0o4000, 's', 'S'),
            (3, 0o2000, 's', 'S'),
            (0, 0o1000, 't', 'T'),
        ] {
            let bits = mode >> shift;
            text.push(if bits & 4 != 0 { 'r' } else { '-' });
            text.push(if bits & 2 != 0 { 'w' } else { '-' });
            text.push(match (mode & special != 0, bits & 1 != 0) {
                (true, true) => set,
                (true, false) => unset,
                (false, true) => 'x',
                (false, false) => '-',
            });
        }
        let user = users
            .entry(meta.uid())
            .or_insert_with(|| owner(meta.uid(), false))
            .clone();
        let group = groups
            .entry(meta.gid())
            .or_insert_with(|| owner(meta.gid(), true))
            .clone();
        let time: chrono::DateTime<chrono::Local> = modified(meta).into();
        // Older or later than half a year shows the year.
        let recent = time <= now && now - time < chrono::TimeDelta::seconds(31_556_952 / 2);
        let time = time
            .format(if recent { "%b %e %H:%M" } else { "%b %e  %Y" })
            .to_string();
        rows.push((
            text,
            meta.nlink().to_string(),
            user,
            group,
            size(meta.len()),
            time,
        ));
    }
    let width = |of: fn(&(String, String, String, String, String, String)) -> usize| {
        rows.iter().map(of).max().unwrap_or(0)
    };
    let widths = (
        width(|row| row.1.len()),
        width(|row| row.2.chars().count()),
        width(|row| row.3.chars().count()),
        width(|row| row.4.len()),
    );
    for (row, entry) in rows.iter().zip(entries) {
        write!(
            context.out,
            "{} {:>5$} {:<6$} {:<7$} {:>8$}",
            row.0, row.1, row.2, row.3, row.4, widths.0, widths.1, widths.2, widths.3
        )?;
        write!(context.out, " {} {}", row.5, entry.name)?;
        if entry.meta.is_symlink() {
            let target = entry.path.read_link().unwrap_or_default();
            let end = match (style.kind, entry.path.metadata()) {
                (Some(_), Ok(meta)) => suffix(style.kind, &meta),
                _ => "",
            };
            writeln!(context.out, " -> {}{end}", target.display())?;
        } else {
            writeln!(context.out, "{}", suffix(style.kind, &entry.meta))?;
        }
    }
    Ok(())
}

/// The name of a user or group, or its number.
#[cfg(unix)]
fn owner(id: u32, group: bool) -> String {
    let mut buffer = vec![0; 16 * 1024];
    // SAFETY: the records and the buffer live until the name is copied, and a
    // null result means that nothing was found.
    let name = unsafe {
        if group {
            let mut record: libc::group = std::mem::zeroed();
            let mut found = std::ptr::null_mut();
            libc::getgrgid_r(
                id,
                &mut record,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut found,
            );
            (!found.is_null()).then(|| {
                std::ffi::CStr::from_ptr(record.gr_name)
                    .to_string_lossy()
                    .into_owned()
            })
        } else {
            let mut record: libc::passwd = std::mem::zeroed();
            let mut found = std::ptr::null_mut();
            libc::getpwuid_r(
                id,
                &mut record,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut found,
            );
            (!found.is_null()).then(|| {
                std::ffi::CStr::from_ptr(record.pw_name)
                    .to_string_lossy()
                    .into_owned()
            })
        }
    };
    name.unwrap_or_else(|| id.to_string())
}

fn print(context: &mut Context<'_>, style: &Style, entries: &[Entry], total: bool) -> Run<()> {
    if style.long && (total || !entries.is_empty()) {
        return print_long(context, style, entries, total);
    }
    for entry in entries {
        writeln!(
            context.out,
            "{}{}",
            entry.name,
            suffix(style.kind, &entry.meta)
        )?;
    }
    Ok(())
}
