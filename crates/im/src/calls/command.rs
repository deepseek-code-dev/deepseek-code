/// What people write to the bot about the call in their channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Join,
    Leave,
    /// Answer whatever the sender says, without being called by name.
    StartChat,
    StopChat,
}

impl Command {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_lowercase().replace([' ', '-'], "_");
        Some(match text.as_str() {
            "join" => Self::Join,
            "leave" => Self::Leave,
            "start_chat" => Self::StartChat,
            "stop_chat" => Self::StopChat,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Join => "join",
            Self::Leave => "leave",
            Self::StartChat => "start_chat",
            Self::StopChat => "stop_chat",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_ignore_case_and_word_separators_but_not_more_text() {
        for (text, command) in [
            ("Join", Some(Command::Join)),
            ("leave", Some(Command::Leave)),
            ("start_chat", Some(Command::StartChat)),
            ("Start chat", Some(Command::StartChat)),
            (" stop-chat ", Some(Command::StopChat)),
            ("start chat now", None),
            ("please leave", None),
            ("", None),
        ] {
            assert_eq!(Command::parse(text), command, "{text}");
        }
    }
}
