//! A local test site in plain Rust. It counts form submissions on the server,
//! so tests can prove that an action was not replayed.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub struct Site {
    pub base: String,
    pub submissions: Arc<AtomicUsize>,
    pub last_body: Arc<Mutex<String>>,
}

impl Site {
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    pub fn count(&self) -> usize {
        self.submissions.load(Ordering::SeqCst)
    }
}

const FORM: &str = r#"<!doctype html><meta charset=utf-8><title>表单测试</title>
<style>#cover{position:fixed;inset:0;background:#0003;display:none}</style>
<div id=slot></div>
<button id=submit>提交</button><button class=dup>A</button><button class=dup>B</button>
<button id=off disabled>off</button><div id=cover></div>
<script>
setTimeout(() => { document.getElementById('slot').innerHTML = '<textarea id=name></textarea>'; }, 400);
document.getElementById('submit').addEventListener('click', async () => {
  const value = document.getElementById('name').value;
  const reply = await fetch('/submit', {method: 'POST', body: value});
  const p = document.createElement('p'); p.id = 'receipt'; p.textContent = await reply.text();
  document.body.append(p);
});
</script>"#;

const COVERED: &str = r#"<!doctype html><title>covered</title>
<button id=target onclick="fetch('/submit',{method:'POST',body:'covered'})">target</button>
<div style="position:fixed;inset:0;background:#0002"></div>"#;

const SWAP: &str = r#"<!doctype html><title>swap</title><div id=box></div>
<script>let n=0;setInterval(()=>{document.getElementById('box').innerHTML='<button id=b>v'+(++n)+'</button>'},30)</script>"#;

const DIALOGS: &str = r#"<!doctype html><title>dialogs</title>
<button id=alert onclick="alert('hello')">alert</button>
<button id=confirm onclick="document.title = String(confirm('sure?'))">confirm</button>
<button id=prompt onclick="document.title = String(prompt('name?'))">prompt</button>
<button id=leave onclick="window.addEventListener('beforeunload', e => { e.preventDefault(); e.returnValue=''; }); document.title='armed'">arm</button>
<button id=popup onclick="window.open('/form')">popup</button>
<a id=download href="/file.bin" download>download</a>"#;

/// A frame taller than the window under a fixed header, as payment forms are:
/// reaching its last button scrolls the page around it.
const TALL_SAME: &str = r#"<!doctype html><meta charset=utf-8><title>tall</title>
<style>body{margin:0}header{position:fixed;top:0;left:0;right:0;height:60px;background:#ccc;z-index:9}iframe{border:0;width:500px;height:1800px;display:block}</style>
<header>header</header><div id=bg style="padding:80px 40px"><input id=first aria-label="Contact name" style="display:block;margin-bottom:900px">
<iframe id=f src="/tall-inner"></iframe></div>"#;

const TALL_INNER: &str = r#"<!doctype html><meta charset=utf-8><style>body{margin:0;height:1780px;position:relative}button{position:absolute;left:20px;width:90px;height:30px}</style>
<button id=wrong style="top:20px" onclick="out.textContent+='wrong '">Wrong</button>
<button id=save style="top:1700px" onclick="out.textContent+='save '">Save</button>
<button id=gone style="top:1650px" onclick="parent.postMessage('x','*');location.href='about:blank'">Leave</button>
<input id=apt style="position:absolute;top:1600px;left:20px"><p id=out></p>
<iframe id=hidden style="display:none" srcdoc="<p id=t>inner text</p>"></iframe>"#;

pub fn start() -> Site {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let port = listener.local_addr().unwrap().port();
    let submissions = Arc::new(AtomicUsize::new(0));
    let last_body = Arc::new(Mutex::new(String::new()));
    let (count, last) = (submissions.clone(), last_body.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let (count, last) = (count.clone(), last.clone());
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    return;
                }
                let mut length = 0usize;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                        break;
                    }
                    if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0; length];
                let _ = reader.read_exact(&mut body);
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let (kind, reply): (&str, Vec<u8>) = if line.starts_with("POST /submit") {
                    count.fetch_add(1, Ordering::SeqCst);
                    let text = String::from_utf8_lossy(&body).into_owned();
                    *last.lock().unwrap() = text.clone();
                    (
                        "text/plain; charset=utf-8",
                        format!("已收到：{text}").into_bytes(),
                    )
                } else if path.starts_with("/slow") {
                    std::thread::sleep(std::time::Duration::from_secs(60));
                    ("text/html", b"<title>slow</title>".to_vec())
                } else {
                    // `localhost` is another site than 127.0.0.1.
                    let tall_cross = TALL_SAME.replace("/tall-inner", &format!("http://localhost:{port}/tall-inner"));
                    let page = match path.as_str() {
                        "/covered" => COVERED,
                        "/tall-same" => TALL_SAME,
                        "/tall-cross" => &tall_cross,
                        "/tall-inner" => TALL_INNER,
                        "/swap" => SWAP,
                        "/dialogs" => DIALOGS,
                        "/file.bin" => "binary",
                        _ => FORM,
                    };
                    (
                        if path == "/file.bin" {
                            "application/octet-stream"
                        } else {
                            "text/html; charset=utf-8"
                        },
                        page.as_bytes().to_vec(),
                    )
                };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", reply.len());
                let _ = stream.write_all(&reply);
            });
        }
    });
    Site {
        base,
        submissions,
        last_body,
    }
}
