//! Wall-clock formatting for user-facing timestamps.

use crate::*;
use chrono::TimeZone as _;
use core::fmt;

/// Seconds east of UTC at `unix_secs` for display.
pub(crate) fn offset_seconds_at(unix_secs: i64) -> i64 {
    config().time.utc_offset_hours.map_or_else(
        || {
            chrono::Local
                .timestamp_opt(unix_secs, 0)
                .single()
                .map_or_else(
                    || i64::from(chrono::Local::now().offset().local_minus_utc()),
                    |time| i64::from(time.offset().local_minus_utc()),
                )
        },
        |hours| i64::from(hours).saturating_mul(3_600),
    )
}

/// `2026-11-01 (вс) 16:04 UTC+3`.
pub(crate) fn format_weekday_time(unix_secs: i64) -> String {
    format_weekday_time_with(unix_secs, offset_seconds_at(unix_secs))
}

/// `2026-11-01 16:04`.
pub(crate) fn format_stamp(unix_secs: i64) -> String {
    format_stamp_with(unix_secs, offset_seconds_at(unix_secs))
}

/// `2026-11-01 16:04:05 UTC+3`.
pub(crate) fn format_log_stamp(unix_secs: i64) -> String {
    format_log_stamp_with(unix_secs, offset_seconds_at(unix_secs))
}

/// `2026-11-01`.
pub(crate) fn format_day(unix_secs: i64) -> String {
    format_day_with(unix_secs, offset_seconds_at(unix_secs))
}

/// Display hour (`0..=23`).
pub(crate) fn hour(unix_secs: i64) -> u32 {
    hour_with(unix_secs, offset_seconds_at(unix_secs))
}

/// `2026-11-01 16:04 UTC+3` for issue bodies.
pub(crate) fn format_issue_time(unix_secs: i64) -> String {
    let offset = offset_seconds_at(unix_secs);
    format!(
        "{} {}",
        format_stamp_with(unix_secs, offset),
        ZoneLabel(offset)
    )
}

/// `2026-11-01 (вс) 16:04 UTC+3` at a fixed offset.
pub(crate) fn format_weekday_time_with(unix_secs: i64, offset_secs: i64) -> String {
    let parts = parts(unix_secs, offset_secs);
    format!(
        "{:04}-{:02}-{:02} ({}) {:02}:{:02} {}",
        parts.year,
        parts.month,
        parts.day,
        weekday(parts.days),
        parts.hour,
        parts.minute,
        ZoneLabel(offset_secs)
    )
}

/// `2026-11-01 16:04` at a fixed offset.
pub(crate) fn format_stamp_with(unix_secs: i64, offset_secs: i64) -> String {
    let parts = parts(unix_secs, offset_secs);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        parts.year, parts.month, parts.day, parts.hour, parts.minute
    )
}

/// `2026-11-01 16:04:05 UTC+3` at a fixed offset.
pub(crate) fn format_log_stamp_with(unix_secs: i64, offset_secs: i64) -> String {
    let parts = parts(unix_secs, offset_secs);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {}",
        parts.year,
        parts.month,
        parts.day,
        parts.hour,
        parts.minute,
        parts.second,
        ZoneLabel(offset_secs)
    )
}

/// `2026-11-01` at a fixed offset.
pub(crate) fn format_day_with(unix_secs: i64, offset_secs: i64) -> String {
    let parts = parts(unix_secs, offset_secs);
    format!("{:04}-{:02}-{:02}", parts.year, parts.month, parts.day)
}

/// Display hour at a fixed offset.
pub(crate) fn hour_with(unix_secs: i64, offset_secs: i64) -> u32 {
    u32::try_from(parts(unix_secs, offset_secs).hour).unwrap_or(0)
}

/// Civil date and time in the display zone.
struct Parts {
    /// Display-zone year.
    year: i64,
    /// Month, `1..=12`.
    month: i64,
    /// Day of month.
    day: i64,
    /// Hour, `0..=23`.
    hour: i64,
    /// Minute.
    minute: i64,
    /// Second.
    second: i64,
    /// Days since 1970-01-01.
    days: i64,
}

/// Pre-epoch input is clamped to 1970-01-01.
fn parts(unix_secs: i64, offset_secs: i64) -> Parts {
    let shifted = unix_secs.max(0).saturating_add(offset_secs);
    let days = shifted.div_euclid(86_400);
    let rem = shifted.rem_euclid(86_400);
    let hour = rem.div_euclid(3600);
    let minute = rem.rem_euclid(3600).div_euclid(60);
    let second = rem.rem_euclid(60);
    let shifted_days = days.saturating_add(719_468);
    let era = shifted_days.div_euclid(146_097);
    let doe = shifted_days.saturating_sub(era.saturating_mul(146_097));
    let yoe = doe
        .saturating_sub(doe.div_euclid(1460))
        .saturating_add(doe.div_euclid(36_524))
        .saturating_sub(doe.div_euclid(146_096))
        .div_euclid(365);
    let mut year = yoe.saturating_add(era.saturating_mul(400));
    let doy = doe.saturating_sub(
        365_i64
            .saturating_mul(yoe)
            .saturating_add(yoe.div_euclid(4))
            .saturating_sub(yoe.div_euclid(100)),
    );
    let mp = 5_i64.saturating_mul(doy).saturating_add(2).div_euclid(153);
    let day = doy
        .saturating_sub(153_i64.saturating_mul(mp).saturating_add(2).div_euclid(5))
        .saturating_add(1);
    let month = if mp < 10 {
        mp.saturating_add(3)
    } else {
        mp.saturating_sub(9)
    };
    if month <= 2 {
        year = year.saturating_add(1);
    }
    Parts {
        year,
        month,
        day,
        hour,
        minute,
        second,
        days,
    }
}

/// Russian weekday abbreviation for a civil day count.
fn weekday(days: i64) -> &'static str {
    ["вс", "пн", "вт", "ср", "чт", "пт", "сб"]
        .get(usize::try_from(days.saturating_add(4).rem_euclid(7)).unwrap_or(0))
        .copied()
        .unwrap_or("сб")
}

/// `UTC+3` or `UTC+3:30` for an offset, rendered without allocation.
struct ZoneLabel(
    /// Seconds east of UTC.
    i64,
);

impl fmt::Display for ZoneLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let offset_secs = self.0;
        if offset_secs == 0 {
            return f.write_str("UTC");
        }
        let sign = if offset_secs < 0 { '-' } else { '+' };
        let abs = offset_secs.abs();
        let hours = abs.div_euclid(3600);
        let minutes = abs.rem_euclid(3600).div_euclid(60);
        if minutes == 0 {
            write!(f, "UTC{sign}{hours}")
        } else {
            write!(f, "UTC{sign}{hours}:{minutes:02}")
        }
    }
}
