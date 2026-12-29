//! What a URL may show to the model, and the variables that stand in for the
//! secrets it hides.
//!
//! The browser always works with real addresses: navigation, waits and
//! history use them as they are. Only text that leaves for the model, a log
//! or a file goes through [`UrlMask`]. It keeps what the model needs to follow
//! the page (origin, path, SPA hash routes, search terms, page numbers, step
//! names, error codes) and hides what grants access (tokens, session ids,
//! one-time codes, signatures, passwords, user info).
//!
//! A hidden value that the same page may need again becomes a variable,
//! `{browser.env.NAME}`. A later `page.goto` to the same origin and path, with
//! the variable in the same parameter, gets the real value back. A value that
//! must never be reused (an OAuth code, a one-time password, a signature)
//! becomes `[REDACTED]`, and so does anything in a path.

use std::fmt::Write as _;

/// The text that replaces a hidden value that cannot be reused.
pub const REDACTED: &str = "[REDACTED]";
const VAR_OPEN: &str = "{browser.env.";

/// One hidden value and where it may go back to.
#[derive(Clone, Debug)]
struct Var {
    name: String,
    /// The value exactly as it appeared in the address (still encoded).
    raw: String,
    origin: String,
    path: String,
    param: String,
}

/// The variables of one browser session. Kept in memory only.
#[derive(Clone, Debug)]
pub struct UrlMask {
    vars: Vec<Var>,
    /// False for text no session owns: then nothing becomes a variable.
    reusable: bool,
}

/// Parameters that never come back: codes and proofs meant for one use.
const ONE_TIME: &[&str] = &[
    "otp", "one_time_code", "onetimecode", "verification_code", "verify_code", "verificationcode", "auth_code",
    "authorization_code", "code_verifier", "password", "passwd", "pwd", "pass", "passcode", "pin", "ticket",
    "signature", "sig", "x-amz-signature", "id_token", "nonce", "magic", "magic_link", "login_token",
];
/// Parameters that grant access and may be sent back to the same page.
const REUSABLE: &[&str] = &[
    "access_token", "refresh_token", "token", "auth_token", "authtoken", "api_key", "apikey", "key", "secret",
    "client_secret", "session", "session_id", "sessionid", "sid", "jsessionid", "phpsessid", "credential",
    "credentials", "authorization", "auth", "bearer", "jwt", "x-amz-credential", "x-amz-security-token",
    "private_key", "access_key", "secret_key",
];
/// Name parts that make any parameter sensitive.
const ONE_TIME_PARTS: &[&str] = &["passw", "signature", "otp_", "_otp"];
const REUSABLE_PARTS: &[&str] = &["token", "secret", "session", "apikey", "api_key", "credential", "private_key", "access_key"];
/// In a sign-in context these name a one-use code, not a product code.
const AUTH_ONE_TIME: &[&str] = &["code", "state"];
/// Path words after which the next segment is a token (reset links, invites).
const PATH_KEYS: &[&str] = &[
    "reset", "reset-password", "password-reset", "verify", "verification", "confirm", "confirmation", "activate",
    "activation", "magic", "magic-link", "token", "tokens", "invite", "invitation", "unsubscribe", "otp", "sso",
];
/// Path words that make a page part of a sign-in or authorization flow.
const AUTH_PATH: &[&str] = &["oauth", "callback", "authorize", "auth", "login", "signin", "sign-in", "sso", "saml", "openid", "consent", "token"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Plain,
    OneTime,
    Reusable,
}

fn decode(text: &str) -> String {
    url::form_urlencoded::parse(format!("x={text}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

/// A random-looking token: long, letters and digits, no spaces.
fn looks_like_token(value: &str) -> bool {
    let jwt = value.starts_with("eyJ") && value.matches('.').count() >= 2 && value.len() > 30;
    let long = value.len() >= 32
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~+/=".contains(&b))
        && value.bytes().any(|b| b.is_ascii_digit())
        && value.bytes().any(|b| b.is_ascii_alphabetic());
    jwt || long
}

fn kind_of(name: &str, value: &str, auth: bool) -> Kind {
    let name = decode(name).to_ascii_lowercase();
    let value = decode(value);
    if value.is_empty() || value.starts_with(VAR_OPEN) {
        return Kind::Plain;
    }
    if ONE_TIME.contains(&name.as_str())
        || ONE_TIME_PARTS.iter().any(|p| name.contains(p))
        || (auth && AUTH_ONE_TIME.contains(&name.as_str()))
    {
        return Kind::OneTime;
    }
    // A name part alone (token_type=bearer) needs a value that could be a secret.
    let secret_like = value.len() >= 8 || value.bytes().any(|b| b.is_ascii_digit());
    if REUSABLE.contains(&name.as_str())
        || (secret_like && REUSABLE_PARTS.iter().any(|p| name.contains(p)))
        || looks_like_token(&value)
    {
        return Kind::Reusable;
    }
    Kind::Plain
}

fn is_auth_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .any(|word| AUTH_PATH.contains(&word))
}

/// The path with token segments hidden.
fn mask_path(path: &str) -> String {
    let mut out = String::new();
    let mut after_key = false;
    for (i, segment) in path.split('/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        let decoded = decode(segment);
        let wordish = decoded.len() < 6 || decoded.bytes().all(|b| b.is_ascii_lowercase() || b == b'-' || b == b'_');
        let hide = !segment.is_empty() && ((after_key && !wordish) || looks_like_token(&decoded));
        out.push_str(if hide { REDACTED } else { segment });
        after_key = PATH_KEYS.contains(&decoded.to_ascii_lowercase().as_str());
    }
    out
}

impl Default for UrlMask {
    fn default() -> Self {
        Self { vars: Vec::new(), reusable: true }
    }
}

impl UrlMask {
    pub fn new() -> Self {
        Self::default()
    }

    /// The variable for this value, made once per value, origin, path and
    /// parameter. A second value under the same name gets a new number, so a
    /// variable never changes what it stands for.
    fn var_for(&mut self, origin: &str, path: &str, param: &str, raw: &str) -> String {
        if let Some(var) = self
            .vars
            .iter()
            .find(|v| v.raw == raw && v.origin == origin && v.path == path && v.param == param)
        {
            return var.name.clone();
        }
        let base: String = decode(param)
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let base = if base.trim_matches('_').is_empty() { "value".to_owned() } else { base };
        let taken = |name: &str| self.vars.iter().any(|v| v.name == name);
        let mut name = base.clone();
        let mut n = 2;
        while taken(&name) {
            name = format!("{base}_{n}");
            n += 1;
        }
        // Bounded: a page cannot grow this without limit.
        if self.vars.len() >= 256 {
            self.vars.remove(0);
        }
        self.vars.push(Var {
            name: name.clone(),
            raw: raw.to_owned(),
            origin: origin.to_owned(),
            path: path.to_owned(),
            param: decode(param),
        });
        name
    }

    /// `name=value&...` with sensitive values hidden. `vars` is false where a
    /// value must never be reusable (nested addresses).
    fn mask_pairs(&mut self, pairs: &str, origin: &str, path: &str, auth: bool, vars: bool) -> String {
        let auth = auth || (pairs.contains("code=") && pairs.contains("state=")) || pairs.contains("redirect_uri=") || pairs.contains("client_id=");
        let mut out = String::new();
        for (i, pair) in pairs.split('&').enumerate() {
            if i > 0 {
                out.push('&');
            }
            let Some((name, value)) = pair.split_once('=') else {
                out.push_str(pair);
                continue;
            };
            let decoded = decode(value);
            // An address inside a parameter (redirect, returnUrl) is checked too.
            if decoded.starts_with("http://") || decoded.starts_with("https://") || (decoded.starts_with('/') && decoded.contains(['?', '#'])) {
                let nested = self.mask_nested(&decoded);
                if nested != decoded {
                    let _ = write!(out, "{name}={}", url::form_urlencoded::byte_serialize(nested.as_bytes()).collect::<String>());
                    continue;
                }
            }
            match kind_of(name, value, auth) {
                Kind::Plain => out.push_str(pair),
                Kind::OneTime => {
                    let _ = write!(out, "{name}={REDACTED}");
                }
                Kind::Reusable if vars => {
                    let var = self.var_for(origin, path, name, value);
                    let _ = write!(out, "{name}={VAR_OPEN}{var}}}");
                }
                Kind::Reusable => {
                    let _ = write!(out, "{name}={REDACTED}");
                }
            }
        }
        out
    }

    fn mask_nested(&mut self, address: &str) -> String {
        if address.starts_with('/') {
            let (path, rest) = address.split_at(address.find(['?', '#']).unwrap_or(address.len()));
            let full = self.mask_with(&format!("http://nested.invalid{path}{rest}"), false);
            return full.trim_start_matches("http://nested.invalid").to_owned();
        }
        self.mask_with(address, false)
    }

    /// The address as the model may see it.
    pub fn mask_url(&mut self, address: &str) -> String {
        let reusable = self.reusable;
        self.mask_with(address, reusable)
    }

    fn mask_with(&mut self, address: &str, vars: bool) -> String {
        let Ok(parsed) = url::Url::parse(address) else {
            return String::new();
        };
        match parsed.scheme() {
            "http" | "https" => {}
            "about" if address == "about:blank" => return address.to_owned(),
            "chrome-extension" => {
                return format!("chrome-extension://{}{}", parsed.host_str().unwrap_or_default(), mask_path(parsed.path()));
            }
            scheme => return format!("{scheme}:"),
        }
        let origin = parsed.origin().ascii_serialization();
        let path = parsed.path().to_owned();
        let auth = is_auth_path(&path);
        let mut out = format!("{origin}{}", mask_path(&path));
        if let Some(query) = parsed.query() {
            out.push('?');
            out.push_str(&self.mask_pairs(query, &origin, &path, auth, vars));
        }
        if let Some(fragment) = parsed.fragment() {
            out.push('#');
            out.push_str(&self.mask_fragment(fragment, &origin, &path, auth, vars));
        }
        out
    }

    /// A hash route keeps its path; parameters in it are checked like a query.
    fn mask_fragment(&mut self, fragment: &str, origin: &str, path: &str, auth: bool, vars: bool) -> String {
        if fragment.starts_with('/') || fragment.starts_with("!/") {
            let (route, query) = fragment.split_once('?').map_or((fragment, None), |(r, q)| (r, Some(q)));
            let auth = auth || is_auth_path(route);
            let mut out = mask_path(route);
            if let Some(query) = query {
                out.push('?');
                out.push_str(&self.mask_pairs(query, origin, path, auth, vars));
            }
            return out;
        }
        if fragment.contains('=') {
            return self.mask_pairs(fragment, origin, path, auth, vars);
        }
        if looks_like_token(&decode(fragment)) {
            return REDACTED.into();
        }
        fragment.to_owned()
    }

    /// Every http(s) address in `text`, masked. Other text is unchanged.
    pub fn mask_text(&mut self, text: &str) -> String {
        static URL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r#"(?i)(?:https?|chrome-extension)://[^\s"'<>`\\)\]}]+"#).unwrap()
        });
        if !text.contains("://") {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for found in URL.find_iter(text) {
            out.push_str(&text[last..found.start()]);
            // Keep a sentence's closing punctuation outside the address.
            let raw = found.as_str();
            let trimmed = raw.trim_end_matches(['.', ',', ';', ':', '!', '?']);
            let masked = self.mask_url(trimmed);
            out.push_str(if masked.is_empty() { trimmed } else { &masked });
            out.push_str(&raw[trimmed.len()..]);
            last = found.end();
        }
        out.push_str(&text[last..]);
        out
    }

    /// The real address for a navigation the model wrote with variables.
    /// Each variable must sit in the same parameter of the same origin and
    /// path that it came from; anything else is refused, so a variable can
    /// never carry a secret to another page, parameter or site.
    pub fn resolve(&self, address: &str) -> Result<String, String> {
        static VAR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"(?i)(\{|%7B)browser\.env\.([A-Za-z0-9_]+)(\}|%7D)").unwrap()
        });
        if !VAR.is_match(address) {
            return Ok(address.to_owned());
        }
        let plain = VAR.replace_all(address, "x");
        let parsed = url::Url::parse(&plain).map_err(|_| "VARIABLE_MISUSE: the address is not valid".to_owned())?;
        let origin = parsed.origin().ascii_serialization();
        let path = parsed.path().to_owned();
        let mut out = String::new();
        let mut last = 0;
        for found in VAR.captures_iter(address) {
            let whole = found.get(0).unwrap();
            let name = &found[2];
            let var = self.vars.iter().find(|v| v.name == name).ok_or_else(|| {
                format!("VARIABLE_EXPIRED: {{browser.env.{name}}}\nRefresh the current page state.")
            })?;
            // The parameter right before the variable, in the query or fragment.
            let before = &address[..whole.start()];
            let param = before
                .rsplit(['?', '&', '#'])
                .next()
                .and_then(|p| p.strip_suffix('='))
                .map(decode);
            if var.origin != origin || var.path != path || param.as_deref() != Some(var.param.as_str()) {
                return Err(format!(
                    "VARIABLE_MISUSE: {{browser.env.{name}}} can only be used as {}= on {}{}",
                    var.param, var.origin, var.path
                ));
            }
            out.push_str(&address[last..whole.start()]);
            out.push_str(&var.raw);
            last = whole.end();
        }
        out.push_str(&address[last..]);
        Ok(out)
    }

    /// Forgets every variable (the browser closed or the session changed).
    pub fn clear(&mut self) {
        self.vars.clear();
    }
}

/// The address as the model may see it, with nothing reusable.
pub fn mask_url(address: &str) -> String {
    UrlMask::new().mask_with(address, false)
}

/// Every address in `text` as the model may see it, with nothing reusable:
/// for text that no browser session owns.
pub fn mask_text(text: &str) -> String {
    let mut mask = UrlMask::new();
    mask.reusable = false;
    mask.mask_text(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mask(address: &str) -> String {
        mask_url(address)
    }

    #[test]
    fn business_parameters_and_routes_stay_and_credentials_go() {
        let base = "https://example.com";
        for (input, expected) in [
            ("/search?q=rust&page=2", "/search?q=rust&page=2"),
            ("/checkout?step=payment", "/checkout?step=payment"),
            ("/#/settings/proxy", "/#/settings/proxy"),
            ("/login?error=invalid_password", "/login?error=invalid_password"),
            ("/oauth/callback?code=secret", "/oauth/callback?code=[REDACTED]"),
            ("/api?token=secret&page=2", "/api?token=[REDACTED]&page=2"),
            ("/#/orders?access_token=secret", "/#/orders?access_token=[REDACTED]"),
            ("/reset/%E4%B8%80%E6%AC%A1%E6%80%A7%E4%BB%A4%E7%89%8C", "/reset/[REDACTED]"),
            ("/product?code=ABC123", "/product?code=ABC123"),
            ("/callback?code=abc123&state=xyz&lang=en", "/callback?code=[REDACTED]&state=[REDACTED]&lang=en"),
            ("/a?Access_Token=s1&TOKEN=s2", "/a?Access_Token=[REDACTED]&TOKEN=[REDACTED]"),
            ("/a?access%5Ftoken=s1", "/a?access%5Ftoken=[REDACTED]"),
            ("/a?token=s1&token=s2", "/a?token=[REDACTED]&token=[REDACTED]"),
            ("/a?x=1&=2&&flag", "/a?x=1&=2&&flag"),
            ("/cb#access_token=s1&token_type=bearer&expires_in=3600", "/cb#access_token=[REDACTED]&token_type=bearer&expires_in=3600"),
            ("/settings/password", "/settings/password"),
            ("/invite/aB3dE5fG7hJ9kL1mN3pQ", "/invite/[REDACTED]"),
            ("/files/eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJlLXZhbHVl", "/files/[REDACTED]"),
        ] {
            assert_eq!(mask(&format!("{base}{input}")), format!("{base}{expected}"), "{input}");
        }
        assert_eq!(mask("https://user:pw@example.com/a"), "https://example.com/a");
        assert_eq!(mask("about:blank"), "about:blank");
        assert_eq!(mask("data:text/html,secret"), "data:");
        assert_eq!(mask("not a url"), "");
    }

    #[test]
    fn nested_addresses_are_checked_too() {
        let masked = mask("https://example.com/login?redirect=%2Fcheckout%3Ftoken%3Dsecret%26step%3D2&lang=en");
        assert!(!masked.contains("secret"), "{masked}");
        assert!(masked.contains("lang=en") && masked.contains("step"), "{masked}");
        assert_eq!(mask("https://example.com/login?redirect=/checkout&token=secret"), "https://example.com/login?redirect=/checkout&token=[REDACTED]");
        let masked = mask("https://example.com/go?next=https%3A%2F%2Fother.test%2Fcb%3Fcode%3Dc1%26state%3Ds1");
        assert!(!masked.contains("c1") && !masked.contains("s1"), "{masked}");
    }

    #[test]
    fn reusable_values_become_variables_bound_to_their_place() {
        let mut mask = UrlMask::new();
        let seen = mask.mask_url("https://example.com/checkout?session=abc123xyz&step=confirm");
        assert_eq!(seen, "https://example.com/checkout?session={browser.env.session}&step=confirm");
        // The same value keeps its name; another value gets a new one.
        assert_eq!(mask.mask_url("https://example.com/checkout?session=abc123xyz&step=2"), "https://example.com/checkout?session={browser.env.session}&step=2");
        assert!(mask.mask_url("https://example.com/checkout?session=other").contains("{browser.env.session_2}"));
        // Back in the same parameter of the same page: the real value.
        assert_eq!(
            mask.resolve("https://example.com/checkout?session={browser.env.session}&step=payment").unwrap(),
            "https://example.com/checkout?session=abc123xyz&step=payment"
        );
        assert_eq!(
            mask.resolve("https://example.com/checkout?step=payment&session=%7Bbrowser.env.session%7D").unwrap(),
            "https://example.com/checkout?step=payment&session=abc123xyz"
        );
        // Anywhere else it is refused, and nothing is filled in.
        for misuse in [
            "https://other.test/collect?data={browser.env.session}",
            "https://example.com/collect?session={browser.env.session}",
            "https://example.com/checkout?data={browser.env.session}",
            "https://example.com/{browser.env.session}",
        ] {
            let error = mask.resolve(misuse).unwrap_err();
            assert!(error.starts_with("VARIABLE_MISUSE") && !error.contains("abc123xyz"), "{misuse}: {error}");
        }
        assert!(mask.resolve("https://example.com/checkout?session={browser.env.gone}").unwrap_err().starts_with("VARIABLE_EXPIRED"));
        // One-time codes are never reusable.
        let seen = mask.mask_url("https://example.com/oauth/callback?code=c1&state=s1");
        assert!(!seen.contains("browser.env") && !seen.contains("c1"), "{seen}");
        mask.clear();
        assert!(mask.resolve("https://example.com/checkout?session={browser.env.session}").is_err());
    }

    #[test]
    fn text_keeps_its_words_and_loses_only_secrets() {
        let mut mask = UrlMask::new();
        let text = "Failed at https://example.com/cb?code=c1&state=s2&page=3. See http://x.test/a?q=1, then retry";
        let out = mask.mask_text(text);
        assert_eq!(out, "Failed at https://example.com/cb?code=[REDACTED]&state=[REDACTED]&page=3. See http://x.test/a?q=1, then retry");
        let json = r#"{"url":"https://example.com/a?token=abc&x=1","n":2}"#;
        assert_eq!(mask.mask_text(json), r#"{"url":"https://example.com/a?token={browser.env.token}&x=1","n":2}"#);
        assert_eq!(mask.mask_text("no address here"), "no address here");
        // Glued to other text, as in a long string.
        assert_eq!(mask.mask_text("xxxhttps://example.com/cb?code=c&state=s"), "xxxhttps://example.com/cb?code=[REDACTED]&state=[REDACTED]");
    }
}
