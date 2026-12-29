//! A local test site for the native Browser, in plain Rust with no
//! dependencies. One listener on 127.0.0.1 answers as two sites:
//! `base` (http://127.0.0.1:PORT) and `other` (http://localhost:PORT). Chrome
//! puts the two in different site instances, so a page of one framed by the
//! other runs in its own renderer process (an out-of-process iframe).
//!
//! Every POST to `/api/...` is counted per name, so tests can prove that an
//! action ran once and was not replayed. Pages use `{{BASE}}` and `{{OTHER}}`
//! for the two origins. Nothing here is site-specific: the pages stand for
//! common patterns (multi-step sign-in, one-time codes, checkout dialogs,
//! cross-site sign-in frames, shadow DOM, SPA routes).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct State {
    counts: HashMap<String, usize>,
    bodies: HashMap<String, Vec<String>>,
}

/// A running fixture site. It stops when the test process ends.
#[derive(Clone)]
pub struct Site {
    /// http://127.0.0.1:PORT
    pub base: String,
    /// http://localhost:PORT, a different site for Chrome.
    pub other: String,
    state: Arc<Mutex<State>>,
}

impl Site {
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    pub fn other_url(&self, path: &str) -> String {
        format!("{}{path}", self.other)
    }

    /// How often `POST /api/NAME` was received.
    pub fn count(&self, name: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .counts
            .get(name)
            .copied()
            .unwrap_or(0)
    }

    /// Bodies of every `POST /api/NAME`, oldest first.
    pub fn bodies(&self, name: &str) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .bodies
            .get(name)
            .cloned()
            .unwrap_or_default()
    }
}

/// The page files, by path without query.
fn page(path: &str) -> Option<&'static str> {
    Some(match path {
        "/" | "/form" => include_str!("../pages/form.html"),
        "/login" => include_str!("../pages/login.html"),
        "/xlogin" => include_str!("../pages/xlogin.html"),
        "/auth" => include_str!("../pages/auth.html"),
        "/checkout" => include_str!("../pages/checkout.html"),
        "/terms" => include_str!("../pages/terms.html"),
        "/shadow" => include_str!("../pages/shadow.html"),
        "/nested" => include_str!("../pages/nested.html"),
        "/frame-a" => include_str!("../pages/frame-a.html"),
        "/frame-b" => include_str!("../pages/frame-b.html"),
        "/spa" => include_str!("../pages/spa.html"),
        "/sensitive" => include_str!("../pages/sensitive.html"),
        "/large" => include_str!("../pages/large.html"),
        "/random-login" => include_str!("../pages/random-login.html"),
        "/popup" => include_str!("../pages/popup.html"),
        "/oauth" => include_str!("../pages/oauth.html"),
        "/dialogs" => include_str!("../pages/dialogs.html"),
        "/files" => include_str!("../pages/files.html"),
        "/profile" => include_str!("../pages/profile.html"),
        "/disconnect" => include_str!("../pages/disconnect.html"),
        "/challenge" => include_str!("../pages/challenge.html"),
        "/list" => include_str!("../pages/list.html"),
        _ => return None,
    })
}

struct Request {
    method: String,
    path: String,
    query: String,
    cookie: String,
    body: String,
    proxied: bool,
}

fn read(stream: &TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_owned();
    let mut target = parts.next()?.to_owned();
    // A request through this server as an HTTP proxy names the whole address.
    let proxied = target.starts_with("http://");
    if proxied {
        let rest = &target["http://".len()..];
        target = rest.find('/').map_or_else(|| "/".to_owned(), |at| rest[at..].to_owned());
    }
    let (path, query) = target
        .split_once('?')
        .map_or((target.clone(), String::new()), |(p, q)| {
            (p.to_owned(), q.to_owned())
        });
    let (mut length, mut cookie) = (0usize, String::new());
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
            break;
        }
        let lower = header.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            length = v.trim().parse().unwrap_or(0);
        } else if lower.starts_with("cookie:") {
            cookie = header[7..].trim().to_owned();
        }
    }
    let mut body = vec![0; length.min(1 << 20)];
    reader.read_exact(&mut body).ok()?;
    Some(Request {
        method,
        path,
        query,
        cookie,
        body: String::from_utf8_lossy(&body).into_owned(),
        proxied,
    })
}

fn param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
}

fn respond(stream: &mut TcpStream, status: &str, kind: &str, extra: &str, body: &[u8]) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n{extra}Connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(body);
}

/// The fixed sign-in rules: account `alice`, password `right-pass`, code `123456`.
fn login_step(body: &str) -> (&'static str, &'static str) {
    let field = |key: &str| {
        let needle = format!("\"{key}\":\"");
        body.find(&needle).map(|at| {
            let rest = &body[at + needle.len()..];
            rest[..rest.find('"').unwrap_or(rest.len())].to_owned()
        })
    };
    match field("step").as_deref() {
        Some("account") if field("value").as_deref() == Some("alice") => {
            ("200 OK", r#"{"next":"password"}"#)
        }
        Some("account") => ("404 Not Found", r#"{"error":"No account with that name"}"#),
        Some("password") if field("value").as_deref() == Some("right-pass") => {
            ("200 OK", r#"{"next":"code"}"#)
        }
        Some("password") => ("401 Unauthorized", r#"{"error":"Incorrect password"}"#),
        Some("code") if field("value").as_deref() == Some("123456") => {
            ("200 OK", r#"{"next":"done"}"#)
        }
        Some("code") => ("401 Unauthorized", r#"{"error":"The code is not correct"}"#),
        _ => ("400 Bad Request", r#"{"error":"bad request"}"#),
    }
}

fn serve(mut stream: TcpStream, base: String, other: String, state: Arc<Mutex<State>>) {
    let Some(request) = read(&stream) else { return };
    if request.proxied {
        *state.lock().unwrap().counts.entry("proxied".to_owned()).or_default() += 1;
    }
    let fill = |text: &str| text.replace("{{BASE}}", &base).replace("{{OTHER}}", &other);
    if request.method == "POST" {
        if let Some(name) = request.path.strip_prefix("/api/") {
            {
                let mut state = state.lock().unwrap();
                *state.counts.entry(name.to_owned()).or_default() += 1;
                state
                    .bodies
                    .entry(name.to_owned())
                    .or_default()
                    .push(request.body.clone());
            }
            // The server took the order, then the connection drops: the page
            // cannot tell whether it went through.
            if param(&request.query, "drop") == Some("1") {
                let _ = stream.shutdown(std::net::Shutdown::Both);
                return;
            }
            if let Some(ms) = param(&request.query, "delay").and_then(|v| v.parse().ok()) {
                std::thread::sleep(Duration::from_millis(ms));
            }
            let (status, reply) = match name {
                "login" | "auth" => login_step(&request.body),
                // The identity step can succeed while the application's own
                // session callback fails, as some sites answer with 5xx codes.
                "callback" if param(&request.query, "fail") == Some("1") => (
                    "541 Application Error",
                    r#"{"error":"session_not_created"}"#,
                ),
                "callback" => ("200 OK", r#"{"ok":true}"#),
                _ => ("200 OK", ""),
            };
            let body = if reply.is_empty() {
                format!("received: {}", request.body)
            } else {
                reply.to_owned()
            };
            let kind = if reply.is_empty() {
                "text/plain; charset=utf-8"
            } else {
                "application/json"
            };
            let extra = if name == "auth" {
                // The identity frame allows its cross-site parent to call it.
                format!("Access-Control-Allow-Origin: {base}\r\n")
            } else {
                String::new()
            };
            respond(&mut stream, status, kind, &extra, body.as_bytes());
            return;
        }
    }
    let delay = param(&request.query, "ms").and_then(|v| v.parse().ok());
    match request.path.as_str() {
        "/slow" => {
            std::thread::sleep(Duration::from_millis(delay.unwrap_or(3000)));
            respond(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                "",
                b"<!doctype html><title>slow page</title><h1>Loaded late</h1>",
            );
        }
        "/hang" => std::thread::sleep(Duration::from_secs(120)),
        "/api/items" => {
            if let Some(ms) = delay {
                std::thread::sleep(Duration::from_millis(ms));
            }
            respond(
                &mut stream,
                "200 OK",
                "application/json",
                "",
                br#"{"items":["a","b","c"]}"#,
            );
        }
        "/cookie/set" => respond(
            &mut stream,
            "200 OK",
            "text/html; charset=utf-8",
            "Set-Cookie: fixture=persisted; Path=/; Max-Age=86400\r\n",
            b"<!doctype html><title>cookie set</title><p id=done>set</p>",
        ),
        "/cookie/get" => {
            let shown = if request.cookie.contains("fixture=persisted") {
                "persisted"
            } else {
                "none"
            };
            let page = format!("<!doctype html><title>cookie</title><p id=cookie>{shown}</p>");
            respond(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                "",
                page.as_bytes(),
            );
        }
        "/report.txt" => respond(
            &mut stream,
            "200 OK",
            "text/plain",
            "Content-Disposition: attachment; filename=\"report.txt\"\r\n",
            b"fixture report\n",
        ),
        path => match page(path) {
            Some(text) => {
                respond(
                    &mut stream,
                    "200 OK",
                    "text/html; charset=utf-8",
                    "",
                    fill(text).as_bytes(),
                );
            }
            None => respond(
                &mut stream,
                "404 Not Found",
                "text/html",
                "",
                b"<!doctype html><title>not found</title>",
            ),
        },
    }
}

/// Starts the site on a free port.
/// The folder of a test extension shipped with the fixtures: "proxy-settings"
/// (a proxy switcher with options and popup pages) or "notes".
pub fn extension_dir(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("extensions").join(name)
}

pub fn start() -> Site {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the fixture site");
    let port = listener.local_addr().unwrap().port();
    let site = Site {
        base: format!("http://127.0.0.1:{port}"),
        other: format!("http://localhost:{port}"),
        state: Arc::default(),
    };
    let (base, other, state) = (site.base.clone(), site.other.clone(), site.state.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (base, other, state) = (base.clone(), other.clone(), state.clone());
            std::thread::spawn(move || serve(stream, base, other, state));
        }
    });
    site
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(url: &str) -> (String, String) {
        let rest = url.strip_prefix("http://").unwrap();
        let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let port = host.rsplit(':').next().unwrap();
        let mut stream = TcpStream::connect(("127.0.0.1", port.parse::<u16>().unwrap())).unwrap();
        write!(
            stream,
            "GET {} HTTP/1.1\r\nHost: {host}\r\n\r\n",
            if path.is_empty() { "/" } else { path }
        )
        .unwrap();
        let mut text = String::new();
        stream.read_to_string(&mut text).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        (head.to_owned(), body.to_owned())
    }

    fn post(site: &Site, path: &str, body: &str) -> String {
        let port = site.base.rsplit(':').next().unwrap();
        let mut stream = TcpStream::connect(("127.0.0.1", port.parse::<u16>().unwrap())).unwrap();
        write!(
            stream,
            "POST {path} HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut text = String::new();
        let _ = stream.read_to_string(&mut text);
        text
    }

    #[test]
    fn every_page_is_served_with_both_origins_filled_in() {
        let site = start();
        for path in [
            "/form",
            "/login",
            "/xlogin",
            "/auth",
            "/checkout",
            "/terms",
            "/shadow",
            "/nested",
            "/frame-a",
            "/frame-b",
            "/spa",
            "/sensitive",
            "/large",
            "/random-login",
            "/popup",
            "/oauth",
            "/dialogs",
            "/files",
            "/profile",
            "/disconnect",
            "/challenge",
            "/list",
        ] {
            let (head, body) = get(&site.url(path));
            assert!(head.starts_with("HTTP/1.1 200"), "{path}: {head}");
            assert!(!body.contains("{{"), "{path} has an unfilled origin");
            assert!(body.contains("<title>"), "{path} has a title");
        }
        assert!(get(&site.url("/missing")).0.starts_with("HTTP/1.1 404"));
        assert!(get(&site.url("/xlogin")).1.contains(&site.other));
    }

    #[test]
    fn sign_in_steps_follow_fixed_rules_and_are_counted() {
        let site = start();
        assert!(
            post(&site, "/api/login", r#"{"step":"account","value":"alice"}"#)
                .contains(r#"{"next":"password"}"#)
        );
        assert!(post(
            &site,
            "/api/login",
            r#"{"step":"password","value":"wrong"}"#
        )
        .starts_with("HTTP/1.1 401"));
        assert!(post(&site, "/api/login", r#"{"step":"code","value":"123456"}"#).contains("done"));
        assert!(post(&site, "/api/callback?fail=1", "{}").starts_with("HTTP/1.1 541"));
        assert_eq!(site.count("login"), 3);
        assert_eq!(site.count("callback"), 1);
        // A dropped connection still counts: the order reached the server.
        assert!(post(&site, "/api/order?drop=1", "one").is_empty());
        assert_eq!(site.count("order"), 1);
        assert_eq!(site.bodies("order"), ["one"]);
    }
}
