//! Checks of recognized speech.

/// Whether the sentence is Chinese, rather than English with a "嗯" or a name
/// in it. A character counts as much as an English word.
pub fn mostly_chinese(text: &str) -> bool {
    let chinese = |c: char| ('\u{4e00}'..='\u{9fff}').contains(&c);
    let words = text.split(|c: char| !c.is_ascii_alphanumeric() && c != '\'');
    let words = words.filter(|w| !w.is_empty()).count();
    let characters = text.chars().filter(|&c| chinese(c)).count();
    characters > 0 && characters >= words
}

/// Without clear speech a model recites the context it was given.
pub fn recites(text: &str, context: &str) -> bool {
    const RUN: usize = 24;
    let plain = |s: &str| -> String {
        let letters = s.chars().filter(|c| c.is_alphanumeric());
        letters.flat_map(char::to_lowercase).collect()
    };
    let (text, context) = (plain(text), plain(context));
    let starts = text.char_indices().map(|(at, _)| &text[at..]);
    starts.take_while(|rest| rest.len() >= RUN).any(|rest| {
        let end = (RUN..).find(|&at| rest.is_char_boundary(at));
        end.is_some_and(|end| context.contains(&rest[..end]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_interjection_does_not_make_a_sentence_chinese() {
        assert!(!mostly_chinese("嗯，can you order food for me?"));
        assert!(mostly_chinese("帮我搜一下 Marukame Udon 几点关门"));
        assert!(mostly_chinese("好，OK"));
        assert!(!mostly_chinese("Okay.") && !mostly_chinese(""));
    }

    #[test]
    fn a_recited_context_is_noticed() {
        let question = "Got it, you're looking for noodles. What area should I search in? Honolulu";
        assert!(recites(
            "Honolulu. Got it, you're looking for noodles. What area should",
            question
        ));
        assert!(recites(
            "请问您想在哪个城市找面馆",
            "好的，请问您想在哪个城市找面馆？"
        ));
        for text in [
            "Honolulu.",
            "I'm looking for noodles in Honolulu.",
            "",
            "面馆",
        ] {
            assert!(!recites(text, question), "{text}");
        }
        assert!(!recites("Anything at all that was said", ""));
    }
}
