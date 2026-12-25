//! Needs CPython 3.14 or later as a shared library:
//! `PYTHON_LIBRARY=…/libpython3.14.so PYTHON_HOME_DIR=… cargo test -p deepseek-code-embedded-python -- --ignored`
#![cfg(unix)]
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use deepseek_code_core::tools::host_commands::{HostCall, HostCommand};
use deepseek_code_embedded_python::{commands, Files};

fn python(dir: &Path) -> HostCommand {
    let path = |name| std::env::var_os(name).unwrap_or_else(|| panic!("set {name}")).into();
    commands(Files {
        library: path("PYTHON_LIBRARY"),
        home: path("PYTHON_HOME_DIR"),
        packages: dir.join("packages"),
        cache: dir.join("cache"),
    })
    .remove(0)
}

fn run(python: &HostCommand, dir: &Path, args: &[&str], stdin: &str, ended: &(dyn Fn() -> bool + Sync)) -> (u8, String) {
    let args: Vec<String> = args.iter().map(ToString::to_string).collect();
    let (input, mut feed) = std::io::pipe().unwrap();
    feed.write_all(stdin.as_bytes()).unwrap();
    drop(feed);
    let (mut output, sink) = std::io::pipe().unwrap();
    let status = (python.run)(HostCall {
        name: "python3",
        args: &args,
        cwd: dir,
        env: &[("GREETING".into(), "hello".into())],
        stdin: OwnedFd::from(input),
        stdout: OwnedFd::from(sink),
        stderr: OwnedFd::from(File::create(dir.join("stderr")).unwrap()),
        ended,
    });
    let mut text = String::new();
    output.read_to_string(&mut text).unwrap();
    (status, text)
}

#[test]
#[ignore = "needs a CPython library"]
fn scripts_run_in_this_process() {
    let dir = tempfile::tempdir().unwrap();
    let dir = &dir.path().canonicalize().unwrap();
    let python = &python(dir);
    let never = &|| false;

    let code = "import json, os, sys; print(json.dumps([os.getcwd(), os.environ['GREETING'], sys.argv[1:]]))";
    let (status, text) = run(python, dir, &["-c", code, "a b"], "", never);
    assert_eq!((status, text), (0, format!("[\"{}\", \"hello\", [\"a b\"]]\n", dir.display())));

    // The next call sees none of the first one's state, but its files and compiled modules.
    std::fs::write(dir.join("helper.py"), "VALUE = 42").unwrap();
    std::fs::write(dir.join("main.py"), "import sys, helper\nprint(helper.VALUE, 'json' in vars())\nsys.exit(7)").unwrap();
    assert_eq!(run(python, dir, &["main.py"], "", never), (7, "42 False\n".into()));
    assert!(!dir.join("__pycache__").exists());
    assert!(dir.join("cache").read_dir().unwrap().next().is_some());

    assert_eq!(run(python, dir, &["-"], "print('from stdin')", never), (0, "from stdin\n".into()));
    assert_eq!(run(python, dir, &["-c", "raise ValueError('no')"], "", never).0, 1);
    assert!(std::fs::read_to_string(dir.join("stderr")).unwrap().ends_with("ValueError: no\n"));

    // A cancelled script ends and leaves the next one usable.
    let ended = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            ended.store(true, Ordering::Release);
        });
        let started = Instant::now();
        let (status, _) = run(python, dir, &["-c", "while True: pass"], "", &|| ended.load(Ordering::Acquire));
        assert_ne!(status, 0);
        assert!(started.elapsed() < Duration::from_secs(3));
    });
    assert_eq!(run(python, dir, &["-c", "print(1)"], "", never), (0, "1\n".into()));
}
