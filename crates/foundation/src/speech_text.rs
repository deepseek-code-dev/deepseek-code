//! The language of recognized speech.

/// Whether the sentence is Chinese, rather than English with a "嗯" or a name
/// in it. A character counts as much as an English word.
pub fn mostly_chinese(text: &str) -> bool {
    let chinese = |c: char| ('\u{4e00}'..='\u{9fff}').contains(&c);
    let words = text.split(|c: char| !c.is_ascii_alphanumeric() && c != '\'');
    let words = words.filter(|w| !w.is_empty()).count();
    let characters = text.chars().filter(|&c| chinese(c)).count();
    characters > 0 && characters >= words
}

#[cfg(test)]
mod tests {
    use super::mostly_chinese;

    #[test]
    fn one_interjection_does_not_make_a_sentence_chinese() {
        assert!(!mostly_chinese("嗯，can you order food for me?"));
        assert!(mostly_chinese("帮我搜一下 Marukame Udon 几点关门"));
        assert!(mostly_chinese("好，OK"));
        assert!(!mostly_chinese("Okay.") && !mostly_chinese(""));
    }
}
