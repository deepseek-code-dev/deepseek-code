//! Extra probes are opt-in. Never return native bus identifiers or serialize
//! ElementNode directly: it also contains private action-verification data.
use super::{
    actions, control_err, proxy, Connection, CuaResult, Object, Proxy, ACTION, EDITABLE_TEXT,
};
use crate::contract::{sha256_hex, truncate_text, ElementNode, TextLimit};
use serde_json::{json, Value};
use std::collections::HashMap;

const TEXT: &str = "org.a11y.atspi.Text";
const ATTRS: &[&str] = &[
    "tag",
    "class",
    "xml-roles",
    "posinset",
    "setsize",
    "current",
    "live",
    "busy",
    "level",
];

// Expose the route, not credentials, local file paths, query data or fragments.
fn route(uri: &str) -> Option<&str> {
    let base = uri.split(['?', '#']).next()?;
    let rest = base
        .strip_prefix("https://")
        .or_else(|| base.strip_prefix("http://"))?;
    let host = rest.split('/').next()?;
    if host.is_empty()
        || host.contains('@')
        || base.contains('\\')
        || base.chars().any(char::is_control)
    {
        return None;
    }
    Some(base)
}

async fn read_url(conn: &Connection, obj: &Object, role: &str) -> Option<String> {
    let uri: String = match role {
        "document web" => {
            let doc = proxy(conn, obj, "org.a11y.atspi.Document").await.ok()?;
            let mut attrs: HashMap<String, String> = doc.call("GetAttributes", &()).await.ok()?;
            attrs.remove("URI")?
        }
        "link" => {
            let link = proxy(conn, obj, "org.a11y.atspi.Hyperlink").await.ok()?;
            link.call("GetURI", &(0i32,)).await.ok()?
        }
        _ => return None,
    };
    route(&uri).map(str::to_owned)
}

#[derive(Default)]
pub(super) struct Details {
    parent: Option<usize>,
    states: Vec<&'static str>,
    attrs: HashMap<String, String>,
    interfaces: Vec<&'static str>,
    primary: Option<String>,
    url: Option<String>,
    /// Children the program lists without describing them.
    pub(super) undescribed: usize,
}

impl Details {
    pub(super) fn new(parent: Option<usize>, state: &[u32]) -> Self {
        let mut states = Vec::new();
        for (bit, name) in [
            (1, "active"),
            (3, "busy"),
            (4, "checked"),
            (6, "defunct"),
            (10, "expanded"),
            (16, "modal"),
            (20, "pressed"),
            (23, "selected"),
            (25, "showing"),
            (26, "singleLine"),
            (27, "stale"),
            (30, "visible"),
            (33, "required"),
            (36, "invalid"),
            (43, "readOnly"),
        ] {
            if state
                .get(bit / 32)
                .is_some_and(|word| word & (1 << (bit % 32)) != 0)
            {
                states.push(name);
            }
        }
        Self {
            parent,
            states,
            ..Self::default()
        }
    }

    pub(super) async fn read(
        &mut self,
        conn: &Connection,
        obj: &Object,
        acc: &Proxy<'_>,
        role: &str,
        editable: bool,
    ) -> CuaResult<(Option<String>, Vec<String>)> {
        let (attrs, interfaces, url) = tokio::join!(
            acc.call::<_, _, HashMap<String, String>>("GetAttributes", &()),
            acc.call::<_, _, Vec<String>>("GetInterfaces", &()),
            read_url(conn, obj, role),
        );
        self.url = url;
        self.attrs = attrs.unwrap_or_default();
        self.attrs.retain(|k, _| ATTRS.contains(&k.as_str()));
        let interfaces = interfaces.map_err(control_err)?;
        for (full, short) in [
            (TEXT, "Text"),
            (EDITABLE_TEXT, "EditableText"),
            (ACTION, "Action"),
        ] {
            if interfaces.iter().any(|s| s == full) {
                self.interfaces.push(short);
            }
        }
        // Never ask containers for aggregate text: it may include protected children.
        let text = async {
            if (editable || matches!(role, "terminal" | "static" | "entry" | "text"))
                && self.interfaces.contains(&"Text")
            {
                if editable {
                    return super::nested_text(conn, obj, &super::MAX_BLOCKS.into()).await.ok();
                }
                let p = proxy(conn, obj, TEXT).await.ok()?;
                return p.call::<_, _, String>("GetText", &(0i32, -1i32)).await.ok();
            }
            None
        };
        let query = async {
            if !self.interfaces.contains(&"Action") {
                return Vec::new();
            }
            let Ok(act) = proxy(conn, obj, ACTION).await else {
                return Vec::new();
            };
            actions(&act).await.unwrap_or_default()
        };
        let (text, actions) = tokio::join!(text, query);
        self.primary = actions.first().filter(|a| a.0 == 0).map(|a| a.1.clone());
        Ok((text, actions.into_iter().map(|a| a.1).collect()))
    }

    pub(super) fn public(self, node: &ElementNode, limit: TextLimit) -> Value {
        let mut result = json!({
            "index":node.index, "id":sha256_hex(&node.runtime_id), "parent":self.parent,
            "role":node.role, "depth":node.depth, "frame":node.frame, "states":self.states,
            "enabled":node.enabled, "editable":node.editable, "focused":node.focused,
            "is_password":node.is_password,
        });
        if self.undescribed > 0 {
            result["undescribed_children"] = self.undescribed.into();
        }
        if !node.is_password {
            let mut clipped = false;
            let mut limited = |s: &str| {
                let value = truncate_text(s, limit);
                clipped |= value != s;
                value
            };
            result["name"] = limited(&node.name).into();
            result["text"] = node.value.as_deref().map(limited).into();
            result["text_truncated"] = clipped.into();
            result["attributes"] = json!(self.attrs);
            result["interfaces"] = json!(self.interfaces);
            result["url"] = self.url.into();
            result["actions"] = json!(node.actions);
            result["primary_action"] = self.primary.into();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_http_routes_without_private_suffixes() {
        assert_eq!(
            route("https://example.org/messages/1?q=secret#x"),
            Some("https://example.org/messages/1")
        );
        for url in [
            "file:///home/test",
            "data:text/plain,x",
            "https://a:b@host/",
            "https:///example",
            "http://foo\\bar",
        ] {
            assert_eq!(route(url), None);
        }
    }

    #[test]
    fn structured_identity_is_not_an_index_and_password_text_is_absent() {
        let mut node = ElementNode {
            index: 1,
            depth: 1,
            name: "field".into(),
            role: "entry".into(),
            runtime_id: "private-bus|:1.3:/node".into(),
            value: Some("中文\nabc".into()),
            automation_id: String::new(),
            actions: vec![],
            focused: true,
            enabled: true,
            editable: true,
            is_password: false,
            frame: Default::default(),
        };
        let a = Details::new(Some(0), &[1 << 25, 1 << 11]).public(&node, TextLimit::Max);
        assert_eq!(a["text"], "中文\nabc");
        assert_eq!(a["states"], json!(["showing", "readOnly"]));
        assert!(!a.to_string().contains("private-bus"));
        node.index = 2;
        let b = Details::default().public(&node, TextLimit::Chars(1));
        assert_eq!(a["id"], b["id"]);
        assert_eq!(b["text_truncated"], true);
        node.is_password = true;
        let hidden = Details::default().public(&node, TextLimit::Max);
        assert!(hidden.get("text").is_none() && hidden.get("name").is_none());
    }
}
