//! A sign-in URL is a bearer credential, including when the token follows '#'.
//! Only the executor for this foreground turn can redeem the opaque ticket.
use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde_json::Value;
use std::{
    borrow::Cow,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

pub(crate) const OPEN: &str = "browserUse.openLoginLink()";
const MASK: &str = "[protected login link]";
const LIFETIME: Duration = Duration::from_secs(300);
const LIMIT: usize = 16;

// Do not treat arbitrary SPA fragments or URLs containing 'code' as passwords.
// Stop before shell quotes, HTML delimiters and JSON escapes.
static LINKS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?i)\bhttps?://[^/\s\x00-\x1f\x7f<>"'`\\?#]+/"#,
        r#"(?:[^\s\x00-\x1f\x7f<>"'`\\?#]*/)?"#,
        r#"(?:magic[-_]?link|magic[-_]?login|login[-_]?link|sign[-_]?in[-_]?link)"#,
        r#"(?:/?[?#]|/)[^\s\x00-\x1f\x7f<>"'`\\]+"#,
    ))
    .unwrap()
});

fn replace(text: &str, mut replacement: impl FnMut(&str) -> String) -> Cow<'_, str> {
    if !text.contains("://") {
        return Cow::Borrowed(text);
    }
    LINKS.replace_all(text, |caps: &regex::Captures<'_>| replacement(&caps[0]))
}

pub(crate) fn mask(text: &str) -> Cow<'_, str> {
    replace(text, |_| MASK.to_owned())
}

pub(crate) fn scrub(text: &mut String) {
    if let Cow::Owned(safe) = mask(text) {
        *text = safe;
    }
}

pub(crate) fn scrub_value(value: &mut Value) {
    match value {
        Value::String(s) => scrub(s),
        Value::Array(a) => a.iter_mut().for_each(scrub_value),
        Value::Object(o) => o.values_mut().for_each(scrub_value),
        _ => {}
    }
}

struct Ticket {
    id: String,
    created: Instant,
    url: String,
    origin: String,
}

#[derive(Default)]
pub(crate) struct LoginLinks(Mutex<Vec<Ticket>>);

impl LoginLinks {
    pub(crate) fn protect(&self, text: &mut String) {
        if let Cow::Owned(safe) = replace(text, |raw| {
            self.issue(raw).unwrap_or_else(|| MASK.to_owned())
        }) {
            *text = safe;
        }
    }

    fn issue(&self, raw: &str) -> Option<String> {
        if raw.len() > 8192 {
            return None;
        }
        let url = raw.replace("&amp;", "&");
        let parsed = reqwest::Url::parse(&url).ok()?;
        if parsed.scheme() != "https"
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return None;
        }
        let origin = parsed.origin().ascii_serialization();
        let mut slots = self.0.lock().ok()?;
        slots.retain(|slot| slot.created.elapsed() < LIFETIME);
        let id = if let Some(slot) = slots.iter().find(|slot| slot.url == url) {
            slot.id.clone()
        } else {
            if slots.len() == LIMIT {
                return None;
            }
            let id = uuid::Uuid::new_v4().simple().to_string();
            slots.push(Ticket {
                id: id.clone(),
                created: Instant::now(),
                url,
                origin: origin.clone(),
            });
            id
        };
        Some(format!(
            "[protected login link: origin={origin} ref={id}; Browser {OPEN} only]"
        ))
    }

    pub(crate) fn take(&self, origin: &str, id: &str) -> Result<String> {
        let mut slots = self.0.lock().ok().context("Login link unavailable")?;
        slots.retain(|slot| slot.created.elapsed() < LIFETIME);
        let index = slots
            .iter()
            .position(|s| s.id == id)
            .context("Unknown, used or expired login link")?;
        ensure!(
            slots[index].origin == origin,
            "Login link origin does not match"
        );
        Ok(slots.swap_remove(index).url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_links_are_scoped_to_one_turn_origin_and_use() {
        let links = LoginLinks::default();
        let url = "https://example.test/magic-link#fixture-only";
        let mut text = format!(r#"<a href="{url}">log in</a> {url}"#);
        links.protect(&mut text);
        assert!(!text.contains("fixture-only"));
        let id = text
            .split(" ref=")
            .nth(1)
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        assert_eq!(text.matches(id).count(), 2);
        assert!(LoginLinks::default()
            .take("https://example.test", id)
            .is_err());
        assert!(links.take("https://other.test", id).is_err());
        assert_eq!(links.take("https://example.test", id).unwrap(), url);
        assert!(links.take("https://example.test", id).is_err());
    }

    #[test]
    fn login_links_expire_and_untrusted_values_never_issue_tickets() {
        let links = LoginLinks::default();
        let mut text = "https://example.test/auth/magic_link?token=fake&amp;v=1".to_string();
        links.protect(&mut text);
        let id = {
            let mut entries = links.0.lock().unwrap();
            assert!(entries[0].url.ends_with("fake&v=1"));
            entries[0].created -= LIFETIME;
            entries[0].id.clone()
        };
        assert!(links.take("https://example.test", &id).is_err());
        for raw in [
            "http://example.test/magic-link#fake",
            "https://user@example.test/login-link/fake",
        ] {
            let mut text = raw.to_owned();
            links.protect(&mut text);
            assert_eq!(text, MASK);
        }
        for raw in [
            "https://example.test/docs#hello",
            "https://example.test/magic-link",
            "https://example.test/?code=123",
        ] {
            assert_eq!(mask(raw), raw);
        }
    }
}
