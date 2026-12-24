//! `sleep`, `date` and `seq`.
use super::*;
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use std::time::{Duration, Instant};

pub(super) fn sleep(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(args, "", &[])?;
    let mut total = 0.0;
    for text in &parsed.operands {
        let (number, unit) = match text.char_indices().last() {
            Some((at, 's')) => (&text[..at], 1.0),
            Some((at, 'm')) => (&text[..at], 60.0),
            Some((at, 'h')) => (&text[..at], 3600.0),
            Some((at, 'd')) => (&text[..at], 86400.0),
            _ => (text.as_str(), 1.0),
        };
        let plain = number
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.');
        match number.parse::<f64>() {
            Ok(number) if plain => total += number * unit,
            _ => return unsupported(format!("the time {text}")),
        }
    }
    let time = Duration::try_from_secs_f64(total);
    let (false, Ok(time)) = (parsed.operands.is_empty(), time) else {
        return unsupported("this time");
    };
    let start = Instant::now();
    while let Some(left) = time
        .checked_sub(start.elapsed())
        .filter(|left| !left.is_zero())
    {
        context.check()?;
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
    Ok(0)
}

pub(super) fn date(context: &mut Context<'_>, args: &[String]) -> Run {
    // The value of -I is part of the option.
    let mut iso = None;
    let mut rest = Vec::new();
    for arg in args {
        match arg
            .strip_prefix("-I")
            .or_else(|| arg.strip_prefix("--iso-8601"))
        {
            Some(text) => {
                iso = Some(match text.trim_start_matches('=') {
                    "" | "date" => "%Y-%m-%d",
                    "minutes" => "%Y-%m-%dT%H:%M%:z",
                    "seconds" => "%Y-%m-%dT%H:%M:%S%:z",
                    _ => return unsupported(format!("option {arg}")),
                });
            }
            None => rest.push(arg.clone()),
        }
    }
    let parsed = parse(
        &rest,
        "ud:r:",
        &[
            ("utc", 'u'),
            ("universal", 'u'),
            ("date", 'd'),
            ("reference", 'r'),
        ],
    )?;
    let format = match &parsed.operands[..] {
        [] => iso.unwrap_or("%a %b %e %H:%M:%S %Z %Y"),
        [format] if format.starts_with('+') && iso.is_none() => &format[1..],
        _ => return unsupported("setting the time"),
    };
    let time = match (parsed.value('d'), parsed.value('r')) {
        (None, None) => Local::now(),
        (Some(text), None) => time(text, parsed.has('u'))?,
        (None, Some(name)) => match context
            .path(name)
            .metadata()
            .and_then(|meta| meta.modified())
        {
            Ok(time) => time.into(),
            Err(error) => {
                let message = format!("{name}: {}", reason(&error));
                context.complain(message)?;
                return Ok(1);
            }
        },
        _ => return unsupported("these options together"),
    };
    use std::fmt::Write as _;
    let mut text = String::new();
    let items = chrono::format::StrftimeItems::new(format);
    if items
        .clone()
        .any(|item| item == chrono::format::Item::Error)
        || format.contains("%-") && cfg!(windows)
    {
        return unsupported(format!("the format {format}"));
    }
    // Both have other meanings in `date`: nanoseconds and the zone's name.
    let nanos = format.replace("%N", "%9f").replace("%3N", "%3f");
    let zone = if parsed.has('u') {
        "UTC".to_owned()
    } else {
        zone_name(&time)
    };
    let format = nanos.replace("%Z", &zone.replace('%', "%%"));
    let written = if parsed.has('u') {
        write!(text, "{}", time.with_timezone(&Utc).format(&format))
    } else {
        write!(text, "{}", time.format(&format))
    };
    if written.is_err() {
        return unsupported("this format");
    }
    writeln!(context.out, "{text}")?;
    Ok(0)
}

/// The short name of the local time zone at that time, or its offset.
fn zone_name(time: &DateTime<Local>) -> String {
    #[cfg(unix)]
    {
        let seconds = time.timestamp() as libc::time_t;
        // SAFETY: `localtime_r` fills the zeroed record, whose zone name points
        // to static data or is null.
        let name = unsafe {
            let mut parts: libc::tm = std::mem::zeroed();
            let found =
                !libc::localtime_r(&seconds, &mut parts).is_null() && !parts.tm_zone.is_null();
            found.then(|| {
                std::ffi::CStr::from_ptr(parts.tm_zone)
                    .to_string_lossy()
                    .into_owned()
            })
        };
        if let Some(name) = name {
            return name;
        }
    }
    time.format("%z").to_string()
}

fn time(text: &str, utc: bool) -> Run<DateTime<Local>> {
    let text = text.trim();
    if let Some(seconds) = text.strip_prefix('@').and_then(|text| text.parse().ok()) {
        if let Some(time) = DateTime::from_timestamp(seconds, 0) {
            return Ok(time.into());
        }
    }
    let now = Local::now();
    let days = |days| chrono::TimeDelta::days(days);
    match text {
        "now" | "today" => return Ok(now),
        "yesterday" => return Ok(now - days(1)),
        "tomorrow" => return Ok(now + days(1)),
        _ => {}
    }
    let words: Vec<_> = text.split_whitespace().collect();
    if let [count, unit, rest @ ..] = &words[..] {
        let past = match rest {
            [] => Some(1),
            ["ago"] => Some(-1),
            _ => None,
        };
        let unit = match unit.trim_end_matches('s') {
            "second" | "sec" => Some(1),
            "minute" | "min" => Some(60),
            "hour" => Some(3600),
            "day" => Some(86400),
            "week" => Some(7 * 86400),
            _ => None,
        };
        if let (Some(sign), Some(unit), Ok(count)) = (past, unit, count.parse::<i32>()) {
            return Ok(now + chrono::TimeDelta::seconds(sign * unit * i64::from(count)));
        }
    }
    if let Ok(time) = DateTime::parse_from_rfc3339(text) {
        return Ok(time.into());
    }
    let plain = ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M"]
        .iter()
        .find_map(|format| NaiveDateTime::parse_from_str(text, format).ok())
        .or_else(|| {
            NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
        });
    let time = plain.and_then(|plain| {
        if utc {
            Some(Utc.from_utc_datetime(&plain).into())
        } else {
            Local.from_local_datetime(&plain).earliest()
        }
    });
    time.map_or_else(|| unsupported(format!("the date {text}")), Ok)
}

pub(super) fn seq(context: &mut Context<'_>, args: &[String]) -> Run {
    // Negative numbers look like options.
    let numbers: Option<Vec<i64>> = args.iter().map(|arg| arg.parse().ok()).collect();
    let (first, step, last) = match numbers.as_deref() {
        Some([last]) => (1, 1, *last),
        Some([first, last]) => (*first, 1, *last),
        Some([first, step, last]) if *step != 0 => (*first, *step, *last),
        _ => return unsupported("these arguments"),
    };
    let mut next = Some(first);
    let mut count = 0u64;
    while let Some(number) = next.filter(|number| {
        if step > 0 {
            *number <= last
        } else {
            *number >= last
        }
    }) {
        writeln!(context.out, "{number}")?;
        next = number.checked_add(step);
        count += 1;
        if count % 4096 == 0 {
            context.check()?;
        }
    }
    Ok(0)
}
