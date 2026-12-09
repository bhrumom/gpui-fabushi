#![forbid(unsafe_code)]

//! Cron expression parser, `@every` duration parser, and IANA timezone-aware
//! next-fire computation for [`crate::scheduler::FabushiScheduler`].
//!
//! Supports:
//! - Standard 5-field cron: `<minute> <hour> <day_of_month> <month> <day_of_week>`
//!   with `*`, `*/step`, `a-b`, `a-b/step`, comma lists, and month/weekday names.
//! - Macros: `@yearly`, `@annually`, `@monthly`, `@weekly`, `@daily`, `@midnight`, `@hourly`.
//! - Interval macros: `@every <duration>` (`ms`, `s`, `m`, `h`, `d`, including compound like `1h30m`).
//! - Optional `CRON_TZ=<IANA>` / `TZ=<IANA>` prefix or explicit IANA `timezone` via `chrono-tz`.

use std::collections::BTreeSet;

use chrono::{Datelike, LocalResult, NaiveDate, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use crate::scheduler::runtime::{ScheduleSpec, SchedulerError};

const MINUTE_MS: i64 = 60_000;
const MIN_INTERVAL_MS: i64 = 10;
const MAX_SEARCH_YEARS: i32 = 8;

/// Formatted preview of an upcoming scheduled execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledFirePreview {
    pub timestamp_ms: i64,
    pub rfc3339: String,
    pub timezone: String,
}

/// Compiled 5-field cron matcher with optional embedded IANA timezone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledCron {
    pub minutes: BTreeSet<u32>,
    pub hours: BTreeSet<u32>,
    pub days_of_month: BTreeSet<u32>,
    pub months: BTreeSet<u32>,
    pub days_of_week: BTreeSet<u32>,
    pub dom_restricted: bool,
    pub dow_restricted: bool,
    pub inline_tz: Option<Tz>,
}

/// Parsed cron schedule: either a 5-field calendar expression or an `@every` interval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedCronExpression {
    Calendar(CompiledCron),
    EveryMs(i64),
}

/// Parses an `@every <duration>` string (e.g. `@every 30s`, `@every 1h30m`, `@every 500ms`)
/// into milliseconds (`>= 10ms`).
pub fn parse_every_interval_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("@every")
        .or_else(|| trimmed.strip_prefix("@EVERY"))?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let body = rest.trim();
    if body.is_empty() {
        return None;
    }

    let bytes = body.as_bytes();
    let mut i = 0usize;
    let mut total_ms: i64 = 0;
    let mut parsed_any = false;

    while i < bytes.len() {
        let num_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == num_start {
            return None;
        }
        let amount: i64 = body[num_start..i].parse().ok()?;

        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let unit = &body[unit_start..i];
        let mult: i64 = match unit.to_ascii_lowercase().as_str() {
            "ms" => 1,
            "s" | "sec" | "secs" => 1_000,
            "m" | "min" | "mins" => 60_000,
            "h" | "hr" | "hrs" => 3_600_000,
            "d" | "day" | "days" => 86_400_000,
            _ => return None,
        };
        let part = amount.checked_mul(mult)?;
        total_ms = total_ms.checked_add(part)?;
        parsed_any = true;
    }

    if !parsed_any || total_ms < MIN_INTERVAL_MS {
        return None;
    }
    Some(total_ms)
}

/// Parses and validates an IANA timezone name (defaults to `UTC` when `None` or empty).
pub fn parse_timezone(timezone: Option<&str>) -> Result<Tz, SchedulerError> {
    let Some(raw) = timezone.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(Tz::UTC);
    };
    if raw.eq_ignore_ascii_case("utc") || raw.eq_ignore_ascii_case("gmt") {
        return Ok(Tz::UTC);
    }
    raw.parse::<Tz>().map_err(|_| {
        SchedulerError::InvalidSchedule(format!(
            "invalid IANA timezone `{raw}` (expected e.g. `Asia/Shanghai`, `America/New_York`, or `UTC`)"
        ))
    })
}

/// Parses a 5-field cron expression, standard macro (`@monthly`, `@daily`, etc.),
/// or `@every <duration>`, plus optional inline `CRON_TZ=` / `TZ=` prefix.
pub fn parse_cron_expression(expression: &str) -> Result<ParsedCronExpression, SchedulerError> {
    let trimmed = expression.trim();
    if trimmed.is_empty() {
        return Err(SchedulerError::InvalidSchedule(
            "cron expression cannot be empty".to_string(),
        ));
    }

    let (body, inline_tz) = split_inline_tz(trimmed)?;
    if let Some(every_ms) = parse_every_interval_ms(body) {
        return Ok(ParsedCronExpression::EveryMs(every_ms));
    }

    let expanded = expand_macro(body);
    let fields: Vec<&str> = expanded.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(SchedulerError::InvalidSchedule(format!(
            "cron expression `{expression}` must have 5 fields (`min hour dom month dow`), a macro (`@monthly`/`@daily`/`@hourly`/`@weekly`), or `@every <dur>`"
        )));
    }

    let minutes = parse_field(fields[0], 0, 59, false, false)?;
    let hours = parse_field(fields[1], 0, 23, false, false)?;
    let days_of_month = parse_field(fields[2], 1, 31, false, false)?;
    let months = parse_field(fields[3], 1, 12, true, false)?;
    let raw_dow = parse_field(fields[4], 0, 7, false, true)?;
    let days_of_week: BTreeSet<u32> = raw_dow
        .into_iter()
        .map(|d| if d == 7 { 0 } else { d })
        .collect();

    Ok(ParsedCronExpression::Calendar(CompiledCron {
        minutes,
        hours,
        days_of_month,
        months,
        days_of_week,
        dom_restricted: fields[2] != "*",
        dow_restricted: fields[4] != "*",
        inline_tz,
    }))
}

/// Validates a [`ScheduleSpec`] (including cron syntax and IANA timezone).
pub fn validate_schedule_spec(spec: &ScheduleSpec) -> Result<(), SchedulerError> {
    match spec {
        ScheduleSpec::OnceAt { run_at_ms } => {
            if *run_at_ms < 0 {
                return Err(SchedulerError::InvalidSchedule(
                    "OnceAt `run_at_ms` cannot be negative".to_string(),
                ));
            }
            Ok(())
        }
        ScheduleSpec::Interval { every_ms, .. } => {
            if *every_ms < MIN_INTERVAL_MS {
                return Err(SchedulerError::InvalidSchedule(
                    "interval `every_ms` must be >= 10ms".to_string(),
                ));
            }
            Ok(())
        }
        ScheduleSpec::Cron {
            expression,
            timezone,
        } => {
            let _ = parse_cron_expression(expression)?;
            let _ = parse_timezone(timezone.as_deref())?;
            Ok(())
        }
    }
}

/// Computes the next fire timestamp in Unix epoch milliseconds strictly after `after_ms`.
pub fn compute_next_cron_run_ms(
    expression: &str,
    timezone: Option<&str>,
    after_ms: i64,
) -> Result<i64, SchedulerError> {
    let parsed = parse_cron_expression(expression)?;
    let explicit_tz = parse_timezone(timezone)?;
    match parsed {
        ParsedCronExpression::EveryMs(interval_ms) => Ok(after_ms.saturating_add(interval_ms)),
        ParsedCronExpression::Calendar(cron) => {
            let tz = cron.inline_tz.unwrap_or(explicit_tz);
            next_calendar_fire_ms(&cron, tz, after_ms).ok_or_else(|| {
                SchedulerError::InvalidSchedule(format!(
                    "cron expression `{expression}` has no matching fire date within {MAX_SEARCH_YEARS} years"
                ))
            })
        }
    }
}

/// Formats `timestamp_ms` as RFC 3339 in the requested IANA timezone (default `UTC`).
pub fn format_schedule_timestamp(
    timestamp_ms: i64,
    timezone: Option<&str>,
) -> Result<String, SchedulerError> {
    let tz = parse_timezone(timezone)?;
    let utc = Utc.timestamp_millis_opt(timestamp_ms).single().ok_or_else(|| {
        SchedulerError::InvalidSchedule(format!("timestamp out of range: {timestamp_ms}"))
    })?;
    Ok(utc.with_timezone(&tz).to_rfc3339())
}

/// Computes the next `count` fire timestamps (Unix epoch ms) for any [`ScheduleSpec`]
/// starting from `from_ms`.
pub fn preview_next_runs(
    spec: &ScheduleSpec,
    from_ms: i64,
    count: usize,
) -> Result<Vec<i64>, SchedulerError> {
    validate_schedule_spec(spec)?;
    let bounded = count.min(100);
    if bounded == 0 {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(bounded);
    match spec {
        ScheduleSpec::OnceAt { run_at_ms } => {
            if *run_at_ms >= from_ms {
                out.push(*run_at_ms);
            }
        }
        ScheduleSpec::Interval {
            every_ms,
            first_run_at_ms,
        } => {
            let step = (*every_ms).max(MIN_INTERVAL_MS);
            let mut next = if *first_run_at_ms >= from_ms {
                *first_run_at_ms
            } else {
                let behind = from_ms.saturating_sub(*first_run_at_ms);
                let skips = (behind / step).saturating_add(1);
                first_run_at_ms.saturating_add(skips.saturating_mul(step))
            };
            for _ in 0..bounded {
                out.push(next);
                next = next.saturating_add(step);
            }
        }
        ScheduleSpec::Cron {
            expression,
            timezone,
        } => {
            let mut cursor = from_ms;
            for _ in 0..bounded {
                let next = compute_next_cron_run_ms(expression, timezone.as_deref(), cursor)?;
                out.push(next);
                cursor = next;
            }
        }
    }
    Ok(out)
}

/// Computes the next `count` fire previews formatted with RFC 3339 timestamps in the job timezone.
pub fn preview_next_runs_formatted(
    spec: &ScheduleSpec,
    from_ms: i64,
    count: usize,
) -> Result<Vec<ScheduledFirePreview>, SchedulerError> {
    let tz_label = match spec {
        ScheduleSpec::Cron {
            expression,
            timezone,
        } => {
            let parsed = parse_cron_expression(expression)?;
            let tz = match parsed {
                ParsedCronExpression::Calendar(ref c) => {
                    c.inline_tz.unwrap_or(parse_timezone(timezone.as_deref())?)
                }
                ParsedCronExpression::EveryMs(_) => parse_timezone(timezone.as_deref())?,
            };
            tz.name().to_string()
        }
        _ => "UTC".to_string(),
    };
    let tz_opt = Some(tz_label.as_str());
    let timestamps = preview_next_runs(spec, from_ms, count)?;
    let mut previews = Vec::with_capacity(timestamps.len());
    for ts in timestamps {
        previews.push(ScheduledFirePreview {
            timestamp_ms: ts,
            rfc3339: format_schedule_timestamp(ts, tz_opt)?,
            timezone: tz_label.clone(),
        });
    }
    Ok(previews)
}

fn split_inline_tz(raw: &str) -> Result<(&str, Option<Tz>), SchedulerError> {
    let mut parts = raw.splitn(2, char::is_whitespace);
    let first = parts.next().unwrap_or("");
    let tz_raw = first
        .strip_prefix("CRON_TZ=")
        .or_else(|| first.strip_prefix("TZ="));
    if let Some(tz_str) = tz_raw {
        let rest = parts.next().map(str::trim).unwrap_or("");
        if rest.is_empty() {
            return Err(SchedulerError::InvalidSchedule(
                "missing cron fields after CRON_TZ/TZ prefix".to_string(),
            ));
        }
        let tz = parse_timezone(Some(tz_str))?;
        return Ok((rest, Some(tz)));
    }
    Ok((raw, None))
}

fn expand_macro(body: &str) -> &str {
    match body.to_ascii_lowercase().as_str() {
        "@yearly" | "@annually" => "0 0 1 1 *",
        "@monthly" => "0 0 1 * *",
        "@weekly" => "0 0 * * 0",
        "@daily" | "@midnight" => "0 0 * * *",
        "@hourly" => "0 * * * *",
        _ => body,
    }
}

fn parse_field(
    raw: &str,
    min: u32,
    max: u32,
    allow_month_names: bool,
    allow_dow_names: bool,
) -> Result<BTreeSet<u32>, SchedulerError> {
    let mut set = BTreeSet::new();
    for segment in raw.split(',') {
        let seg = segment.trim();
        if seg.is_empty() {
            return Err(SchedulerError::InvalidSchedule(format!(
                "empty cron field segment in `{raw}`"
            )));
        }
        let (range_part, step) = if let Some((left, step_str)) = seg.split_once('/') {
            let step: u32 = step_str.parse().map_err(|_| {
                SchedulerError::InvalidSchedule(format!("invalid cron step `{step_str}` in `{raw}`"))
            })?;
            if step == 0 {
                return Err(SchedulerError::InvalidSchedule(format!(
                    "cron step cannot be 0 in `{raw}`"
                )));
            }
            (left, step)
        } else {
            (seg, 1u32)
        };

        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let s = parse_atom(a, min, max, allow_month_names, allow_dow_names)?;
            let e = parse_atom(b, min, max, allow_month_names, allow_dow_names)?;
            if s > e {
                return Err(SchedulerError::InvalidSchedule(format!(
                    "invalid cron range `{range_part}` (start > end)"
                )));
            }
            (s, e)
        } else {
            let v = parse_atom(range_part, min, max, allow_month_names, allow_dow_names)?;
            if seg.contains('/') {
                (v, max)
            } else {
                (v, v)
            }
        };

        let mut cur = start;
        while cur <= end {
            set.insert(cur);
            match cur.checked_add(step) {
                Some(next) => cur = next,
                None => break,
            }
        }
    }

    if set.is_empty() {
        return Err(SchedulerError::InvalidSchedule(format!(
            "cron field `{raw}` produced empty match set"
        )));
    }
    Ok(set)
}

fn parse_atom(
    raw: &str,
    min: u32,
    max: u32,
    allow_month_names: bool,
    allow_dow_names: bool,
) -> Result<u32, SchedulerError> {
    if let Ok(v) = raw.parse::<u32>() {
        if v < min || v > max {
            return Err(SchedulerError::InvalidSchedule(format!(
                "cron value `{v}` out of bounds [{min}..={max}]"
            )));
        }
        return Ok(v);
    }
    let upper = raw.to_ascii_uppercase();
    if allow_month_names {
        let month = match upper.as_str() {
            "JAN" => Some(1),
            "FEB" => Some(2),
            "MAR" => Some(3),
            "APR" => Some(4),
            "MAY" => Some(5),
            "JUN" => Some(6),
            "JUL" => Some(7),
            "AUG" => Some(8),
            "SEP" => Some(9),
            "OCT" => Some(10),
            "NOV" => Some(11),
            "DEC" => Some(12),
            _ => None,
        };
        if let Some(m) = month {
            return Ok(m);
        }
    }
    if allow_dow_names {
        let dow = match upper.as_str() {
            "SUN" => Some(0),
            "MON" => Some(1),
            "TUE" => Some(2),
            "WED" => Some(3),
            "THU" => Some(4),
            "FRI" => Some(5),
            "SAT" => Some(6),
            _ => None,
        };
        if let Some(d) = dow {
            return Ok(d);
        }
    }
    Err(SchedulerError::InvalidSchedule(format!(
        "unrecognized cron token `{raw}`"
    )))
}

fn next_calendar_fire_ms(cron: &CompiledCron, tz: Tz, after_ms: i64) -> Option<i64> {
    let start_ms = after_ms.div_euclid(MINUTE_MS).checked_mul(MINUTE_MS)?.checked_add(MINUTE_MS)?;
    let start_dt = Utc.timestamp_millis_opt(start_ms).single()?.with_timezone(&tz);

    let max_year = start_dt.year().saturating_add(MAX_SEARCH_YEARS);
    let mut year = start_dt.year();
    let mut month = start_dt.month();
    let mut day = start_dt.day();
    let mut hour = start_dt.hour();
    let mut minute = start_dt.minute();

    let first_month = *cron.months.iter().next()?;
    let first_hour = *cron.hours.iter().next()?;
    let first_minute = *cron.minutes.iter().next()?;

    while year <= max_year {
        if !cron.months.contains(&month) {
            if let Some(&next_m) = cron.months.range((month + 1)..).next() {
                month = next_m;
            } else {
                year += 1;
                month = first_month;
            }
            day = 1;
            hour = first_hour;
            minute = first_minute;
            continue;
        }

        let max_day = days_in_month(year, month);
        if day > max_day {
            month += 1;
            if month > 12 {
                year += 1;
                month = 1;
            }
            day = 1;
            hour = first_hour;
            minute = first_minute;
            continue;
        }

        let Some(date) = NaiveDate::from_ymd_opt(year, month, day) else {
            day += 1;
            hour = first_hour;
            minute = first_minute;
            continue;
        };

        let dow = date.weekday().num_days_from_sunday();
        let dom_ok = cron.days_of_month.contains(&day);
        let dow_ok = cron.days_of_week.contains(&dow);
        let day_matches = if cron.dom_restricted && cron.dow_restricted {
            dom_ok || dow_ok
        } else {
            dom_ok && dow_ok
        };
        if !day_matches {
            day += 1;
            hour = first_hour;
            minute = first_minute;
            continue;
        }

        if !cron.hours.contains(&hour) {
            if let Some(&next_h) = cron.hours.range((hour + 1)..).next() {
                hour = next_h;
                minute = first_minute;
            } else {
                day += 1;
                hour = first_hour;
                minute = first_minute;
            }
            continue;
        }

        if !cron.minutes.contains(&minute) {
            if let Some(&next_min) = cron.minutes.range((minute + 1)..).next() {
                minute = next_min;
            } else if let Some(&next_h) = cron.hours.range((hour + 1)..).next() {
                hour = next_h;
                minute = first_minute;
            } else {
                day += 1;
                hour = first_hour;
                minute = first_minute;
            }
            continue;
        }

        if let Some(naive) = date.and_hms_opt(hour, minute, 0) {
            match tz.from_local_datetime(&naive) {
                LocalResult::Single(dt) => {
                    let ts = dt.timestamp_millis();
                    if ts >= start_ms {
                        return Some(ts);
                    }
                }
                LocalResult::Ambiguous(earliest, latest) => {
                    let t1 = earliest.timestamp_millis();
                    if t1 >= start_ms {
                        return Some(t1);
                    }
                    let t2 = latest.timestamp_millis();
                    if t2 >= start_ms {
                        return Some(t2);
                    }
                }
                LocalResult::None => {
                    // Spring-forward DST gap: wall-clock minute does not exist in `tz`.
                }
            }
        }

        // Advance past this minute and keep scanning.
        if let Some(&next_min) = cron.minutes.range((minute + 1)..).next() {
            minute = next_min;
        } else if let Some(&next_h) = cron.hours.range((hour + 1)..).next() {
            hour = next_h;
            minute = first_minute;
        } else {
            day += 1;
            hour = first_hour;
            minute = first_minute;
        }
    }

    None
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}
