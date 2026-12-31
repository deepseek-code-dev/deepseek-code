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

const CONTROLS: &str = r#"<!doctype html><meta charset=utf-8><title>controls</title>
<select id=size><option value=s>Small</option><option value=m>Medium</option><option value=l disabled>Large</option></select>
<input id=q><ul><li class=item>one</li><li class=item>two</li><li class=item>three</li></ul>
<script>
document.getElementById('size').addEventListener('change', e => { document.title = 'size ' + e.target.value; });
document.getElementById('q').addEventListener('keydown', e => { if (e.key === 'Enter') document.title = 'searched ' + e.target.value; });
</script>"#;

const CHALLENGE: &str = r#"<!doctype html><title>Just a moment...</title><p>checking</p>
<script>setTimeout(() => { document.title = 'welcome'; document.body.innerHTML = '<p id=in>in</p>'; }, 2000)</script>"#;

const WIDGET: &str = r#"<!doctype html><title>sign in</title><input id=user>
<div class=cf-turnstile style="width:300px;height:65px;background:#eee"></div>"#;

const PARITY: &str = r##"<!doctype html><meta charset=utf-8><title>parity</title>
<nav><a href="/form">Order form</a></nav>
<h1>Settings</h1>
<label for=email>Email address</label><input id=email placeholder="you@example.com">
<label><input type=checkbox id=news> Newsletter</label>
<button data-testid=save-btn class="btn primary" onclick="document.getElementById('status').textContent='Saved!'">Save</button>
<button disabled>Delete</button>
<button aria-label="Close dialog">x</button>
<img alt="Company logo" src="data:image/gif;base64,R0lGODlhAQABAAAAACw=" width=20 height=20>
<span title="Help text">?</span>
<p id=status></p>
<div id=menu onmouseenter="document.getElementById('sub').style.display='block'">Menu<div id=sub style="display:none"><a href="#x">Sub item</a></div></div>
<div id=dbl ondblclick="this.textContent='double'">dbl me</div>
<input id=keys><span id=kc>0</span>
<ul><li>Apple</li><li>Banana</li><li>Cherry</li></ul>
<section aria-label=Cart><button>Remove</button></section><section aria-label=Wishlist><button>Remove</button></section>
<script>let n=0; document.getElementById('keys').addEventListener('keydown', () => { document.getElementById('kc').textContent = String(++n); });
document.getElementById('keys').addEventListener('keydown', e => { if (e.key === 'Enter') document.title = 'typed ' + e.target.value; });</script>"##;

/// Frames, popups, dialogs, network, downloads, drag and drop, uploads and
/// key combinations.
const MORE: &str = r##"<!doctype html><meta charset=utf-8><title>more</title>
<input id=text value="old text"> <input id=second>
<button id=ask>ask</button><p id=answer>none</p>
<button id=load>load</button><p id=items>none</p>
<button id=open>open</button>
<a id=save href="/attach.txt">save</a>
<div id=drag draggable=true style="width:80px;height:40px;background:#9cf">drag me</div>
<div id=drop style="width:160px;height:80px;background:#fc9;margin-top:20px">drop here</div><p id=dropped>no</p>
<input id=file type=file multiple><p id=picked>none</p>
<iframe id=child src="/child" style="width:400px;height:150px"></iframe>
<script>
document.getElementById('ask').onclick = () => {
  const ok = confirm('Delete it?');
  const name = prompt('Your name?', 'x');
  document.getElementById('answer').textContent = ok + ':' + name;
};
document.getElementById('load').onclick = async () => {
  try { const r = await fetch('/api/items?q=1'); document.getElementById('items').textContent = r.status + ':' + (await r.json()).items.join(','); }
  catch (e) { document.getElementById('items').textContent = 'failed'; }
};
document.getElementById('open').onclick = () => window.open('/popup');
const drag = document.getElementById('drag'), drop = document.getElementById('drop');
drag.addEventListener('dragstart', e => e.dataTransfer.setData('text/plain', 'payload'));
drop.addEventListener('dragover', e => e.preventDefault());
drop.addEventListener('drop', e => { e.preventDefault(); document.getElementById('dropped').textContent = e.dataTransfer.getData('text/plain'); });
document.getElementById('file').addEventListener('change', async e => {
  const out = []; for (const f of e.target.files) out.push(f.name + ':' + (await f.text()).trim());
  document.getElementById('picked').textContent = out.join(',');
});
</script>"##;

const CHILD: &str = r#"<!doctype html><title>child</title><label>Inner <input id=inner></label><button id=go>go</button><p id=out>idle</p>
<script>document.getElementById('go').onclick = () => { document.getElementById('out').textContent = 'clicked ' + document.getElementById('inner').value; };</script>"#;

const POPUP: &str = r#"<!doctype html><title>popup page</title><h1>popup</h1>"#;

/// Moves on while it still loads, as a page does after an automatic sign-in.
const HOP: &str = "<!doctype html><title>hop</title><img src=/slow><script>setTimeout(() => location.replace('/form'), 60)</script>";

/// Never finishes loading.
const STUCK: &str = "<!doctype html><title>stuck</title><img src=/slow>";

pub fn start() -> Site {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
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
                    let page = match path.as_str() {
                        "/covered" => COVERED,
                        "/swap" => SWAP,
                        "/hop" => HOP,
                        "/stuck" => STUCK,
                        "/dialogs" => DIALOGS,
                        "/controls" => CONTROLS,
                        "/challenge" => CHALLENGE,
                        "/widget" => WIDGET,
                        "/parity" => PARITY,
                        "/more" => MORE,
                        "/child" => CHILD,
                        "/popup" => POPUP,
                        "/api/items?q=1" => r#"{"items":["a","b"]}"#,
                        "/attach.txt" => "attached file\n",
                        "/file.bin" => "binary",
                        _ => FORM,
                    };
                    (
                        if path == "/file.bin" {
                            "application/octet-stream"
                        } else if path.starts_with("/api/") {
                            "application/json"
                        } else if path == "/attach.txt" {
                            "text/plain\r\nContent-Disposition: attachment; filename=\"report.txt\""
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
