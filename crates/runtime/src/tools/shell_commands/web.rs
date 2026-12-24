//! `curl` for ordinary HTTP requests.
use super::*;
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::Method;
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::time::Duration;

/// What the thread of the request reports.
enum Event {
    Head {
        status: u16,
        line: String,
        headers: Vec<(String, Vec<u8>)>,
        url: String,
    },
    Body(Vec<u8>),
    Failed(u8, String),
}

struct Request {
    url: reqwest::Url,
    method: Method,
    headers: HeaderMap,
    body: Option<Vec<u8>>,
    user: Option<(String, Option<String>)>,
    follow: bool,
    compressed: bool,
    time: Option<Duration>,
    connect: Option<Duration>,
}

fn send(request: Request, events: &SyncSender<Event>) -> Result<(), reqwest::Error> {
    let redirects = if request.follow {
        reqwest::redirect::Policy::limited(50)
    } else {
        reqwest::redirect::Policy::none()
    };
    let client = Client::builder()
        .redirect(redirects)
        .timeout(request.time)
        .connect_timeout(request.connect.unwrap_or(Duration::from_secs(300)))
        .gzip(request.compressed)
        .brotli(request.compressed)
        .deflate(request.compressed)
        .user_agent("curl (dcl)")
        .build()?;
    let mut call = client
        .request(request.method, request.url)
        .headers(request.headers);
    if let Some((name, password)) = request.user {
        call = call.basic_auth(name, password);
    }
    if let Some(body) = request.body {
        call = call.body(body);
    }
    let mut response = call.send()?;
    let status = response.status();
    let version = match response.version() {
        reqwest::Version::HTTP_2 => "HTTP/2".to_owned(),
        version => format!("{version:?}"),
    };
    let reason = status
        .canonical_reason()
        .filter(|_| version != "HTTP/2")
        .unwrap_or_default();
    let head = Event::Head {
        status: status.as_u16(),
        line: format!("{version} {} {reason}", status.as_u16()),
        headers: response
            .headers()
            .iter()
            .map(|(name, value)| (name.to_string(), value.as_bytes().to_vec()))
            .collect(),
        url: response.url().to_string(),
    };
    if events.send(head).is_err() {
        return Ok(());
    }
    let mut chunk = vec![0; CHUNK];
    loop {
        match response.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(count) => {
                if events.send(Event::Body(chunk[..count].to_vec())).is_err() {
                    return Ok(());
                }
            }
            Err(error) => {
                let late = error.kind() == io::ErrorKind::TimedOut
                    || error.to_string().contains("timed out");
                let _ = events.send(Event::Failed(if late { 28 } else { 56 }, error.to_string()));
                return Ok(());
            }
        }
    }
}

fn failure(error: &reqwest::Error) -> (u8, String) {
    // The innermost cause says what went wrong.
    let mut cause: &dyn std::error::Error = error;
    let mut all = cause.to_string();
    while let Some(next) = cause.source() {
        cause = next;
        all = format!("{all}: {cause}");
    }
    let lower = all.to_ascii_lowercase();
    let code = match () {
        () if error.is_timeout() => 28,
        () if error.is_redirect() => 47,
        () if lower.contains("dns") || lower.contains("lookup") => 6,
        () if lower.contains("certificate") => 60,
        () if error.is_connect() => 7,
        () => 56,
    };
    (code, cause.to_string())
}

pub(super) fn curl(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(
        args,
        "sSLfiIg#o:OX:H:d:u:A:e:b:w:m:GR:J:ZB:C:D:",
        &[
            ("silent", 's'),
            ("show-error", 'S'),
            ("location", 'L'),
            ("fail", 'f'),
            ("include", 'i'),
            ("head", 'I'),
            ("globoff", 'g'),
            ("progress-bar", '#'),
            ("output", 'o'),
            ("remote-name", 'O'),
            ("request", 'X'),
            ("header", 'H'),
            ("data", 'd'),
            ("data-ascii", 'd'),
            ("data-binary", 'B'),
            ("data-raw", 'R'),
            ("data-urlencode", 'D'),
            ("json", 'J'),
            ("user", 'u'),
            ("user-agent", 'A'),
            ("referer", 'e'),
            ("cookie", 'b'),
            ("write-out", 'w'),
            ("max-time", 'm'),
            ("connect-timeout", 'C'),
            ("get", 'G'),
            ("compressed", 'Z'),
        ],
    );
    let parsed = parsed?;
    // Letters that only stand for a long option here.
    for (arg, option) in args
        .iter()
        .flat_map(|arg| "RJZBCD".chars().map(move |option| (arg, option)))
    {
        if !arg.starts_with("--") && arg.starts_with('-') && arg[1..].starts_with(option) {
            return unsupported(format!("option -{option}"));
        }
    }
    let [url] = &parsed.operands[..] else {
        return unsupported("other than one address");
    };
    let url = if url.contains("://") {
        url.clone()
    } else {
        format!("http://{url}")
    };
    let mut url = match reqwest::Url::parse(&url) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => url,
        Ok(url) => return unsupported(format!("{}:// addresses", url.scheme())),
        Err(error) => {
            context.complain(format_args!("(3) {error}"))?;
            return Ok(3);
        }
    };
    let seconds = |option: char| -> Run<Option<Duration>> {
        match parsed
            .value(option)
            .map(|text| text.parse().map(Duration::try_from_secs_f64))
        {
            None => Ok(None),
            Some(Ok(Ok(time))) => Ok((!time.is_zero()).then_some(time)),
            _ => unsupported("this time"),
        }
    };
    let (time, connect) = (seconds('m')?, seconds('C')?);
    let mut headers = HeaderMap::new();
    let mut add = |name: &str, value: &str, replace: bool| -> Run<()> {
        let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.trim().as_bytes()),
            HeaderValue::from_str(value.trim()),
        ) else {
            return unsupported(format!("the header {name}"));
        };
        if replace {
            headers.insert(name, value);
        } else {
            headers.append(name, value);
        }
        Ok(())
    };
    let mut body: Option<Vec<u8>> = None;
    let mut kind = "application/x-www-form-urlencoded";
    for (option, text) in &parsed.options {
        if !"dBRJD".contains(*option) {
            continue;
        }
        let data = match text.strip_prefix('@').filter(|_| "dBJ".contains(*option)) {
            Some(name) => {
                context.readable(&[name.to_owned()])?;
                let mut data = Vec::new();
                let read = match context.open(name) {
                    Ok(mut input) => context.read_all(&mut input, &mut data, context.memory)?,
                    Err(error) => Err(error),
                };
                if let Err(error) = read {
                    context.complain(format_args!("option -d: {name}: {}", reason(&error)))?;
                    return Ok(26);
                }
                if *option == 'd' {
                    data.retain(|byte| !matches!(byte, b'\n' | b'\r' | 0));
                }
                data
            }
            None if *option == 'D' => {
                let (name, value) = text.split_once('=').unwrap_or(("", text));
                if text.contains('@') && !text.contains('=') {
                    return unsupported("a file for --data-urlencode");
                }
                let value = urlencoding::encode(value);
                if name.is_empty() {
                    value.into_owned()
                } else {
                    format!("{name}={value}")
                }
                .into_bytes()
            }
            None => text.clone().into_bytes(),
        };
        if *option == 'J' {
            kind = "application/json";
        }
        match &mut body {
            Some(body) => {
                if *option != 'J' {
                    body.push(b'&');
                }
                body.extend(data);
            }
            None => body = Some(data),
        }
    }
    let mut method = if parsed.has('I') {
        Method::HEAD
    } else {
        Method::GET
    };
    if parsed.has('G') {
        if let Some(body) = body.take() {
            let more = String::from_utf8_lossy(&body);
            let query = url
                .query()
                .map_or_else(|| more.to_string(), |query| format!("{query}&{more}"));
            url.set_query(Some(&query));
        }
    } else if body.is_some() {
        method = Method::POST;
        add("content-type", kind, true)?;
        if kind == "application/json" {
            add("accept", kind, true)?;
        }
    }
    if let Some(name) = parsed.value('X') {
        method = match Method::from_bytes(name.as_bytes()) {
            Ok(method) => method,
            Err(_) => return unsupported(format!("the method {name}")),
        };
    }
    for (option, name) in [('A', "user-agent"), ('e', "referer"), ('b', "cookie")] {
        if let Some(value) = parsed.value(option) {
            if option == 'b' && !value.contains('=') {
                return unsupported("a file of cookies");
            }
            add(name, value, true)?;
        }
    }
    let mut given: Vec<&str> = Vec::new();
    for (_, text) in parsed.options.iter().filter(|(option, _)| *option == 'H') {
        let Some((name, value)) = text.split_once(':') else {
            return unsupported(format!("the header {text}"));
        };
        if value.trim().is_empty() {
            return unsupported("leaving out a header");
        }
        let replace = !given.iter().any(|other| other.eq_ignore_ascii_case(name));
        add(name, value, replace)?;
        given.push(name);
    }
    let output = match parsed.last("oO") {
        Some('o') => parsed
            .value('o')
            .filter(|name| *name != "-")
            .map(str::to_owned),
        Some(_) => match url.path_segments().and_then(|mut parts| parts.next_back()) {
            Some(name) if !name.is_empty() => {
                Some(urlencoding::decode(name).map_or(name.into(), |name| {
                    // A name must not lead out of the directory.
                    name.rsplit(['/', '\\'])
                        .next()
                        .unwrap_or_default()
                        .to_owned()
                }))
            }
            _ => {
                context.complain("Remote file name has no length")?;
                return Ok(23);
            }
        },
        None => None,
    };
    if let Some(name) = &output {
        context.readable(&[name.clone()])?;
    }
    let request = Request {
        url,
        method,
        headers,
        body,
        user: parsed.value('u').map(|user| match user.split_once(':') {
            Some((name, password)) => (name.to_owned(), Some(password.to_owned())),
            None => (user.to_owned(), None),
        }),
        follow: parsed.has('L'),
        compressed: parsed.has('Z'),
        time,
        connect,
    };
    // The blocking client may not run inside the shell's own runtime. A
    // request that is given up ends when it next has something to say.
    let (events, received) = sync_channel(4);
    std::thread::Builder::new()
        .name("dcl-curl".into())
        .spawn(move || {
            if let Err(error) = send(request, &events) {
                let (code, message) = failure(&error);
                let _ = events.send(Event::Failed(code, message));
            }
        })?;
    let mut file = None;
    let (mut code, mut found, mut size, mut last) = (0, 0, 0, String::new());
    loop {
        context.check()?;
        let event = match received.recv_timeout(Duration::from_millis(100)) {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        match event {
            Event::Head {
                status,
                line,
                headers,
                url,
            } => {
                found = status;
                last = url;
                if status >= 400 && parsed.has('f') {
                    if !parsed.has('s') || parsed.has('S') {
                        context.complain(format_args!(
                            "(22) The requested URL returned error: {status}"
                        ))?;
                    }
                    code = 22;
                    break;
                }
                if let Some(name) = &output {
                    match File::create(context.path(name)) {
                        Ok(created) => file = Some(created),
                        Err(error) => {
                            context.complain(format_args!("(23) {name}: {}", reason(&error)))?;
                            code = 23;
                            break;
                        }
                    }
                }
                if parsed.has('i') || parsed.has('I') {
                    let mut head = format!("{line}\r\n").into_bytes();
                    for (name, value) in headers {
                        head.extend_from_slice(name.as_bytes());
                        head.extend_from_slice(b": ");
                        head.extend_from_slice(&value);
                        head.extend_from_slice(b"\r\n");
                    }
                    head.extend_from_slice(b"\r\n");
                    match &mut file {
                        Some(file) => file.write_all(&head)?,
                        None => context.out.write_all(&head)?,
                    }
                }
            }
            Event::Body(data) => {
                size += data.len();
                match &mut file {
                    Some(file) => file.write_all(&data)?,
                    None => {
                        context.out.write_all(&data)?;
                        context.out.flush()?;
                    }
                }
            }
            Event::Failed(status, message) => {
                if !parsed.has('s') || parsed.has('S') {
                    context.complain(format_args!("({status}) {message}"))?;
                }
                code = status;
                break;
            }
        }
    }
    if let Some(format) = parsed.value('w') {
        let text = format
            .replace("\\n", "\n")
            .replace("\\t", "\t")
            .replace("%{http_code}", &format!("{found:03}"))
            .replace("%{response_code}", &format!("{found:03}"))
            .replace("%{size_download}", &size.to_string())
            .replace("%{url_effective}", &last);
        write!(context.out, "{text}")?;
    }
    Ok(code)
}
