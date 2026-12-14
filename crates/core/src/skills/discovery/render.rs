use super::{split_arguments, SkillCommand};
use crate::skills::invocation::{self, Segment, MAX_EXPANDED_BYTES};
use anyhow::{ensure, Context, Result};
use regex::Regex;
use std::{path::Path, sync::LazyLock};

static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\$ARGUMENTS\[(\d+)\]|\$(\d+)|\$ARGUMENTS\b|\$\{CLAUDE_SESSION_ID\}|\$\{CLAUDE_SKILL_DIR\}").unwrap()
});

impl SkillCommand {
    pub fn render(&self, arguments: &str, session_id: &str) -> Result<String> {
        self.check_user_invocable()?;
        ensure!(self.context.as_deref() != Some("fork"), "Skill /{} requires host-managed fork isolation; invoke it through the CLI skill handler", self.name);
        self.render_inline(arguments, session_id)?.with_context(|| format!("Skill /{} requires host-managed shell approval; invoke it through the CLI skill handler", self.name))
    }

    /// None means the host must handle this invocation (fork or authored shell).
    pub(crate) fn render_inline(
        &self,
        arguments: &str,
        session_id: &str,
    ) -> Result<Option<String>> {
        let mut plan = self.render_plan(arguments, session_id)?;
        if self.context.as_deref() != Some("fork") && plan.len() == 1 {
            if let Some(Segment::Text(text)) = plan.pop() {
                return Ok(Some(text));
            }
        }
        Ok(None)
    }

    /// Display-only rendering, e.g. for the doctor's non-executing snapshot path.
    /// Never parse the resulting text as shell context.
    pub fn render_template(&self, arguments: &str, session_id: &str) -> Result<String> {
        self.check_user_invocable()?;
        let mut parts = [Segment::Text(self.content.clone())];
        self.fill_text(&mut parts, arguments, session_id)?;
        let [Segment::Text(text)] = parts else {
            unreachable!()
        };
        Ok(text)
    }

    /// Only the author's original body determines the executable segments. Neither
    /// arguments nor generated paths are shell source, even if they look like it.
    pub fn render_plan(&self, arguments: &str, session_id: &str) -> Result<Vec<Segment>> {
        self.check_user_invocable()?;
        let mut parts = invocation::parse(&self.content)?;
        self.fill_text(&mut parts, arguments, session_id)?;
        Ok(parts)
    }

    fn check_user_invocable(&self) -> Result<()> {
        ensure!(
            self.user_invocable,
            "Skill /{} is not user-invocable",
            self.name
        );
        Ok(())
    }

    fn fill_text(&self, parts: &mut [Segment], arguments: &str, session_id: &str) -> Result<()> {
        let directory = self.path.parent().unwrap_or(Path::new("."));
        let skill_dir = directory.to_string_lossy().replace('\\', "/");
        let header = format!(
            "Skill /{} from {}\nResolve referenced files relative to this skill directory: {}\n\n",
            self.name,
            self.path.display(),
            directory.display()
        );
        // Account for the complete shell spans, including delimiters removed by parse.
        let text_bytes: usize = parts
            .iter()
            .map(|s| match s {
                Segment::Text(t) => t.len(),
                Segment::Shell(_) => 0,
            })
            .sum();
        let mut size = self.content.len() - text_bytes;
        let mut push = |out: &mut String, value: &str| -> Result<()> {
            ensure!(
                size.saturating_add(value.len()) <= MAX_EXPANDED_BYTES,
                "Expanded skill exceeds 1 MiB"
            );
            size += value.len();
            out.push_str(value);
            Ok(())
        };
        let mut words = None;
        let mut used_arguments = false;
        let last = parts.len() - 1;
        for (i, part) in parts.iter_mut().enumerate() {
            let Segment::Text(text) = part else { continue };
            let mut out = String::new();
            if i == 0 {
                push(&mut out, &header)?;
            }
            let mut end = 0;
            for captures in PLACEHOLDER.captures_iter(text) {
                let matched = captures.get(0).unwrap();
                push(&mut out, &text[end..matched.start()])?;
                let value = match matched.as_str() {
                    "${CLAUDE_SESSION_ID}" => session_id,
                    "${CLAUDE_SKILL_DIR}" => &skill_dir,
                    "$ARGUMENTS" => {
                        used_arguments = true;
                        arguments
                    }
                    _ => {
                        used_arguments = true;
                        if words.is_none() {
                            words = Some(split_arguments(arguments)?);
                        }
                        captures
                            .get(1)
                            .or_else(|| captures.get(2))
                            .and_then(|m| m.as_str().parse::<usize>().ok())
                            .and_then(|index| words.as_ref()?.get(index))
                            .map(String::as_str)
                            .unwrap_or("")
                    }
                };
                push(&mut out, value)?;
                end = matched.end();
            }
            push(&mut out, &text[end..])?;
            if i == last && !used_arguments && !arguments.trim().is_empty() {
                push(&mut out, "\n\nUser arguments: ")?;
                push(&mut out, arguments)?;
            }
            *text = out;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template(content: &str) -> SkillCommand {
        SkillCommand {
            name: "sample".into(),
            description: String::new(),
            content: content.into(),
            path: "data !`PATH_LITERAL` ${CLAUDE_SESSION_ID}/SKILL.md".into(),
            user_invocable: true,
            disable_model_invocation: false,
            listing_name_only: false,
            always_inline: false,
            context: None,
            shell: None,
            agent: None,
        }
    }

    #[test]
    fn only_original_shell_spans_are_executable() {
        let skill = template("$ARGUMENTS ${CLAUDE_SESSION_ID} ${CLAUDE_SKILL_DIR}\n!`author $0`\n```!\nsecond\n```\nend");
        let body = "text !`INLINE_LITERAL`\n```!\nFENCE_LITERAL\n```\n$0 ${CLAUDE_SKILL_DIR}";
        let parts = skill
            .render_plan(body, "session ${CLAUDE_SKILL_DIR}")
            .unwrap();
        assert!(
            matches!(parts.as_slice(), [Segment::Text(start), Segment::Shell(first), Segment::Text(_), Segment::Shell(second), Segment::Text(end)]
            if start.ends_with(&format!("{body} session ${{CLAUDE_SKILL_DIR}} data !`PATH_LITERAL` ${{CLAUDE_SESSION_ID}}\n"))
                && first == "author $0" && second == "second" && end == "\nend")
        );
        assert!(skill.render(body, "session").is_err());
        assert!(skill
            .render_template(body, "session")
            .unwrap()
            .contains("```!\nsecond\n```"));
    }

    #[test]
    fn argument_expansion_preserves_quotes_and_does_not_recursively_expand_user_input() {
        let raw = "isn't paired\n  \"literal";
        assert!(template("$ARGUMENTS")
            .render("$0", "id")
            .unwrap()
            .ends_with("\n\n$0"));
        assert!(template("Instructions")
            .render("foo", "id")
            .unwrap()
            .ends_with("Instructions\n\nUser arguments: foo"));
        for content in ["append", "explicit $ARGUMENTS"] {
            assert!(template(content).render(raw, "id").unwrap().ends_with(raw));
        }
        let indexed = template("$0|$1|$ARGUMENTS[2]|$99");
        assert!(indexed
            .render("'two words' second '${CLAUDE_SKILL_DIR}'", "id")
            .unwrap()
            .ends_with("two words|second|${CLAUDE_SKILL_DIR}|"));
        assert!(indexed.render(raw, "id").is_err());
    }

    #[test]
    fn shell_count_and_expanded_size_remain_bounded() {
        let inline = " !`author`".repeat(17);
        assert!(template(&inline).render_plan("", "id").is_err());
        assert!(template("body")
            .render(&inline, "id")
            .unwrap()
            .ends_with(&inline));
        let body = "x".repeat(MAX_EXPANDED_BYTES / 2);
        let error = template("$ARGUMENTS !`author` $ARGUMENTS")
            .render_plan(&body, "id")
            .unwrap_err();
        assert!(error.to_string().contains("1 MiB"));
    }
}
