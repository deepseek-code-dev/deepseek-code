use chrono::{DateTime, Datelike, Duration, Timelike, Utc};

#[derive(Debug, Clone, PartialEq)]
pub struct CronExpr {
    pub minutes: Vec<u32>,
    pub hours: Vec<u32>,
    pub days_of_month: Vec<u32>,
    pub months: Vec<u32>,
    pub days_of_week: Vec<u32>,
    either_day: bool,
}

fn parse_field(field: &str, min: u32, max: u32) -> Result<Vec<u32>, String> {
    let field = field.trim();
    let mut values = Vec::new();

    if field == "*" {
        for v in min..=max {
            values.push(v);
        }
        return Ok(values);
    }

    for part in field.split(',') {
        let part = part.trim();
        if part.contains('/') {
            let step_parts: Vec<&str> = part.split('/').collect();
            if step_parts.len() != 2 {
                return Err(format!("Invalid step expression: {}", part));
            }
            let range_str = step_parts[0].trim();
            let step: u32 = step_parts[1]
                .trim()
                .parse()
                .map_err(|_| format!("Invalid step value: {}", step_parts[1]))?;
            if step == 0 {
                return Err("Step value cannot be zero".to_string());
            }
            let (start, end) = if range_str == "*" {
                (min, max)
            } else {
                parse_range(range_str, min, max)?
            };
            let mut v = start;
            while v <= end {
                values.push(v);
                if step > end - v {
                    break;
                }
                v += step;
            }
        } else if part.contains('-') {
            let (start, end) = parse_range(part, min, max)?;
            for v in start..=end {
                values.push(v);
            }
        } else {
            let v: u32 = part
                .parse()
                .map_err(|_| format!("Invalid cron value: {}", part))?;
            if v < min || v > max {
                return Err(format!("Value {} out of range [{}, {}]", v, min, max));
            }
            values.push(v);
        }
    }

    values.sort();
    values.dedup();
    Ok(values)
}

fn parse_range(part: &str, min: u32, max: u32) -> Result<(u32, u32), String> {
    let parts: Vec<&str> = part.split('-').collect();
    if parts.len() != 2 {
        return Err(format!("Invalid range: {}", part));
    }
    let start: u32 = parts[0]
        .trim()
        .parse()
        .map_err(|_| format!("Invalid range start: {}", parts[0]))?;
    let end: u32 = parts[1]
        .trim()
        .parse()
        .map_err(|_| format!("Invalid range end: {}", parts[1]))?;
    if start < min || end > max || start > end {
        return Err(format!(
            "Invalid cron range {part}; expected {min}–{max} in ascending order"
        ));
    }
    Ok((start, end))
}

pub fn parse_cron(expression: &str) -> Result<CronExpr, String> {
    let parts: Vec<&str> = expression.split_whitespace().collect();
    if parts.len() != 5 {
        return Err(format!(
            "Cron expression must have 5 fields (minute hour day month weekday), got {}",
            parts.len()
        ));
    }

    Ok(CronExpr {
        minutes: parse_field(parts[0], 0, 59)?,
        hours: parse_field(parts[1], 0, 23)?,
        days_of_month: parse_field(parts[2], 1, 31)?,
        months: parse_field(parts[3], 1, 12)?,
        days_of_week: parse_field(parts[4], 0, 7)?,
        // Cron combines two restricted day fields with OR. A leading star
        // (including a step like */2) instead makes both filters apply.
        either_day: !parts[2].starts_with('*') && !parts[4].starts_with('*'),
    })
}

pub fn calc_next_run(cron_expr: &str, from_time: &DateTime<Utc>) -> Result<String, String> {
    let expr = parse_cron(cron_expr)?;

    let mut current = from_time.clone() + Duration::minutes(1);
    current = current.with_second(0).unwrap_or(current);
    current = current.with_nanosecond(0).unwrap_or(current);

    for _ in 0..(366 * 24 * 60) {
        if expr.months.contains(&(current.month())) {
            let month_match_day = expr.days_of_month.contains(&(current.day()));
            let weekday_num = current.weekday().num_days_from_sunday();
            let weekday_match = expr.days_of_week.contains(&weekday_num)
                || (weekday_num == 0 && expr.days_of_week.contains(&7));
            let day_match = if expr.either_day {
                month_match_day || weekday_match
            } else {
                month_match_day && weekday_match
            };

            if day_match
                && expr.hours.contains(&(current.hour()))
                && expr.minutes.contains(&(current.minute()))
            {
                return Ok(current.to_rfc3339());
            }
        }
        current = current + Duration::minutes(1);
    }

    Err("Cannot find next matching time within one year".to_string())
}

/// The next run with the expression read in the computer's time zone, so
/// `0 9 * * *` means 9 AM where the user is. Returned in UTC for storage.
pub fn calc_next_run_local(expression: &str, now: &DateTime<Utc>) -> Result<String, String> {
    use chrono::{Local, TimeZone};
    let wall_clock = Utc.from_utc_datetime(&now.with_timezone(&Local).naive_local());
    let next = DateTime::parse_from_rfc3339(&calc_next_run(expression, &wall_clock)?)
        .map_err(|error| error.to_string())?
        .naive_utc();
    // A wall-clock time skipped by daylight saving fires at the first valid minute after it.
    (0..=180)
        .find_map(|minutes| {
            Local
                .from_local_datetime(&(next + Duration::minutes(minutes)))
                .earliest()
        })
        .map(|time| time.with_timezone(&Utc).to_rfc3339())
        .ok_or_else(|| "Cannot place the next run in the local time zone".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_fields_select_the_next_calendar_occurrence() {
        use chrono::TimeZone;
        // Friday, just after the daily occurrence.
        let now = Utc.with_ymd_and_hms(2026, 1, 2, 9, 0, 30).unwrap();
        for (expr, month, day) in [
            ("0 9 * * *", 1, 3),
            ("0 9 * * 1", 1, 5),
            ("0 9 * * 1-5", 1, 5),
            ("0 9 1 * *", 2, 1),
            ("0 9 * * 0", 1, 4),
            ("0 9 * * 7", 1, 4),
            ("0 9 * * 2,7", 1, 4),
            ("0 9 7 * 1", 1, 5),
            ("0 9 3 * 1", 1, 3),
            ("0 9 7 * 0", 1, 4),
            ("0 9 4-8/2 1 3", 1, 4),
            ("0 9 */2 * 1-5", 1, 5),
            ("0 9 5 * */2", 2, 5),
        ] {
            let expected = Utc.with_ymd_and_hms(2026, month, day, 9, 0, 0).unwrap();
            assert_eq!(
                calc_next_run(expr, &now).unwrap(),
                expected.to_rfc3339(),
                "{expr}"
            );
        }
    }

    #[test]
    fn local_weekday_preset_skips_the_weekend() {
        use chrono::{Local, TimeZone};
        let friday = Local.with_ymd_and_hms(2026, 1, 2, 9, 0, 0).unwrap();
        let monday = Local.with_ymd_and_hms(2026, 1, 5, 9, 0, 0).unwrap();
        assert_eq!(
            calc_next_run_local("0 9 * * 1-5", &friday.with_timezone(&Utc)).unwrap(),
            monday.with_timezone(&Utc).to_rfc3339()
        );
    }

    #[test]
    fn local_schedules_follow_the_computers_clock() {
        use chrono::Local;
        let now = Utc::now();
        let next = DateTime::parse_from_rfc3339(&calc_next_run_local("30 9 * * *", &now).unwrap())
            .unwrap();
        assert!(next.with_timezone(&Utc) > now);
        let local = next.with_timezone(&Local);
        assert_eq!((local.hour(), local.minute()), (9, 30));
        assert!(calc_next_run_local("not cron", &now).is_err());
    }

    #[test]
    fn test_parse_every_minute() {
        let expr = parse_cron("* * * * *").unwrap();
        assert_eq!(expr.minutes.len(), 60);
        assert_eq!(expr.hours.len(), 24);
    }

    #[test]
    fn test_parse_specific_time() {
        let expr = parse_cron("30 9 * * *").unwrap();
        assert_eq!(expr.minutes, vec![30]);
        assert_eq!(expr.hours, vec![9]);
    }
}
