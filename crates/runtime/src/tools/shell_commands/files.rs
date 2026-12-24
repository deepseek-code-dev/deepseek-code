//! Commands that create, copy, move and remove files.
//!
//! Everything that can be refused is checked before the first change, since
//! the bundled version starts over with the same arguments.
use super::*;
use std::fs;

/// Reports a failure. While nothing has changed the bundled version may say it.
fn fail(context: &mut Context<'_>, changed: bool, message: String) -> Run {
    if context.fallback && !changed {
        return unsupported(message);
    }
    context.complain(message)?;
    Ok(1)
}

fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// The last part of a path, without slashes at its end.
fn last(name: &str) -> &str {
    let trimmed = name.trim_end_matches('/');
    if trimmed.is_empty() && !name.is_empty() {
        return "/";
    }
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

pub(super) fn basename(context: &mut Context<'_>, args: &[String]) -> Run {
    let operands = parse(args, "", &[])?.operands;
    let (name, suffix) = match &operands[..] {
        [name] => (last(name), ""),
        [name, suffix] => (last(name), suffix.as_str()),
        _ => return unsupported("these arguments"),
    };
    let short = name
        .strip_suffix(suffix)
        .filter(|short| !short.is_empty())
        .unwrap_or(name);
    writeln!(context.out, "{short}")?;
    Ok(0)
}

pub(super) fn dirname(context: &mut Context<'_>, args: &[String]) -> Run {
    let operands = parse(args, "", &[])?.operands;
    if operands.is_empty() {
        return unsupported("no arguments");
    }
    for name in &operands {
        let parent = match name.trim_end_matches('/').rsplit_once('/') {
            Some((parent, _)) => match parent.trim_end_matches('/') {
                "" => "/",
                parent => parent,
            },
            None if name.starts_with('/') => "/",
            None => ".",
        };
        writeln!(context.out, "{parent}")?;
    }
    Ok(0)
}

pub(super) fn mkdir(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(args, "p", &[("parents", 'p')])?;
    if parsed.operands.is_empty() {
        return unsupported("no arguments");
    }
    let mut status = 0;
    let mut changed = false;
    for name in &parsed.operands {
        let path = context.path(name);
        let made = if parsed.has('p') {
            fs::create_dir_all(&path)
        } else {
            fs::create_dir(&path)
        };
        match made {
            Ok(()) => changed = true,
            Err(error) => {
                let message = format!("cannot create directory '{name}': {}", reason(&error));
                status = fail(context, changed, message)?;
            }
        }
    }
    Ok(status)
}

pub(super) fn rmdir(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(args, "", &[])?;
    if parsed.operands.is_empty() {
        return unsupported("no arguments");
    }
    let mut status = 0;
    let mut changed = false;
    for name in &parsed.operands {
        match fs::remove_dir(context.path(name)) {
            Ok(()) => changed = true,
            Err(error) => {
                let message = format!("failed to remove '{name}': {}", reason(&error));
                status = fail(context, changed, message)?;
            }
        }
    }
    Ok(status)
}

pub(super) fn touch(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(args, "c", &[("no-create", 'c')])?;
    if parsed.operands.is_empty() {
        return unsupported("no arguments");
    }
    context.readable(&parsed.operands)?;
    if parsed.operands.iter().any(|name| name == "-") {
        return unsupported("the file -");
    }
    let mut status = 0;
    let mut changed = false;
    for name in &parsed.operands {
        let path = context.path(name);
        if parsed.has('c') && !path.exists() {
            continue;
        }
        let now = std::time::SystemTime::now();
        let touched = if path.is_dir() {
            File::open(&path)
        } else {
            File::options().append(true).create(true).open(&path)
        }
        .and_then(|file| file.set_times(fs::FileTimes::new().set_accessed(now).set_modified(now)));
        match touched {
            Ok(()) => changed = true,
            Err(error) => {
                let message = format!("cannot touch '{name}': {}", reason(&error));
                status = fail(context, changed, message)?;
            }
        }
    }
    Ok(status)
}

pub(super) fn rm(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(args, "rRf", &[("recursive", 'r'), ("force", 'f')])?;
    let recursive = parsed.has('r') || parsed.has('R');
    let force = parsed.has('f');
    if parsed.operands.is_empty() && !force {
        return unsupported("no arguments");
    }
    for name in &parsed.operands {
        let path = context.path(name);
        let whole = path
            .canonicalize()
            .is_ok_and(|path| path.parent().is_none());
        if name.is_empty() || matches!(last(name), "." | ".." | "/") || whole {
            return unsupported(format!("removing '{name}'"));
        }
    }
    let mut status = 0;
    let mut changed = false;
    for name in &parsed.operands {
        let path = context.path(name);
        let removed = match path.symlink_metadata() {
            Err(error) if force && error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => Err(error),
            // `rm link/` is about the directory, which is not removed that way.
            Ok(meta) if meta.is_symlink() && name.ends_with('/') => {
                Err(io::ErrorKind::NotADirectory.into())
            }
            Ok(meta) if !meta.is_dir() => remove_file(&path),
            Ok(_) if !recursive => Err(io::ErrorKind::IsADirectory.into()),
            Ok(_) => remove_dir(context, &path, &mut changed)?,
        };
        match removed {
            Ok(()) => changed = true,
            Err(error) => {
                let message = format!("cannot remove '{name}': {}", reason(&error));
                status = fail(context, changed, message)?;
            }
        }
    }
    Ok(status)
}

fn remove_file(path: &Path) -> io::Result<()> {
    // Windows removes a link to a directory as a directory.
    fs::remove_file(path).or_else(|error| {
        if cfg!(windows) && path.is_symlink() {
            fs::remove_dir(path)
        } else {
            Err(error)
        }
    })
}

/// Removes a directory entry by entry, so that a large one can be stopped.
fn remove_dir(context: &Context<'_>, path: &Path, changed: &mut bool) -> Run<io::Result<()>> {
    let entries = match path
        .read_dir()
        .and_then(Iterator::collect::<io::Result<Vec<_>>>)
    {
        Ok(entries) => entries,
        Err(error) => return Ok(Err(error)),
    };
    let mut failed = None;
    for entry in entries {
        context.check()?;
        let removed = match entry.file_type() {
            Ok(kind) if kind.is_dir() => fs::remove_dir_all(entry.path()),
            Ok(_) => remove_file(&entry.path()),
            Err(error) => Err(error),
        };
        // Even one that failed may have lost some of its files.
        *changed = true;
        if let Err(error) = removed {
            failed.get_or_insert(error);
        }
    }
    Ok(match failed {
        Some(error) => Err(error),
        None => fs::remove_dir(path),
    })
}

/// The sources and the place each of them goes to.
fn targets(
    context: &Context<'_>,
    operands: &[String],
) -> Run<Vec<(String, PathBuf, String, PathBuf)>> {
    let Some((target, sources)) = operands
        .split_last()
        .filter(|(_, sources)| !sources.is_empty())
    else {
        return unsupported("these arguments");
    };
    let into = context.path(target).is_dir();
    if sources.len() > 1 && !into {
        return unsupported(format!("the target '{target}', which is not a directory"));
    }
    let mut pairs = Vec::new();
    for source in sources {
        let (path, name) = if into {
            let name = last(source);
            if matches!(name, "." | ".." | "/" | "") {
                return unsupported(format!("the source '{source}'"));
            }
            (
                context.path(target).join(name),
                format!("{}/{name}", target.trim_end_matches('/')),
            )
        } else {
            (context.path(target), target.clone())
        };
        if pairs.iter().any(|(_, _, _, other)| *other == path) {
            return unsupported(format!("two files for '{name}'"));
        }
        pairs.push((source.clone(), context.path(source), name, path));
    }
    Ok(pairs)
}

/// Whether both names lead to one file, or the target lies in the source.
fn overlap(source: &Path, target: &Path) -> bool {
    let Ok(source) = source.canonicalize() else {
        return false;
    };
    let place = target.canonicalize().ok().or_else(|| {
        Some(
            target
                .parent()?
                .canonicalize()
                .ok()?
                .join(target.file_name()?),
        )
    });
    if place.is_some_and(|place| place.starts_with(&source)) {
        return true;
    }
    #[cfg(unix)]
    if let (Ok(a), Ok(b)) = (source.metadata(), target.metadata()) {
        use std::os::unix::fs::MetadataExt;
        return (a.dev(), a.ino()) == (b.dev(), b.ino());
    }
    false
}

#[cfg(unix)]
fn same_volume(source: &Path, target: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let source = source.symlink_metadata().ok().map(|meta| meta.dev());
    let parent = target
        .parent()
        .and_then(|parent| parent.metadata().ok())
        .map(|meta| meta.dev());
    source.is_some() && source == parent
}

#[cfg(not(unix))]
fn same_volume(source: &Path, target: &Path) -> bool {
    let volume = |path: &Path| {
        path.canonicalize()
            .ok()?
            .components()
            .next()
            .map(|part| part.as_os_str().to_owned())
    };
    let parent = target.parent().and_then(volume);
    volume(source).is_some() && volume(source) == parent
}

pub(super) fn mv(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(args, "fn", &[("force", 'f'), ("no-clobber", 'n')])?;
    let keep = parsed.last("fn") == Some('n');
    let pairs = targets(context, &parsed.operands)?;
    for (source, from, name, to) in &pairs {
        if exists(from) && !same_volume(from, to) {
            return unsupported(format!("moving '{source}' to another volume"));
        }
        if from.is_symlink() && source.ends_with('/') {
            return unsupported(format!("moving '{source}'"));
        }
        // A directory in the way is only replaced if it is empty; let the
        // bundled version explain all of these.
        if exists(to) && (overlap(from, to) || to.is_dir() != from.is_dir()) {
            return unsupported(format!("moving '{source}' to '{name}'"));
        }
    }
    let mut status = 0;
    let mut changed = false;
    for (source, from, name, to) in &pairs {
        context.check()?;
        if !exists(from) {
            let message = format!("cannot stat '{source}': No such file or directory");
            status = fail(context, changed, message)?;
            continue;
        }
        if keep && exists(to) {
            continue;
        }
        match fs::rename(from, to) {
            Ok(()) => changed = true,
            Err(error) => {
                let message = format!("cannot move '{source}' to '{name}': {}", reason(&error));
                status = fail(context, changed, message)?;
            }
        }
    }
    Ok(status)
}

pub(super) fn cp(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(
        args,
        "rRfn",
        &[("recursive", 'r'), ("force", 'f'), ("no-clobber", 'n')],
    )?;
    let recursive = parsed.has('r') || parsed.has('R');
    let pairs = targets(context, &parsed.operands)?;
    for (source, from, name, to) in &pairs {
        if from.is_dir() {
            if !recursive {
                return unsupported(format!("copying the directory '{source}' without -r"));
            }
            if overlap(from, to) || (exists(to) && !to.is_dir()) {
                return unsupported(format!("copying '{source}' to '{name}'"));
            }
            check_tree(context, from, to)?;
        } else if exists(from) {
            // -r copies a link itself.
            if (from.is_symlink() && recursive) || overlap(from, to) || to.is_dir() {
                return unsupported(format!("copying '{source}' to '{name}'"));
            }
            check_file(from, to)?;
        }
    }
    let mut status = 0;
    let mut changed = false;
    for (source, from, name, to) in &pairs {
        if !exists(from) {
            let message = format!("cannot stat '{source}': No such file or directory");
            status = fail(context, changed, message)?;
            continue;
        }
        let copied = if from.is_dir() {
            copy_dir(context, from, to, parsed.has('n'), &mut changed)?
        } else {
            copy_file(context, from, to, parsed.has('n'), &mut changed)?
        };
        if let Err(error) = copied {
            let message = format!("cannot copy '{source}' to '{name}': {}", reason(&error));
            status = fail(context, changed, message)?;
        }
    }
    Ok(status)
}

fn check_file(from: &Path, to: &Path) -> Run<()> {
    let regular = |path: &Path| path.metadata().is_ok_and(|meta| meta.is_file());
    if !regular(from) || (exists(to) && !regular(to)) {
        return unsupported(format!("copying {}", from.display()));
    }
    for path in [from, to] {
        if super::super::live_sqlite::in_use(path) {
            return unsupported(format!(
                "{}, which {}",
                path.display(),
                super::super::live_sqlite::REASON
            ));
        }
    }
    Ok(())
}

fn check_tree(context: &Context<'_>, from: &Path, to: &Path) -> Run<()> {
    context.check()?;
    let Ok(entries) = from.read_dir() else {
        return unsupported(format!("reading {}", from.display()));
    };
    for entry in entries.flatten() {
        let (from, to) = (entry.path(), to.join(entry.file_name()));
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => {
                if to.is_symlink() || (exists(&to) && !to.is_dir()) {
                    return unsupported(format!("replacing {}", to.display()));
                }
                check_tree(context, &from, &to)?;
            }
            Ok(kind) if kind.is_symlink() => {
                if !cfg!(unix) || exists(&to) {
                    return unsupported(format!("copying {}", from.display()));
                }
            }
            _ => check_file(&from, &to)?,
        }
    }
    Ok(())
}

fn copy_dir(
    context: &Context<'_>,
    from: &Path,
    to: &Path,
    keep: bool,
    changed: &mut bool,
) -> Run<io::Result<()>> {
    let copy = (|| -> io::Result<_> {
        let new = !to.is_dir();
        if new {
            fs::create_dir(to)?;
            *changed = true;
        }
        Ok((new, from.read_dir()?.collect::<io::Result<Vec<_>>>()?))
    })();
    let (new, entries) = match copy {
        Ok(copy) => copy,
        Err(error) => return Ok(Err(error)),
    };
    for entry in entries {
        let (from, to) = (entry.path(), to.join(entry.file_name()));
        let copied = match entry.file_type() {
            Ok(kind) if kind.is_dir() => copy_dir(context, &from, &to, keep, changed)?,
            #[cfg(unix)]
            Ok(kind) if kind.is_symlink() => from
                .read_link()
                .and_then(|target| std::os::unix::fs::symlink(target, &to)),
            Ok(_) => copy_file(context, &from, &to, keep, changed)?,
            Err(error) => Err(error),
        };
        if copied.is_err() {
            return Ok(copied);
        }
    }
    // Last, so that a directory without write permission can still be filled.
    #[cfg(unix)]
    if new {
        use std::os::unix::fs::PermissionsExt;
        let limited = from.metadata().and_then(|meta| {
            let own = to.metadata()?.permissions().mode();
            fs::set_permissions(
                to,
                fs::Permissions::from_mode(own & meta.permissions().mode()),
            )
        });
        return Ok(limited);
    }
    let _ = new;
    Ok(Ok(()))
}

fn copy_file(
    context: &Context<'_>,
    from: &Path,
    to: &Path,
    keep: bool,
    changed: &mut bool,
) -> Run<io::Result<()>> {
    context.check()?;
    if keep && exists(to) {
        return Ok(Ok(()));
    }
    let opened = (|| {
        let source = File::open(from)?;
        let mut options = File::options();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            options.mode(source.metadata()?.permissions().mode() & 0o777);
        }
        Ok((source, options.open(to)?))
    })();
    let (source, mut target) = match opened {
        Ok(files) => files,
        Err(error) => return Ok(Err(error)),
    };
    *changed = true;
    loop {
        context.check()?;
        match io::copy(&mut (&source).take(16 * 1024 * 1024), &mut target) {
            Ok(0) => return Ok(Ok(())),
            Ok(_) => {}
            Err(error) => return Ok(Err(error)),
        }
    }
}
