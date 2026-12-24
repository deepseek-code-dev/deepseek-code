//! Scripts that must behave as they do in bash, and scripts that must fail
//! without taking down the process they share with the rest of the program.
//! On Unix every expectation is checked against the system's bash 4.4 or later too.

use super::execute;
use std::time::{Duration, Instant};

/// A script, its exit status and its standard output.
type Case = (&'static str, i32, &'static str);

const CASES: &[Case] = &[
    // A stage ends when nothing reads its output any more.
    ("while :; do echo y; done | head -n 2; echo done", 0, "y\ny\ndone\n"),
    ("(while :; do printf 'y\\n'; done; : > no) | head -n 1; ls no 2>/dev/null; echo done", 0, "y\ndone\n"),
    (
        "{ trap '' PIPE; while echo y; do :; done 2>/dev/null; echo left > on; } | head -n 1; cat on",
        0,
        "y\nleft\n",
    ),
    // Job control.
    ("(exit 4) & wait $!; echo $?", 0, "4\n"),
    ("(exit 4) & p=$!; (exit 5) & q=$!; wait $p; echo $?; wait $q; echo $?", 0, "4\n5\n"),
    ("(exit 4) & (exit 5) & wait; echo $?", 0, "0\n"),
    ("(exit 4) & p=$!; wait; wait $p 2>/dev/null; echo $?", 0, "127\n"),
    ("(exit 4) & wait -n; echo $?; wait -n; echo $?", 0, "4\n127\n"),
    ("(exit 4) & p=$!; wait -n -p got; [ $got = $p ] && echo same", 0, "same\n"),
    ("(exit 4) & wait %1; echo $?", 0, "4\n"),
    ("wait 99999999 2>/dev/null; echo $?", 0, "127\n"),
    ("sleep 30 & kill $!; wait $! 2>/dev/null; echo $?", 0, "143\n"),
    ("(while :; do :; done) & kill $!; wait $! 2>/dev/null; echo $?", 0, "143\n"),
    ("(sleep 30; echo no) & kill -9 $!; wait $! 2>/dev/null; echo $?", 0, "137\n"),
    ("sleep 30 & kill -0 $! && echo alive; kill $!; wait 2>/dev/null; kill -0 $! 2>/dev/null || echo gone", 0, "alive\ngone\n"),
    ("[ -n \"$!\" ] || echo none; : & [ -n \"$!\" ] && echo some", 0, "none\nsome\n"),
    ("[ $$ = $BASHPID ] && echo main; ([ $$ != $BASHPID ] && echo sub)", 0, "main\nsub\n"),
    ("a=$$; b=$(echo $$); [ $a = $b ] && echo same", 0, "same\n"),
    // Traps.
    ("trap 'echo term' TERM; kill -TERM $$; echo after", 0, "term\nafter\n"),
    ("trap '' TERM; kill $$; echo alive", 0, "alive\n"),
    ("trap 'echo usr; exit 3' INT; kill -INT $$; echo no", 3, "usr\n"),
    ("trap 'echo bye' EXIT; echo hi", 0, "hi\nbye\n"),
    ("trap 'echo term' TERM; (sleep 0.3; kill $$) & while ! [ $x ]; do sleep 0.1; i=$((i+1)); [ $i -gt 8 ] && x=1; done; echo end", 0, "term\nend\n"),
    ("trap 'echo got' TERM; (sleep 0.3; kill $$) & sleep 30 & wait $!; echo $?; kill $!", 0, "got\n143\n"),
    // Process substitution and coprocesses.
    ("mapfile -t L < <(printf 'x\\ny\\n'); echo ${#L[@]} ${L[1]}", 0, "2 y\n"),
    ("while read -r l; do echo \"<$l>\"; done < <(echo a; sleep 0.1; echo b)", 0, "<a>\n<b>\n"),
    ("n=0; while read -r l; do n=$((n+1)); done < <(for i in {1..20000}; do echo line $i; done); echo $n", 0, "20000\n"),
    ("diff <(echo a) <(echo b) >/dev/null; echo $?", 0, "1\n"),
    ("coproc cat; echo hi >&${COPROC[1]}; read -r l <&${COPROC[0]}; echo $l", 0, "hi\n"),
    ("coproc C { while read -r l; do echo \"[$l]\"; done; }; echo a >&${C[1]}; read -r l <&${C[0]}; echo $l; p=$C_PID; kill $p; wait $p 2>/dev/null; echo $?", 0, "[a]\n143\n"),
    // Globbing, select.
    ("mkdir -p g/h/i g/.x; touch g/1.t g/h/2.t g/h/i/3.t g/.x/4.t; shopt -s globstar; echo g/**/*.t; echo g/**; echo g/**/", 0,
     "g/1.t g/h/2.t g/h/i/3.t\ng/ g/1.t g/h g/h/2.t g/h/i g/h/i/3.t\ng/ g/h/ g/h/i/\n"),
    ("cd g; shopt -s globstar; echo **; shopt -u globstar; echo **/*.t", 0, "1.t h h/2.t h/i h/i/3.t\nh/2.t\n"),
    ("select x in a b; do echo $x $REPLY; break; done 2>/dev/null <<< 2", 0, "b 2\n"),
    ("PS3='? '; select x in a b; do echo \"$x\"; done 2>&1 <<< 9", 1, "1) a\n2) b\n? \n? \n"),
    // Language basics that the changes above touch.
    ("f(){ local x=1; return 3; }; f; echo $?", 0, "3\n"),
    ("set -e; false; echo no", 1, ""),
    ("set -euo pipefail; false | true; echo no", 1, ""),
    ("for i in 1 2 3; do (sleep 0.1; echo $i) & done | { while read -r x; do n=$((n+x)); done; echo $n; }; wait", 0, "6\n"),
    ("s=abc.tar.gz; echo ${s%%.*} ${s#*.} ${s/abc/X} ${s^^} ${#s}", 0, "abc tar.gz X.tar.gz ABC.TAR.GZ 10\n"),
    ("echo {1..5} {a,b}{1,2} {01..03}", 0, "1 2 3 4 5 a1 a2 b1 b2 01 02 03\n"),
    ("exec 3>o; echo hi >&3; exec 3>&-; cat o", 0, "hi\n"),
    ("x=$(false); echo $?", 0, "1\n"),
    ("f(){ [ $1 = 0 ] || f $(($1-1)); }; f 300; echo ok", 0, "ok\n"),
];

async fn run(script: &str, cwd: &std::path::Path, seconds: u64) -> (i32, String, String) {
    try_run(script, cwd, seconds).await.unwrap()
}

/// As [`run`], but a script that doesn't end in time is an error.
async fn try_run(
    script: &str,
    cwd: &std::path::Path,
    seconds: u64,
) -> Result<(i32, String, String), String> {
    let started = Instant::now();
    let name: String = script.chars().take(60).collect();
    // Scripts here run without the tool's default `pipefail`, like `bash -c`.
    let script = format!("set +o pipefail\n{script}");
    let out = execute(&script, cwd, Duration::from_secs(seconds), None).await;
    let took = started.elapsed();
    if took > Duration::from_secs(3) {
        eprintln!("slow: {took:?} {name:?}");
    }
    let out = out.map_err(|error| format!("{name}: {error}"))?;
    if out.timed_out {
        return Err(format!(
            "timed out after {took:?}: {name}\n  {:?}",
            out.stdout
        ));
    }
    Ok((out.exit_code, out.stdout, out.stderr))
}

#[cfg(unix)]
fn system_bash(script: &str, cwd: &std::path::Path) -> Option<(i32, String)> {
    let version = "((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 502))";
    let new = std::process::Command::new("bash")
        .args(["-c", version])
        .status();
    if !new.is_ok_and(|status| status.success()) {
        return None;
    }
    let out = std::process::Command::new("bash")
        .args(["-c", script])
        .current_dir(cwd)
        .output()
        .ok()?;
    Some((
        out.status.code()?,
        String::from_utf8_lossy(&out.stdout).into_owned(),
    ))
}

#[tokio::test(flavor = "multi_thread")]
async fn scripts_behave_as_in_bash() {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    let reference = tempfile::tempdir().unwrap();
    let mut wrong = Vec::new();
    for (script, status, stdout) in CASES {
        #[cfg(unix)]
        if let Some(bash) = system_bash(script, reference.path()) {
            if bash != (*status, (*stdout).to_owned()) {
                wrong.push(format!("bash itself: {script}\n  {bash:?}"));
            }
        }
        match try_run(script, dir.path(), 20).await {
            Ok((got, out, _)) if got == *status && out == *stdout => {}
            Ok(got) => wrong.push(format!("{script}\n  {got:?}")),
            Err(error) => wrong.push(error),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Each of these aborted the whole process, or would use up its memory or threads.
/// A redirection opens its file in this process, and closing a database here
/// would release the locks SQLite holds on it. Programs open it by themselves.
#[tokio::test(flavor = "multi_thread")]
async fn redirections_leave_a_database_in_use_alone() {
    let dir = tempfile::tempdir().unwrap();
    let db = rusqlite::Connection::open(dir.path().join("live.db")).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES(1);")
        .unwrap();
    std::fs::write(dir.path().join("plain.db"), "text\n").unwrap();
    for script in [
        "cat < live.db",
        "echo x > live.db",
        "echo x >> live.db-wal",
        "cat <> live.db",
        "echo x &> live.db",
        "while read -r l; do :; done < live.db-shm",
        ". ./live.db",
    ] {
        let (status, _, err) = run(script, dir.path(), 20).await;
        assert_ne!(status, 0, "{script}");
        // `source` only says that it failed.
        let reason = if script.starts_with('.') { "failed to source" } else { "query it with sqlite3" };
        assert!(err.contains(reason), "{script}: {err}");
    }
    let (status, out, err) = run("wc -c live.db && cat < plain.db", dir.path(), 20).await;
    assert_eq!(status, 0, "{err}");
    assert!(out.ends_with("text\n"), "{out}");
    let rows: i64 = db.query_row("SELECT count(*) FROM t", [], |row| row.get(0)).unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn runaway_scripts_fail_alone() {
    let dir = tempfile::tempdir().unwrap();
    let deep = format!("echo {}1{}", "$((".repeat(20000), "))".repeat(20000));
    let groups = format!("{} echo x {}", "(".repeat(20000), ")".repeat(20000));
    let scripts = [
        "f(){ f; }; f",
        "f(){ x=$(f) || exit; }; f",
        "f(){ (f); }; f",
        "x=aaaaaaaaaaaaaaaa; while :; do x=$x$x; done",
        "x=aaaaaaaaaaaaaaaa; while :; do x+=$x; done",
        "echo {1..300000000} >/dev/null",
        "x=$(yes); echo no",
        "eval 'f(){ eval f; }'; f",
        deep.as_str(),
        groups.as_str(),
    ];
    for script in scripts {
        let name = &script[..script.len().min(60)];
        let (status, out, err) = run(script, dir.path(), 120).await;
        assert_ne!(status, 0, "{name}: {out:.200} {err:.200}");
        assert!(!err.is_empty(), "{name}: no message");
    }
    // The process is alive and later scripts run as usual.
    assert_eq!(run("echo fine", dir.path(), 10).await.1, "fine\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_cannot_kill_its_host() {
    let dir = tempfile::tempdir().unwrap();
    let host = std::process::id();
    let (_, out, _) = run(
        &format!(
            "kill -9 {host} 2>/dev/null || echo refused; kill -9 -1 2>/dev/null || echo refused"
        ),
        dir.path(),
        10,
    )
    .await;
    assert_eq!(out, "refused\nrefused\n");
    let (status, out, _) = run("echo a; kill -9 $$; echo b", dir.path(), 10).await;
    assert_eq!((status, out.as_str()), (137, "a\n"));
    let (status, out, _) = run("trap 'echo bye' EXIT; kill $$; echo b", dir.path(), 10).await;
    assert_eq!((status, out.as_str()), (143, "bye\n"));
}

/// A builtin that waits for input blocks its thread, so only the far end can free it.
#[tokio::test(flavor = "multi_thread")]
async fn blocked_builtins_stop_at_the_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let mut wrong = Vec::new();
    for script in [
        "read x < <(sleep 60)",
        "sleep 60 | while read x; do :; done",
        "coproc cat; read x <&${COPROC[0]}",
        "wait $(sleep 60)",
        "sleep 60 & wait",
        "(while :; do :; done) & wait",
    ] {
        let started = Instant::now();
        let out = execute(script, dir.path(), Duration::from_secs(1), None).await;
        let took = started.elapsed();
        if took >= Duration::from_secs(5) || !out.as_ref().is_ok_and(|out| out.timed_out) {
            wrong.push(format!(
                "{script}: {took:?} {:?}",
                out.map(|out| out.exit_code)
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
