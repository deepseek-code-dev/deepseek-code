use std::sync::OnceLock;

pub(super) const CODE: &str = "gousagelimiterror";

/// Only fixed period names and bounded counts cross the diagnostic boundary.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GoUsageLimit {
    period: Option<(&'static str, &'static str)>,
    remaining: [Option<u16>; 4],
}

impl GoUsageLimit {
    /// Called only for the recognized code, both on the wire and when reading
    /// the worker's English diagnostic. Ignore any text after the window.
    pub(super) fn parse(message: &str) -> Self {
        static WINDOW: OnceLock<regex::Regex> = OnceLock::new();
        let window = WINDOW.get_or_init(|| {
            regex::Regex::new(concat!(
                r"^OpenCode Go (?:usage limit reached|plan quota exhausted) ",
                r"\((hourly|daily|weekly|monthly|5-hour), resets in ",
                r"(?:([0-9]{1,2})d ?)?(?:([0-9]{1,3})h ?)?",
                r"(?:([0-9]{1,3})m ?)?(?:([0-9]{1,3})s)?\)"
            ))
            .expect("constant Go reset window pattern")
        });
        let Some(captures) = window.captures(message) else {
            return Self::default();
        };
        let period = match &captures[1] {
            "hourly" => ("hourly", "每小时"),
            "daily" => ("daily", "每日"),
            "weekly" => ("weekly", "每周"),
            "monthly" => ("monthly", "每月"),
            "5-hour" => ("5-hour", "5 小时"),
            _ => return Self::default(),
        };
        let remaining = std::array::from_fn(|i| captures.get(i + 2)?.as_str().parse().ok());
        Self {
            period: remaining.iter().any(Option::is_some).then_some(period),
            remaining,
        }
    }

    pub fn message(&self, chinese: bool) -> String {
        let Some((en, zh)) = self.period else {
            return if chinese {
                "OpenCode Go 套餐额度已用尽"
            } else {
                "OpenCode Go plan quota exhausted"
            }
            .to_owned();
        };
        let units = if chinese {
            [" 天", " 小时", " 分钟", " 秒"]
        } else {
            ["d", "h", "m", "s"]
        };
        let time = self
            .remaining
            .iter()
            .zip(units)
            .filter_map(|(value, unit)| value.map(|n| format!("{n}{unit}")))
            .collect::<Vec<_>>()
            .join(" ");
        if chinese {
            format!("OpenCode Go 套餐额度已用尽（{zh}，{time}后重置）")
        } else {
            format!("OpenCode Go plan quota exhausted ({en}, resets in {time})")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{parse_failure_summary, ErrorClass, RequestFailure};
    use serde_json::json;

    #[test]
    fn go_usage_limit_stream_round_trips_only_known_fields() {
        let event = json!({"type":"response.failed", "response":{"error":{
            "type":"GoUsageLimitError", "message":"OpenCode Go usage limit reached (weekly, resets in 1d 2h 3m). Use balance at https://private.invalid/prompt"
        }}});
        let failure = RequestFailure::remote_event(&event, Some(1), Some(200), true);
        assert_eq!(failure.class(), ErrorClass::Permanent);
        assert_eq!(failure.content_started(), Some(true));
        let diagnostic = failure.diagnostic();
        assert!(
            !diagnostic.contains("balance") && !failure.as_json().to_string().contains("private")
        );
        let limit = parse_failure_summary(&diagnostic)
            .unwrap()
            .go_usage_limit
            .unwrap();
        assert_eq!(
            limit.message(false),
            "OpenCode Go plan quota exhausted (weekly, resets in 1d 2h 3m)"
        );
        assert_eq!(
            limit.message(true),
            "OpenCode Go 套餐额度已用尽（每周，1 天 2 小时 3 分钟后重置）"
        );
    }

    #[test]
    fn go_usage_limit_requires_code_and_rejects_untrusted_windows() {
        let mut event = json!({"status":429,"error":{"code":"GoUsageLimitError-fake",
            "message":"OpenCode Go usage limit reached (monthly, resets in 13m)"}});
        let failure = RequestFailure::remote_event(&event, None, None, false);
        assert_eq!(failure.class(), ErrorClass::RateLimit);
        assert!(parse_failure_summary(&failure.diagnostic())
            .unwrap()
            .go_usage_limit
            .is_none());
        event["error"]["code"] = json!("GoUsageLimitError");
        for window in [
            "secret, resets in 13m",
            "monthly, resets in 1234567890s",
            "daily, resets in 13m https://private.invalid",
        ] {
            event["error"]["message"] =
                json!(format!("OpenCode Go usage limit reached ({window})"));
            let failure = RequestFailure::remote_event(&event, None, None, false);
            assert_eq!(failure.class(), ErrorClass::Permanent);
            assert_eq!(failure.cause(), "service reported an error: OpenCode Go plan quota exhausted (gousagelimiterror); content omitted");
        }
    }
}
