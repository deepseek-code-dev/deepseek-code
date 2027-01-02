//! Built-in prompt text whose parts depend on the tools a session can use.
//!
//! `{{#Read}}...{{/}}` stays only when `Read` is on, `{{#Read+Grep}}` needs
//! both and `{{#Bash/Agent}}` either one. Blocks nest. A tool that is only on
//! demand counts as on: the model can still load it.
use crate::services::customization::Customization;
use std::collections::BTreeSet;

/// The tools the built-in prompt must not mention. The default hides nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolGate(BTreeSet<&'static str>);

impl ToolGate {
    /// From the settings of the workspace and the tools an agent is limited to.
    /// Runtime health never counts, so the prompt stays the same within a
    /// session until the user changes a setting.
    pub fn new(settings: &Customization, allowed: Option<&[String]>) -> Self {
        let mut names = BTreeSet::new();
        for template in [&*super::file_editing::CODE, &*super::SESSION_TIPS] {
            template.names(&mut names);
        }
        names.retain(|name| {
            if settings.script_entry {
                return settings.project_tools.get(*name) == Some(&false);
            }
            !settings.can_offer_builtin(name, allowed, false)
        });
        Self(names)
    }

    #[cfg(test)]
    pub(crate) fn without(names: &[&'static str]) -> Self {
        Self(names.iter().copied().collect())
    }

    fn shows(&self, condition: &str) -> bool {
        condition
            .split('/')
            .any(|all| all.split('+').all(|name| !self.0.contains(name)))
    }
}

enum Node {
    Text(&'static str),
    When(&'static str, Vec<Node>),
}

pub(super) struct Template(Vec<Node>);

impl Template {
    pub(super) fn parse(text: &'static str) -> Self {
        let (nodes, rest) = Self::nodes(text);
        assert!(
            rest.is_empty(),
            "unmatched {{{{/}}}} in the built-in prompt"
        );
        Self(nodes)
    }

    /// The nodes up to the end of this block, and the text after its end mark.
    fn nodes(mut text: &'static str) -> (Vec<Node>, &'static str) {
        let mut nodes = Vec::new();
        while let Some(at) = text.find("{{") {
            if at > 0 {
                nodes.push(Node::Text(&text[..at]));
            }
            let (mark, rest) = text[at + 2..].split_once("}}").expect("open mark");
            if mark == "/" {
                return (nodes, rest);
            }
            let condition = mark.strip_prefix('#').expect("condition");
            let (inner, rest) = Self::nodes(rest);
            nodes.push(Node::When(condition, inner));
            text = rest;
        }
        if !text.is_empty() {
            nodes.push(Node::Text(text));
        }
        (nodes, "")
    }

    fn names(&self, out: &mut BTreeSet<&'static str>) {
        fn walk(nodes: &[Node], out: &mut BTreeSet<&'static str>) {
            for node in nodes {
                if let Node::When(condition, inner) = node {
                    out.extend(condition.split(['/', '+']));
                    walk(inner, out);
                }
            }
        }
        walk(&self.0, out);
    }

    pub(super) fn render(&self, gate: &ToolGate) -> String {
        fn walk(nodes: &[Node], gate: &ToolGate, out: &mut String) {
            for node in nodes {
                match node {
                    Node::Text(text) => out.push_str(text),
                    Node::When(condition, inner) if gate.shows(condition) => walk(inner, gate, out),
                    Node::When(..) => {}
                }
            }
        }
        let mut out = String::new();
        walk(&self.0, gate, &mut out);
        out
    }

    /// Removes this template from the start of `text`, whichever blocks it was
    /// rendered with. `fixed` removes one plain piece.
    pub(super) fn strip<'t>(
        &self,
        text: &'t str,
        fixed: &dyn Fn(&'t str, &'static str) -> Option<&'t str>,
    ) -> Option<&'t str> {
        fn walk<'t>(
            nodes: &[Node],
            mut text: &'t str,
            fixed: &dyn Fn(&'t str, &'static str) -> Option<&'t str>,
        ) -> Option<&'t str> {
            for node in nodes {
                match node {
                    Node::Text(part) => text = fixed(text, part)?,
                    Node::When(_, inner) => text = walk(inner, text, fixed).unwrap_or(text),
                }
            }
            Some(text)
        }
        walk(&self.0, text, fixed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_names_only_tools_the_session_can_use() {
        let compose = |gate: &ToolGate| {
            super::super::compose_request_template(
                None,
                &Default::default(),
                &Default::default(),
                "Assistant",
                gate,
            )
            .0
        };
        let full = compose(&ToolGate::default());
        let defaults = Customization::default();
        assert_eq!(compose(&ToolGate::new(&defaults, None)), full);

        let root = tempfile::tempdir().unwrap();
        let store = crate::modes::load(root.path());
        let gate =
            |mode: &str| ToolGate::new(&defaults.clone().with_mode(store.get(mode).unwrap()), None);
        let bash = compose(&gate("bash"));
        for name in [
            "TodoWrite",
            "AskUserQuestion",
            "WebFetch",
            "ToolLoad",
            "cua_js",
            "/<skill-name>",
            "Node.js",
            "Start `Agent`",
        ] {
            assert!(full.contains(name), "{name}");
            assert!(!bash.contains(name), "{name}");
        }
        assert!(bash.contains("small or mechanical change may go in Bash"));
        assert!(!bash.contains("{{") && !full.contains("{{"));
        let tips = |gate| super::super::SESSION_TIPS.render(&gate);
        assert!(
            !tips(gate("bash")).contains("`Read`")
                && tips(gate("bash")).contains("Foreground `Bash`")
        );
        // Scripts can call every tool, so their rules stay.
        assert_eq!(compose(&gate("toolscript")), full);
        // An agent limited to Read gets no rules for the other tools.
        let reader = compose(&ToolGate::new(&defaults, Some(&["Read".into()])));
        assert!(reader.contains("call Read on") && !reader.contains("TodoWrite"));
        // Every variant still splits into the same cacheable blocks.
        for text in [&full, &bash, &reader] {
            let blocks = super::super::cache_blocks(text).unwrap();
            let blocks: Vec<_> = blocks.into_iter().map(|(text, _)| text).collect();
            assert_eq!(blocks.len(), 4);
            assert_eq!(blocks.join("\n\n"), **text);
        }
    }

    #[test]
    fn blocks_follow_their_tools_and_are_recognized_afterwards() {
        let template = Template::parse("a{{#X}}b{{#Y}}c{{/}}{{/}}{{#Y/Z}}d{{/}}{{#X+Z}}e{{/}}f");
        let strip =
            |text: &'static str| template.strip(text, &|text, part| text.strip_prefix(part));
        for (missing, text) in [
            (vec![], "abcdef"),
            (vec!["X"], "adf"),
            (vec!["Y"], "abdef"),
            (vec!["Y", "Z"], "abf"),
            (vec!["X", "Y", "Z"], "af"),
        ] {
            assert_eq!(template.render(&ToolGate::without(&missing)), text);
            assert_eq!(strip(text), Some(""));
        }
        assert_eq!(strip("abcdef tail"), Some(" tail"));
        assert_eq!(strip("ax"), None);
    }
}
