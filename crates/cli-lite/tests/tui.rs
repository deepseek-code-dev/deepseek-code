//! The chat in a real pseudo terminal, against a scripted local model.
#![cfg(target_os = "linux")]

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Requests = Arc<Mutex<Vec<Value>>>;

fn call(command: &str) -> Value {
    json!({"finish_reason":"tool_calls", "message":{
        "role":"assistant", "content":"I will check.",
        "tool_calls":[{"type":"function", "id":"c1", "function":{
            "name":"Bash", "arguments":json!({"command":command}).to_string()
        }}]
    }})
}

fn answer(text: &str) -> Value {
    json!({"finish_reason":"stop", "message":{"role":"assistant", "content":text}})
}

/// Answers each request with the next reply. `Null` never answers and a number
/// is an HTTP error.
fn model(replies: Vec<Value>) -> (String, Requests) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", server.local_addr().unwrap());
    let requests = Requests::default();
    let seen = requests.clone();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for reply in replies {
            let (mut conn, _) = server.accept().unwrap();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut len = 0;
            for line in reader.by_ref().lines() {
                let line = line.unwrap().to_ascii_lowercase();
                if line.is_empty() {
                    break;
                }
                if let Some(value) = line.strip_prefix("content-length: ") {
                    len = value.parse().unwrap();
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            seen.lock()
                .unwrap()
                .push(serde_json::from_slice(&body).unwrap());
            if reply.is_null() {
                held.push(conn);
                continue;
            }
            let status = reply.as_u64().unwrap_or(200);
            let body = json!({"choices":[reply]}).to_string();
            write!(
                conn,
                "HTTP/1.1 {status} x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
        std::thread::sleep(Duration::from_secs(60));
        drop(held);
    });
    (base, requests)
}

struct Terminal {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    screen: Arc<Mutex<vt100::Parser>>,
    child: Box<dyn Child + Send + Sync>,
    _home: tempfile::TempDir,
}

impl Terminal {
    fn start(base: &str, columns: u16, options: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        let size = PtySize {
            rows: 30,
            cols: columns,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = native_pty_system().openpty(size).unwrap();
        let mut command = CommandBuilder::new("/bin/bash");
        // The shell shows afterwards whether the terminal was restored.
        command.args(["-c", "\"$0\" $1; echo \"left=$?\"; stty -a; exec sleep 60"]);
        command.arg(env!("CARGO_BIN_EXE_dclite"));
        command.arg(options);
        command.env_clear();
        for (key, value) in [
            ("PATH", "/usr/local/bin:/usr/bin:/bin"),
            ("TERM", "xterm-256color"),
            ("DC_URL", base),
            ("DC_MODEL", "local"),
        ] {
            command.env(key, value);
        }
        command.env("HOME", home.path());
        command.cwd(home.path());
        let child = pair.slave.spawn_command(command).unwrap();
        let screen = Arc::new(Mutex::new(vt100::Parser::new(30, columns, 500)));
        let mut reader = pair.master.try_clone_reader().unwrap();
        let shown = screen.clone();
        std::thread::spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(size @ 1..) = reader.read(&mut bytes) {
                shown.lock().unwrap().process(&bytes[..size]);
            }
        });
        let terminal = Self {
            writer: pair.master.take_writer().unwrap(),
            master: pair.master,
            screen,
            child,
            _home: home,
        };
        terminal.wait("❯");
        terminal
    }

    fn text(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    fn until(&self, what: &str, done: impl Fn(&str) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !done(&self.text()) {
            assert!(Instant::now() < deadline, "no {what} in:\n{}", self.text());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait(&self, text: &str) {
        self.until(text, |shown| shown.contains(text));
    }

    /// The input line is the last one and holds `text`.
    fn wait_input(&self, text: &str) {
        let line = format!("❯ {text}");
        self.until(&line, |shown| {
            shown.trim_end().lines().last().map(str::trim_end) == Some(line.trim_end())
        });
    }

    fn keys(&mut self, keys: &str) {
        self.writer.write_all(keys.as_bytes()).unwrap();
        self.writer.flush().unwrap();
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn messages(requests: &Requests, index: usize) -> Vec<Value> {
    requests.lock().unwrap()[index]["messages"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn a_chat_runs_approved_commands_and_remembers_the_conversation() {
    let (base, requests) = model(vec![
        call("printf '中文 %s' ok; exit 3"),
        answer("# Done\n\nIt is **fine**."),
        answer("second"),
        answer("third"),
    ]);
    let mut terminal = Terminal::start(&base, 60, "--ask");
    // A paste keeps its line break and is not sent by it.
    terminal.keys("\x1b[200~first\rline 中文\x1b[201~");
    terminal.wait("  line 中文");
    assert!(requests.lock().unwrap().is_empty());
    terminal.keys("\r");
    terminal.wait("y = run");
    let shown = terminal.text();
    assert!(shown.contains("I will check."), "{shown}");
    assert!(shown.contains("  printf '中文 %s' ok; exit 3"), "{shown}");
    terminal.keys("y");
    terminal.wait("It is fine.");
    let shown = terminal.text();
    assert!(shown.contains("  中文 ok"), "{shown}");
    assert!(shown.contains("exit code 3"), "{shown}");
    assert!(!shown.contains("Thinking"), "{shown}");
    terminal.keys("again\r");
    terminal.wait("second");
    let sent = messages(&requests, 2);
    let roles: Vec<_> = sent.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "assistant", "tool", "assistant", "user"]);
    assert_eq!(sent[0]["content"], "first\nline 中文");
    assert!(sent[2]["content"].as_str().unwrap().contains("中文 ok"));
    terminal.wait_input("");
    terminal.keys("/new\r");
    terminal.wait("New chat.");
    terminal.keys("fresh\r");
    terminal.wait("third");
    assert_eq!(messages(&requests, 3).len(), 1);
    terminal.wait_input("");
    terminal.keys("/exit\r");
    terminal.wait("left=0");
    terminal.wait(" echo ");
    let shown = terminal.text();
    assert!(
        shown.contains(" icanon") && !shown.contains("-icanon"),
        "{shown}"
    );
}

#[test]
fn a_refused_command_never_runs_and_the_chat_goes_on() {
    let (base, requests) = model(vec![call("touch ran"), answer("understood")]);
    let mut terminal = Terminal::start(&base, 80, "--ask");
    // The y typed before the question must not answer it.
    terminal.keys("go\ryyy");
    terminal.wait("y = run");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(requests.lock().unwrap().len(), 1);
    terminal.keys("n");
    terminal.wait("Command refused.");
    terminal.wait_input("");
    assert!(!terminal._home.path().join("ran").exists());
    terminal.keys("why\r");
    terminal.wait("understood");
    let sent = messages(&requests, 1);
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[2]["tool_call_id"], "c1");
    assert!(sent[2]["content"].as_str().unwrap().contains("refused"));
}

#[test]
fn ctrl_c_stops_a_request_and_a_command_and_leaves_from_an_empty_input() {
    let (base, requests) = model(vec![
        Value::Null,
        json!(500),
        call("sleep 47.25"),
        answer("ok"),
    ]);
    let mut terminal = Terminal::start(&base, 80, "--ask");
    terminal.keys("slow\r");
    terminal.wait("Thinking");
    terminal.until("request", |_| requests.lock().unwrap().len() == 1);
    terminal.keys("\x03");
    terminal.wait("Interrupted.");
    // Nothing was answered, so the prompt is back.
    terminal.wait_input("slow");
    terminal.keys("\r");
    terminal.wait("Model request failed");
    terminal.wait_input("slow");
    terminal.keys("\r");
    terminal.wait("y = run");
    assert_eq!(messages(&requests, 2).len(), 1);
    terminal.keys("y");
    terminal.wait("Running");
    let running = || {
        std::fs::read_dir("/proc").unwrap().flatten().any(|entry| {
            std::fs::read(entry.path().join("cmdline"))
                .is_ok_and(|line| line == b"sleep\x0047.25\0")
        })
    };
    terminal.until("sleep", |_| running());
    terminal.keys("\x03");
    terminal.until("second stop", |shown| {
        shown.matches("Interrupted.").count() == 2
    });
    terminal.until("end of sleep", |_| !running());
    terminal.wait_input("");
    terminal.keys("next\r");
    terminal.wait("ok");
    assert_eq!(messages(&requests, 3).len(), 4);
    terminal.wait_input("");
    terminal.keys("draft\x03");
    terminal.wait_input("");
    terminal.keys("\x03");
    terminal.wait("Press Ctrl+C again");
    terminal.keys("\x03");
    terminal.wait("left=0");
}

#[test]
fn commands_run_without_asking_unless_the_chat_asks() {
    let (base, requests) = model(vec![call("echo by-default"), answer("first")]);
    let mut terminal = Terminal::start(&base, 100, "");
    terminal.wait("without asking");
    terminal.keys("go\r");
    terminal.wait("first");
    let shown = terminal.text();
    assert!(
        shown.contains("  echo by-default") && !shown.contains("y = run"),
        "{shown}"
    );
    let result = messages(&requests, 1)[2]["content"].to_string();
    assert!(result.contains("by-default"), "{result}");

    // `a` covers the rest of one chat only.
    let (base, _) = model(vec![
        call("echo one"),
        call("echo two"),
        answer("done"),
        call("echo three"),
    ]);
    let mut terminal = Terminal::start(&base, 100, "--ask");
    terminal.keys("go\r");
    terminal.wait("y = run");
    terminal.keys("a");
    terminal.wait("done");
    assert_eq!(terminal.text().matches("y = run").count(), 1);
    terminal.wait_input("");
    terminal.keys("/new\r");
    terminal.wait("New chat.");
    terminal.keys("go\r");
    terminal.until("a second question", |shown| {
        shown.matches("y = run").count() == 2
    });
}

#[test]
fn compact_replaces_the_conversation_by_a_summary() {
    let (base, requests) = model(vec![
        answer("first answer"),
        json!(500),
        answer("THE SUMMARY"),
        json!(500),
        answer("second answer"),
    ]);
    let mut terminal = Terminal::start(&base, 100, "");
    terminal.keys("/compact\r");
    terminal.wait("Nothing to compress.");
    terminal.keys("remember 41\r");
    terminal.wait("first answer");
    terminal.wait_input("");
    // A failure keeps the conversation as it is.
    terminal.keys("/compact\r");
    terminal.wait("Cannot compress the context");
    terminal.wait_input("");
    terminal.keys("/compact\r");
    terminal.wait("Context compressed");
    let asked = messages(&requests, 2)[0]["content"].to_string();
    assert!(
        asked.contains("remember 41") && asked.contains("first answer"),
        "{asked}"
    );
    terminal.wait_input("");
    // Taking back an unanswered prompt does not lose the summary.
    terminal.keys("next\r");
    terminal.wait("Model request failed");
    terminal.wait_input("next");
    terminal.keys("\r");
    terminal.wait("second answer");
    let sent = messages(&requests, 4);
    assert_eq!(sent.len(), 1);
    let sent = sent[0]["content"].as_str().unwrap();
    assert!(
        sent.contains("THE SUMMARY") && sent.ends_with("next"),
        "{sent}"
    );
}

#[test]
fn long_input_survives_a_narrower_terminal() {
    let (base, requests) = model(vec![answer("ok")]);
    let mut terminal = Terminal::start(&base, 60, "--ask");
    let text = "0123456789".repeat(9);
    terminal.keys(&text);
    terminal.until("two rows", |shown| {
        shown
            .lines()
            .filter(|line| line.contains("0123456789"))
            .count()
            == 2
    });
    let size = PtySize {
        rows: 30,
        cols: 30,
        pixel_width: 0,
        pixel_height: 0,
    };
    terminal
        .screen
        .lock()
        .unwrap()
        .screen_mut()
        .set_size(30, 30);
    terminal.master.resize(size).unwrap();
    terminal.keys("\x7f\x7fxy");
    terminal.wait("xy");
    terminal.keys("\r");
    terminal.wait("ok");
    let sent = messages(&requests, 0);
    assert_eq!(sent[0]["content"], format!("{}xy", &text[..88]));
}

/// Both wait when the program looks: the resize first, then the key. It runs
/// itself again in a terminal to control that order.
#[test]
fn a_key_that_arrives_with_a_resize_is_read_at_once() {
    use crossterm::{event, terminal};
    const NAME: &str = "a_key_that_arrives_with_a_resize_is_read_at_once";
    if std::env::var_os("RESIZE_CHILD").is_some() {
        terminal::enable_raw_mode().unwrap();
        event::poll(Duration::ZERO).unwrap();
        assert_eq!(unsafe { libc::raise(libc::SIGWINCH) }, 0);
        println!("press");
        let mut input = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { libc::poll(&mut input, 1, 10_000) }, 1);
        let mut seen = Vec::new();
        while event::poll(Duration::from_secs(1)).unwrap() {
            seen.push(match event::read().unwrap() {
                event::Event::Resize(..) => "resize",
                event::Event::Key(_) => "key",
                _ => "other",
            });
        }
        println!("seen: {}.", seen.join(" "));
        return;
    }
    let pair = native_pty_system().openpty(PtySize::default()).unwrap();
    let mut command = CommandBuilder::new(std::env::current_exe().unwrap());
    command.args(["--exact", NAME, "--nocapture"]);
    command.env("RESIZE_CHILD", "1");
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let mut writer = pair.master.take_writer().unwrap();
    let (mut shown, mut bytes, mut pressed) = (String::new(), [0; 4096], false);
    while let Ok(size @ 1..) = reader.read(&mut bytes) {
        shown.push_str(&String::from_utf8_lossy(&bytes[..size]));
        if !pressed && shown.contains("press") {
            writer.write_all(b"x").unwrap();
            pressed = true;
        }
    }
    child.wait().unwrap();
    assert!(shown.contains("seen: resize key."), "{shown}");
}

#[test]
fn without_a_terminal_a_prompt_is_required() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_dclite"))
        .env_clear()
        .env("DC_URL", "http://127.0.0.1:1/v1")
        .env("DC_MODEL", "local")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("-p 'prompt'"));
}
