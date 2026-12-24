use std::process::Command;

fn main() {
    // Windows reserves 1 MiB for the main thread, which the Clap command tree
    // for this CLI exceeds in debug builds. Match the 8 MiB used by help.
    #[cfg(all(windows, target_env = "msvc"))]
    println!("cargo:rustc-link-arg-bins=/STACK:8388608");
    println!("cargo:rerun-if-changed=build.rs");
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    match name_source() {
        Some(commit) => println!("cargo:rustc-env=DCL_VERSION={version} ({commit})"),
        None => println!("cargo:rustc-env=DCL_VERSION={version}"),
    }
}

/// Everything that is compiled into dcl.
const SOURCES: [&str; 5] = ["crates", "config", "src/data", "Cargo.toml", "Cargo.lock"];

/// Runs Git in the repository. `None` when it fails, or without a repository.
fn git(arguments: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(["--no-optional-locks", "-C", "../.."])
        .args(arguments)
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| text.trim().to_owned())
}

/// Returns the commit, for people, and sets `DCL_SOURCE`, which is equal for two
/// builds exactly when their source is. An edited source has no such name.
fn name_source() -> Option<String> {
    // A copy of the source inside another repository is not that repository's.
    if git(&["rev-parse", "--show-prefix"]).as_deref() != Some("") {
        return None;
    }
    let commit = git(&["rev-parse", "--short=8", "HEAD"])?;
    // The log of HEAD grows with every commit, checkout and reset.
    for name in ["HEAD", "logs/HEAD"] {
        if let Some(path) = git(&["rev-parse", "--path-format=absolute", "--git-path", name]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    // Following every edit would compile this crate again each time, so a debug
    // build only names the commit it started from.
    if std::env::var("PROFILE").as_deref() != Ok("release") {
        return Some(format!("{commit}, debug"));
    }
    for path in SOURCES {
        println!("cargo:rerun-if-changed=../../{path}");
    }
    let status = [&["status", "--porcelain", "--"], &SOURCES[..]].concat();
    if git(&status).as_deref() != Some("") {
        return Some(format!("{commit}-dirty"));
    }
    let objects = SOURCES.map(|path| git(&["rev-parse", &format!("HEAD:{path}")]));
    // Git names contents by a hash, so the names stand for the contents.
    if let Some(objects) = objects.into_iter().collect::<Option<Vec<_>>>() {
        println!("cargo:rustc-env=DCL_SOURCE={}", objects.join(" "));
    }
    Some(commit)
}
