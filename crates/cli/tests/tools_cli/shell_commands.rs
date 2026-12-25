//! The shell commands that run in the shell's own process print, return and
//! change the same as the bundled ones, which run in a process of their own.
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

const INPUT: &str =
    "b 10 x\nA 9 y\n\na 10 z\nB 2K w\nb 10 x\n_ -3 é\n10 1M\n9 .5 q\tr\n  lead 7\nA 9 y\nlast 3";

fn fixture(root: &Path) {
    let write = |name: &str, text: &str| fs::write(root.join(name), text).unwrap();
    for dir in ["d/e/f", "empty", "sp ace"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    write("t", INPUT);
    write("u", "one\ntwo\n");
    write("csv", "a,b,c\n1,2\nnone\n,,x\n");
    write("ties", "0_1\n01\n0-1\n0 1\na b\nab\nA-B\n中文\n啊\n01\n");
    write("zero", "");
    write(".hidden", "h\n");
    write("d/one.rs", "fn one() {}\n");
    write("d/e/two.rs", "fn two() {}\nfn three() {}\n");
    write("d/e/f/Big.TXT", &"0123456789abcdef\n".repeat(9000));
    write("sp ace/file name", "x\n");
    write("bin", "a\u{1}b\tc\u{7f}\r\n\n\n\nend");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        symlink("t", root.join("link")).unwrap();
        symlink("d", root.join("dirlink")).unwrap();
        symlink("nowhere", root.join("broken")).unwrap();
        fs::set_permissions(root.join("u"), fs::Permissions::from_mode(0o755)).unwrap();
        // `ls -l` shows the time of a link itself, and the two sides of a
        // comparison can fall into different minutes.
        for name in ["link", "dirlink", "broken"] {
            let path = root.join(name).into_os_string().into_encoded_bytes();
            let path = std::ffi::CString::new(path).unwrap();
            let time = libc::timespec {
                tv_sec: 1_400_000_000,
                tv_nsec: 0,
            };
            let times = [time, time];
            // SAFETY: the path ends in NUL, and both outlive the call.
            let status = unsafe {
                libc::utimensat(
                    libc::AT_FDCWD,
                    path.as_ptr(),
                    times.as_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            assert_eq!(status, 0, "{}", std::io::Error::last_os_error());
        }
    }
    // Names sort by time only if the times differ, and `ls -l` shows them.
    for (at, name) in [
        "t",
        "u",
        "csv",
        "zero",
        ".hidden",
        "bin",
        "d/one.rs",
        "d/e/two.rs",
        "d/e/f/Big.TXT",
        "sp ace/file name",
        "d/e/f",
        "d/e",
        "d",
        "empty",
        "sp ace",
    ]
    .iter()
    .enumerate()
    {
        let time = std::time::UNIX_EPOCH
            + std::time::Duration::from_secs(1_500_000_000 + at as u64 * 40_000_000);
        fs::File::open(root.join(name))
            .unwrap()
            .set_modified(time)
            .unwrap();
    }
}

/// Every path below `root` with its kind and content.
fn tree(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut open = vec![root.to_owned()];
    while let Some(dir) = open.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let name = path.strip_prefix(root).unwrap().display().to_string();
            let kind = entry.file_type().unwrap();
            #[cfg(unix)]
            let mode =
                std::os::unix::fs::PermissionsExt::mode(&entry.metadata().unwrap().permissions());
            #[cfg(not(unix))]
            let mode = 0;
            if kind.is_symlink() {
                found.push(format!(
                    "{name} -> {}",
                    fs::read_link(&path).unwrap().display()
                ));
            } else if kind.is_dir() {
                found.push(format!("{name}/ {mode:o}"));
                open.push(path);
            } else {
                found.push(format!("{name} {mode:o} {:?}", fs::read(&path).unwrap()));
            }
        }
    }
    found.sort();
    found
}

type Outcome = (Option<i32>, String, String, Vec<String>);

fn outcome(command: &mut Command, language: &str) -> Outcome {
    let root = tempfile::tempdir().unwrap();
    fixture(root.path());
    for (key, _) in std::env::vars_os() {
        let key = key.to_string_lossy();
        if key.starts_with("DEEPSEEK_CODE") && key != "DEEPSEEK_CODE_NO_SUBPROCESS"
            || key.starts_with("LC_")
        {
            command.env_remove(&*key);
        }
    }
    let output = command
        .current_dir(root.path())
        .env("LANG", language)
        .stdin(fs::File::open(root.path().join("t")).unwrap())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    (
        output.status.code(),
        text(output.stdout),
        text(output.stderr),
        tree(root.path()),
    )
}

fn quoted(words: &[&str]) -> String {
    let words: Vec<_> = words
        .iter()
        .map(|word| format!("'{}'", word.replace('\'', "'\\''")))
        .collect();
    words.join(" ")
}

/// Runs each command both ways. The one in the shell may start no program, so
/// it cannot pass by leaving the work to the bundled version.
fn compare(cases: &[Vec<&str>], errors: bool) {
    let mut wrong = Vec::new();
    for language in ["C", "en_US.UTF-8"] {
        for case in cases {
            let expected = outcome(
                Command::new(env!("CARGO_BIN_EXE_dcl"))
                    .arg("applet")
                    .args(case),
                language,
            );
            let mut shell = Command::new(env!("CARGO_BIN_EXE_dcl"));
            shell
                .env("DEEPSEEK_CODE_NO_SUBPROCESS", "1")
                .args(["brush", "-c", &quoted(case)]);
            let found = outcome(&mut shell, language);
            let same = found.0 == expected.0
                && found.1 == expected.1
                && found.3 == expected.3
                && (!errors || found.2 == expected.2);
            if !same {
                let changed: Vec<_> = found
                    .3
                    .iter()
                    .filter(|line| !expected.3.contains(line))
                    .collect();
                wrong.push(format!(
                    "{language} {case:?}\n  bundled {:?}\n  here    {:?}\n  files {changed:?}",
                    (&expected.0, &expected.1, &expected.2),
                    (&found.0, &found.1, &found.2),
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differ\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

fn cases(text: &'static str) -> Vec<Vec<&'static str>> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| line.split(' ').collect())
        .collect()
}

#[test]
fn text_commands_agree_with_the_bundled_ones() {
    let mut all = cases(
        "cat t
        cat
        cat t - u
        cat -n t u
        cat -b t bin
        cat -s bin
        cat -A bin t
        cat -E t
        cat -T bin
        cat -v bin
        cat -sn bin
        cat zero
        cat t nope u
        cat d u
        head t
        head -n 3 t
        head -3 t
        head -n3 t u
        head -c 7 t
        head -n -2 t
        head -q -n 1 t u
        head -v -n 1 u
        head -n 0 t
        head --lines=2
        head -n 1 nope u
        head -n 100 d/e/f/Big.TXT
        tail t
        tail -n 3 t
        tail -2 u
        tail -n 1 t u
        tail -n +3 t
        tail -c 5 t
        tail -c +5 t
        tail -n 0 t
        tail -n 5000 d/e/f/Big.TXT
        tail -n 2 nope u
        tail -n 1 zero
        wc t
        wc
        wc -
        wc t u nope
        wc -l t
        wc -l t u
        wc -lc t
        wc -w bin
        wc -m t
        wc -c d/e/f/Big.TXT u
        wc zero
        wc -l /dev/null t
        uniq t
        uniq -c t
        uniq -d t
        uniq -u t
        uniq -i t
        uniq nope
        cut -d, -f2 csv
        cut -d, -f1,3 csv
        cut -d, -f2- csv
        cut -d, -f-2 csv
        cut -d, -f3,1-2 csv
        cut -s -d, -f1 csv
        cut -d, -f1,2 --output-delimiter=: csv
        cut -c1-3 t
        cut -c 2 t
        cut -b 3- t
        cut -f1 bin
        cut -c1 nope u
        tr a-z A-Z
        tr -d 0-9
        tr -s b
        tr [:lower:] [:upper:]
        tr -cd [:alnum:]
        tr -d [:space:]
        tr -c a-z\\n _
        tr -s [:space:] _
        tr \\n ,
        tr abc x
        tr a-c xyz
        tee out
        tee -a u
        tee out nodir/x
        basename a/b.c .c
        basename a/b/
        basename /
        basename .c .c
        dirname a/b
        dirname a
        dirname /a
        dirname a/b/ /x//y",
    );
    all.push(vec!["cut", "-d ", "-f2", "t"]);
    all.push(vec!["tr", " ", "\\t"]);
    all.push(vec!["cat", "sp ace/file name"]);
    compare(&all, true);
}

#[test]
fn sort_agrees_with_the_bundled_one() {
    let mut all = cases(
        "sort t
        sort
        sort -r t
        sort -u t
        sort -n t
        sort -rn t
        sort -h t
        sort -b t
        sort -s t
        sort -k2 t
        sort -k2,2 t
        sort -k2n t
        sort -k2,2n -k1,1 t
        sort -k2,2nr t
        sort -k2,2h t
        sort -k3,3 -k1,1r t
        sort -u -k2,2n t
        sort -t, -k2 csv
        sort -t, -k2,2n -k1,1 csv
        sort t u csv
        sort -o out t
        sort -o t t
        sort nope t
        sort -n ties
        sort -r ties
        sort -s ties
        sort -u ties
        sort -f ties
        sort -fr ties
        sort -k1,1 ties
        sort -k1,1r ties
        sort -b ties
        sort -ru ties
        sort -sr ties
        sort zero",
    );
    all.push(vec!["sort", "-t ", "-k2,2", "t"]);
    compare(&all, true);
}

#[test]
fn file_commands_agree_with_the_bundled_ones() {
    let mut all = cases(
        "ls
        ls -a
        ls -A
        ls -1 d t
        ls -t
        ls -tr
        ls -S
        ls -r
        ls -R
        ls -F
        ls -p
        ls -d d
        ls -d d empty t
        ls d empty t nope
        ls zero u
        ls -R d empty
        ls -la d/e
        ls -l t u link
        ls -lh d/e/f
        ls -lt d
        ls -l empty
        ls -l dirlink
        ls dirlink
        ls dirlink/
        ls -ld d
        ls broken
        ls -lF broken link dirlink
        mkdir new
        mkdir -p new/a/b d
        mkdir new new/b
        rmdir empty
        rmdir empty d/e/f/none
        touch new u
        touch -c none
        rm t
        rm -f t none
        rm -rf d none
        rm -r d empty
        rm link dirlink broken
        rm -rf dirlink
        cp t new
        cp t u
        cp t empty
        cp t u d
        cp u new
        cp -r d new
        cp -r d empty
        cp -r d/ new
        cp -R d/e empty
        cp -n t u
        cp -f t u
        cp link new
        mv t new
        mv t u
        mv t empty
        mv t u empty
        mv d empty
        mv d new
        mv -n t u
        mv -f t u
        mv link new",
    );
    all.push(vec!["ls", "sp ace"]);
    all.push(vec!["rm", "sp ace/file name"]);
    if !cfg!(windows) {
        compare(&all, true);
    }
    // Refusals. Their wording is only the bundled one while programs may start.
    compare(
        &cases(
            "mkdir d
            mkdir t/x
            mkdir no/x
            rmdir d
            rmdir none
            rm d
            rm none
            cp none x
            mv none x
            touch nodir/x",
        ),
        false,
    );
}

#[test]
fn find_agrees_with_the_bundled_one() {
    let mut all = cases(
        "find
        find .
        find d empty
        find d/
        find . -name *.rs
        find . -iname *.txt
        find . -name [a-b]*
        find . -type f
        find . -type d -empty
        find . -type l
        find . -type f,l -name *i*
        find . -maxdepth 1
        find . -mindepth 2 -maxdepth 3 -type f
        find . -path ./d/* -name *.rs
        find . -not -name *.rs -type f
        find . ! -type d -a -name t
        find . -name t -o -name u
        find . ( -name t -o -name u ) -print
        find . -name d -prune -o -type f -print
        find . -size +1k
        find . -size -2
        find . -size 12c
        find . -mtime +1000
        find . -newer csv
        find . -print0
        find d -depth
        find d -name *.rs -delete
        find d -delete
        find . -empty -type f",
    );
    all.push(vec!["find", "sp ace", "-name", "file*"]);
    compare(&all, true);
}

fn shell(script: &str, off: bool) -> (Option<i32>, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dcl"));
    if off {
        command.env("DEEPSEEK_CODE_NO_SUBPROCESS", "1");
    }
    let (code, out, err, _) = outcome(command.args(["brush", "-c", script]), "C");
    (code, out, err)
}

#[test]
fn commands_work_together_without_a_process() {
    for (script, code, out) in [
        (
            "cat t | sort | uniq -c | sort -rn | head -n 1",
            0,
            "      2 b 10 x\n",
        ),
        // `pipefail` is on, and `cat` ends as if by SIGPIPE.
        (
            "cat d/e/f/Big.TXT d/e/f/Big.TXT | head -n 1",
            141,
            "0123456789abcdef\n",
        ),
        (
            "cat d/e/f/Big.TXT | tee copy | wc -c; cmp=$(wc -c < copy); echo $cmp",
            0,
            "153000\n153000\n",
        ),
        // What one command leaves of a file is there for the next.
        ("{ head -n 1; head -n 1; } < u", 0, "one\ntwo\n"),
        ("(cd d/e; ls) ; ls d/e/f", 0, "f\ntwo.rs\nBig.TXT\n"),
        (
            "for f in $(find d -name '*.rs' | sort); do basename $f .rs; done",
            0,
            "two\none\n",
        ),
        (
            "mkdir a && touch a/b && mv a c && ls c && rm -r c && ls c 2>/dev/null; echo $?",
            0,
            "b\n2\n",
        ),
        ("while :; do echo y; done | head -n 2", 141, "y\ny\n"),
    ] {
        let found = shell(script, true);
        assert_eq!(
            (found.0, found.1.as_str()),
            (Some(code), out),
            "{script}: {}",
            found.2
        );
    }
}

#[test]
fn options_that_are_missing_here_use_the_bundled_command() {
    let (code, out, _) = shell("printf 'v1.10\\nv1.9\\n' | sort -V", false);
    assert_eq!((code, out.as_str()), (Some(0), "v1.9\nv1.10\n"));
    let (code, out, err) = shell("printf 'v1.10\\nv1.9\\n' | sort -V", true);
    assert_eq!((code, out.as_str()), (Some(2), ""));
    assert!(
        err.contains("sort: option -V is not supported while programs are turned off"),
        "{err}"
    );
}

/// Those that serve only while programs are off, against the ones of the system.
#[cfg(target_os = "linux")]
#[test]
fn spare_commands_agree_with_those_of_the_system() {
    let mut all = cases(
        r"grep b t
        grep -n b t
        grep -i A t
        grep -v b t
        grep -c 10 t u
        grep -l one t u
        grep -L one t u
        grep -w 10 t
        grep -x two u
        grep -o [0-9][0-9]* t
        grep -on 10 t
        grep -E ^(a|b) t
        grep ^(a|b) t
        grep \(a\|b\) t
        grep -E [0-9]{2} t
        grep [0-9]\{2\} t
        grep -E a{ t
        grep a* t
        grep *a t
        grep -F .5 t
        grep .5 t
        grep -e one -e two u t
        grep [[:upper:]] t
        grep -E ^[^a-z]+$ t
        grep -A1 -n 9 t
        grep -B1 9 t
        grep -C1 -n lead t
        grep -1 z t
        grep -m1 b t
        grep -h b t u
        grep -H one u
        grep -s x nope t
        grep one nope u
        grep nothing t
        grep -q b t
        grep b
        grep -c b -
        grep -r -h three d
        grep fn d
        sed s/b/X/ t
        sed s/b/X/g t
        sed s/[0-9]/<&>/2 t
        sed -E s/([a-z])\s([0-9]+)/\2-\1/ t
        sed s/\([a-z]\)/[\1]/ t
        sed s/B/x/I t
        sed s,/,+,g csv
        sed s/x*/-/g u
        sed -n 2p t
        sed -n 2,4p t
        sed -n $p t
        sed 2d t
        sed 2,4d t
        sed /10/d t
        sed /10/!d t
        sed -n /A/,/a/p t
        sed -n /a/,$p t
        sed -n 2,+1p t
        sed -n 1~2p t
        sed 3q t
        sed -n /lead/= t
        sed -n s/10/ten/p t
        sed y/ab/xy/ t
        sed -e s/b/1/ -e s/x/2/ t
        sed 2{s/A/Z/;s/y/w/} t
        sed -n /9/{=;p} t
        sed N;s/\n/+/ t
        sed $!N;s/\n/+/ u
        sed n;d t
        sed 1ihead u
        sed 1ahead u
        sed $aend t
        sed 2cnew t
        sed 2,3cnew t
        sed -i s/one/1/ u
        sed -i.bak s/one/1/ u
        sed -i 1d u csv
        sed p nope u
        sed s/a/b/ zero
        seq 3
        seq 2 5
        seq 5 -2 1
        seq 3 1
        date -u -d @0
        date -u -d @86399 +%F_%T
        date -u -d 2024-02-29 +%j-%u-%y
        date -d @1700000000 +%s_%z_%Z
        date -u -d @1700000000 -Iseconds
        date -u -r csv +%Y-%m-%d",
    );
    all.push(vec!["sed", "2a\\\nnew line", "t"]);
    all.push(vec!["sed", "/^$/d; s/ /_/g", "t"]);
    all.push(vec!["sed", "-n", "/b/{\ns/b/c/\np\n}", "t"]);
    all.push(vec!["grep", "-E", "a|b\nz", "t"]);
    let mut wrong = Vec::new();
    for case in &all {
        let expected = outcome(Command::new(case[0]).args(&case[1..]), "C.UTF-8");
        let mut shell = Command::new(env!("CARGO_BIN_EXE_dcl"));
        shell
            .env("DEEPSEEK_CODE_NO_SUBPROCESS", "1")
            .args(["brush", "-c", &quoted(case)]);
        let found = outcome(&mut shell, "C.UTF-8");
        // Only the wording of errors differs.
        if (found.0, &found.1, &found.3) != (expected.0, &expected.1, &expected.3) {
            wrong.push(format!(
                "{case:?}\n  system {:?}\n  here   {:?}",
                (&expected.0, &expected.1, &expected.2),
                (&found.0, &found.1, &found.2)
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differ\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn commands_that_are_not_here_say_why() {
    for (script, code, message) in [
        ("git status", 126, "Starting programs is turned off"),
        (
            "sed -z s/a/b/ t",
            2,
            "sed: option -z is not supported while programs are turned off",
        ),
        (
            "curl ftp://127.0.0.1/x",
            2,
            "curl: ftp:// addresses is not supported",
        ),
    ] {
        let (found, _, err) = shell(script, true);
        assert!(
            found == Some(code) && err.contains(message),
            "{script}: {found:?} {err}"
        );
    }
}

/// Answers `count` requests with what they sent; `/moved` leads to `/end`.
fn echo_server(count: usize) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().take(count) {
            let mut stream = stream.unwrap();
            let mut data = Vec::new();
            let mut chunk = [0; 4096];
            loop {
                let read = stream.read(&mut chunk).unwrap();
                data.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&data).to_lowercase();
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: ")?.parse().ok())
                    .unwrap_or(0);
                if body.len() >= length {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&data).into_owned();
            let path = text.split(' ').nth(1).unwrap().to_owned();
            let status = match path.as_str() {
                "/moved" => "302 Found\r\nLocation: /end",
                "/missing" => "404 Not Found",
                _ => "200 OK",
            };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                text.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(text.as_bytes()).unwrap();
        }
    });
    url
}

#[test]
fn curl_sends_ordinary_requests() {
    let url = echo_server(7);
    let run = |script: &str| shell(&script.replace("URL", &url), true);
    let (code, out, err) = run("curl -s URL/a?b=1");
    assert!(
        code == Some(0) && out.starts_with("GET /a?b=1 HTTP/1.1"),
        "{out}{err}"
    );
    let (_, out, _) = run("curl -s -H 'X-Test: yes' -u me:pass -d a=1 -d b=2 URL/form");
    let lower = out.to_lowercase();
    assert!(
        out.starts_with("POST /form") && out.ends_with("a=1&b=2"),
        "{out}"
    );
    assert!(lower.contains("x-test: yes") && lower.contains("authorization: basic bwu6cgfzcw=="));
    assert!(
        lower.contains("content-type: application/x-www-form-urlencoded"),
        "{out}"
    );
    let (_, out, _) = run("curl -sL URL/moved | head -n 1");
    assert!(out.starts_with("GET /end"), "{out}");
    let (code, out, err) = run("curl -sf URL/missing");
    assert_eq!((code, out.as_str(), err.as_str()), (Some(22), "", ""));
    let (_, out, _) = run("curl -s -o got -w '%{http_code}' URL/file; echo; head -c 9 got");
    assert_eq!(out, "200\nGET /file");
    let (_, out, _) = run("curl -sI URL/head | head -n 1");
    assert_eq!(out, "HTTP/1.1 200 OK\r\n");
    let (code, _, err) = shell("curl -sS --max-time 5 http://127.0.0.1:1/", true);
    assert!(
        code == Some(7) && err.starts_with("curl: (7)"),
        "{code:?} {err}"
    );
}
