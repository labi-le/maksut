//! Strict five-field cron expressions for scheduled chat tasks.
//!
//! Only `minute hour day-of-month month day-of-week` is accepted. Matching
//! follows the classic Vixie rule: when both day fields are restricted, a day
//! matches if either one matches. Expressions are validated against the
//! configured minimum interval, so `1,2,3 * * * *` cannot bypass a frequency
//! cap that only inspected `*/N`.

use crate::*;
use chrono::{Datelike as _, FixedOffset, LocalResult, NaiveDate, NaiveDateTime, TimeZone as _};

/// Upper bound for the forward search of the next matching minute.
const HORIZON_DAYS: i64 = 5 * 366;
/// Days in the Gregorian 400-year calendar/weekday cycle.
const CALENDAR_CYCLE_DAYS: u64 = 146_097;
/// Minutes in one civil day.
const DAY_MINUTES: u32 = 1_440;

/// Time zone used to resolve wall-clock cron fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScheduleZone {
    /// Fixed offset in whole hours east of UTC.
    Fixed(i32),
    /// Process-local time zone, including DST transitions.
    Local,
}

impl ScheduleZone {
    /// The display zone configured for user-facing timestamps.
    pub(crate) fn current() -> Self {
        config()
            .time
            .utc_offset_hours
            .map_or(Self::Local, Self::Fixed)
    }
}

/// Parsed five-field cron expression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScheduledCron {
    /// Matching minutes, bits `0..=59`.
    minutes: u64,
    /// Matching hours, bits `0..=23`.
    hours: u32,
    /// Matching days of month, bits `1..=31`.
    day_mask: u32,
    /// Matching months, bits `1..=12`.
    months: u16,
    /// Matching weekdays, bits `0..=6`, Sunday is `0`.
    weekday_mask: u8,
    /// The original day-of-month field did not start with `*`.
    day_restricted: bool,
    /// The original day-of-week field did not start with `*`.
    weekday_restricted: bool,
}

impl ScheduledCron {
    /// Parses syntax only; call [`Self::validate`] before storing a value.
    ///
    /// # Errors
    ///
    /// Returns a Russian validation message when the expression is not five
    /// valid cron fields.
    pub(crate) fn parse(expr: &str) -> Result<Self, String> {
        let mut fields = expr.split_whitespace();
        let (
            Some(minutes_field),
            Some(hours_field),
            Some(days_field),
            Some(months_field),
            Some(weekdays_field),
            None,
        ) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        )
        else {
            return Err(
                "cron должен содержать 5 полей: минуты часы день месяц день_недели".to_owned(),
            );
        };
        let minutes = parse_bits(minutes_field, 0, 59, false)?;
        let hours = u32::try_from(parse_bits(hours_field, 0, 23, false)?)
            .ok()
            .ok_or_else(|| "cron: часы вне диапазона".to_owned())?;
        let day_mask = u32::try_from(parse_bits(days_field, 1, 31, false)?)
            .ok()
            .ok_or_else(|| "cron: день месяца вне диапазона".to_owned())?;
        let months = u16::try_from(parse_bits(months_field, 1, 12, false)?)
            .ok()
            .ok_or_else(|| "cron: месяц вне диапазона".to_owned())?;
        let weekday_mask = parse_dow(weekdays_field)?;
        Ok(Self {
            minutes,
            hours,
            day_mask,
            months,
            weekday_mask,
            day_restricted: !days_field.starts_with('*'),
            weekday_restricted: !weekdays_field.starts_with('*'),
        })
    }

    /// Validates frequency, impossible dates, and the five-year horizon.
    ///
    /// # Errors
    ///
    /// Returns a Russian message when the expression has no valid slot in the
    /// next five years or fires more often than `min_interval_minutes`.
    pub(crate) fn validate(&self, min_interval_minutes: u32) -> Result<(), String> {
        self.validate_in(ScheduleZone::current(), unix_now(), min_interval_minutes)
    }

    /// Testable validation against an explicit zone and reference time.
    ///
    /// # Errors
    ///
    /// Returns a Russian message when the schedule is empty in the horizon or
    /// violates `min_interval_minutes`.
    pub(crate) fn validate_in(
        &self,
        zone: ScheduleZone,
        now: i64,
        min_interval_minutes: u32,
    ) -> Result<(), String> {
        if self.next_after_in(zone, now).is_none() {
            return Err("cron не имеет допустимых дат в ближайшие 5 лет".to_owned());
        }
        let mut first_pick: Option<u32> = None;
        let mut previous: Option<u32> = None;
        for hour in 0_u32..24 {
            if self.hours & (1_u32 << hour) == 0 {
                continue;
            }
            for minute in 0_u32..60 {
                if self.minutes & (1_u64 << minute) == 0 {
                    continue;
                }
                let minute_of_day = hour.saturating_mul(60).saturating_add(minute);
                if let Some(prev) = previous
                    && minute_of_day.saturating_sub(prev) < min_interval_minutes
                {
                    return Err(frequency_error(min_interval_minutes));
                }
                if first_pick.is_none() {
                    first_pick = Some(minute_of_day);
                }
                previous = Some(minute_of_day);
            }
        }
        let (Some(first), Some(last)) = (first_pick, previous) else {
            return Ok(());
        };
        let cross_midnight = DAY_MINUTES.saturating_sub(last).saturating_add(first);
        if cross_midnight < min_interval_minutes {
            let start_date = local_time(zone, now)
                .ok_or_else(|| "cron не имеет допустимых дат в ближайшие 5 лет".to_owned())?
                .date();
            if self.has_consecutive_matching_dates(start_date) {
                return Err(frequency_error(min_interval_minutes));
            }
        }
        Ok(())
    }

    /// Whether any two adjacent calendar dates match the day fields.
    fn has_consecutive_matching_dates(&self, start: NaiveDate) -> bool {
        let mut date = start;
        for _ in 0..CALENDAR_CYCLE_DAYS {
            let Some(next) = date.checked_add_days(chrono::Days::new(1)) else {
                break;
            };
            if self.matches_date(date) && self.matches_date(next) {
                return true;
            }
            date = next;
        }
        false
    }

    /// Next matching Unix timestamp strictly after `from`, in the current zone.
    pub(crate) fn next_after(&self, from: i64) -> Option<i64> {
        self.next_after_in(ScheduleZone::current(), from)
    }

    /// Next matching Unix timestamp strictly after `from`.
    pub(crate) fn next_after_in(&self, zone: ScheduleZone, from: i64) -> Option<i64> {
        let start_date = local_time(zone, from)?.date();
        for day_offset in 0..=HORIZON_DAYS {
            let date =
                start_date.checked_add_days(chrono::Days::new(u64::try_from(day_offset).ok()?))?;
            if !self.matches_date(date) {
                continue;
            }
            if let Some(found) = self.first_time_on(zone, date, from) {
                return Some(found);
            }
        }
        None
    }

    /// Next `count` matching Unix timestamps after `from`.
    pub(crate) fn next_runs(&self, from: i64, count: usize) -> Vec<i64> {
        self.next_runs_in(ScheduleZone::current(), from, count)
    }

    /// Testable `next_runs` against an explicit zone.
    pub(crate) fn next_runs_in(&self, zone: ScheduleZone, from: i64, count: usize) -> Vec<i64> {
        let mut runs = Vec::with_capacity(count);
        let mut cursor = from;
        for _ in 0..count {
            let Some(next) = self.next_after_in(zone, cursor) else {
                break;
            };
            runs.push(next);
            cursor = next;
        }
        runs
    }

    /// Whether the calendar date matches the month and day fields.
    fn matches_date(&self, date: NaiveDate) -> bool {
        let month = date.month();
        let day = date.day();
        let month_mask = 1_u16 << month;
        if self.months & month_mask == 0 || !(1..=31).contains(&day) {
            return false;
        }
        let day_match = self.day_mask & (1_u32 << day) != 0;
        let weekday = date.weekday().num_days_from_sunday();
        let weekday_match = self.weekday_mask & (1_u8 << weekday) != 0;
        if self.day_restricted && self.weekday_restricted {
            day_match || weekday_match
        } else {
            day_match && weekday_match
        }
    }

    /// Earliest matching instant on one date strictly after `from`.
    fn first_time_on(&self, zone: ScheduleZone, date: NaiveDate, from: i64) -> Option<i64> {
        self.first_time_on_with(date, from, |naive| resolve_local(zone, naive))
    }

    /// Earliest matching instant on one date for a deterministic time resolver.
    pub(crate) fn first_time_on_with<F>(
        &self,
        date: NaiveDate,
        from: i64,
        resolve: F,
    ) -> Option<i64>
    where
        F: Fn(NaiveDateTime) -> Vec<i64>,
    {
        let mut earliest: Option<i64> = None;
        for hour in 0_u32..24 {
            if self.hours & (1_u32 << hour) == 0 {
                continue;
            }
            for minute in 0_u64..60 {
                if self.minutes & (1_u64 << minute) == 0 {
                    continue;
                }
                let Ok(minute_number) = u32::try_from(minute) else {
                    continue;
                };
                let Some(naive) = date.and_hms_opt(hour, minute_number, 0) else {
                    continue;
                };
                for candidate in resolve(naive) {
                    if candidate > from && earliest.is_none_or(|current| candidate < current) {
                        earliest = Some(candidate);
                    }
                }
            }
        }
        earliest
    }
}

/// User-facing error for schedules that violate the interval floor.
fn frequency_error(min_interval_minutes: u32) -> String {
    format!("cron слишком частый: минимальный интервал {min_interval_minutes} мин")
}

/// Parses one numeric field into a bitmask.
///
/// # Errors
///
/// Returns a Russian message when the field has invalid syntax or values.
fn parse_bits(field: &str, min: u32, max: u32, map_dow: bool) -> Result<u64, String> {
    if field.is_empty() {
        return Err("cron: пустое поле".to_owned());
    }
    let mut bits = 0_u64;
    for part in field.split(',') {
        if part.is_empty() {
            return Err("cron: пустой элемент списка".to_owned());
        }
        let (base, step) = match part.split_once('/') {
            Some((base, raw_step)) => {
                let step = raw_step
                    .parse::<u32>()
                    .ok()
                    .ok_or_else(|| "cron: шаг должен быть числом".to_owned())?;
                if step == 0 {
                    return Err("cron: шаг не может быть нулём".to_owned());
                }
                (base, step)
            }
            None => (part, 1_u32),
        };
        let (start, end) = if base == "*" {
            (min, max)
        } else if let Some((raw_start, raw_end)) = base.split_once('-') {
            let start = parse_value(raw_start, min, max, map_dow)?;
            let end = parse_value(raw_end, min, max, map_dow)?;
            if start > end {
                return Err("cron: начало диапазона больше конца".to_owned());
            }
            (start, end)
        } else {
            let start = parse_value(base, min, max, map_dow)?;
            let end = if part.contains('/') { max } else { start };
            (start, end)
        };
        let mut value = start;
        while value <= end {
            let bit = if map_dow && value == 7 { 0 } else { value };
            bits |= 1_u64 << bit;
            value = match value.checked_add(step) {
                Some(next) => next,
                None => break,
            };
        }
    }
    Ok(bits)
}

/// Parses day-of-week separately, mapping `7` to Sunday.
///
/// # Errors
///
/// Returns a Russian message when the field has invalid syntax or values.
fn parse_dow(field: &str) -> Result<u8, String> {
    let bits = parse_bits(field, 0, 7, true)?;
    u8::try_from(bits)
        .ok()
        .ok_or_else(|| "cron: день недели вне диапазона".to_owned())
}

/// Parses one numeric value in `min..=max`.
///
/// # Errors
///
/// Returns a Russian message when the value is not a number in range.
fn parse_value(raw: &str, min: u32, max: u32, map_dow: bool) -> Result<u32, String> {
    if raw.is_empty() || !raw.chars().all(|ch| ch.is_ascii_digit()) {
        return Err("cron: поле должно состоять из чисел".to_owned());
    }
    let value = raw
        .parse::<u32>()
        .ok()
        .ok_or_else(|| "cron: число вне диапазона".to_owned())?;
    let effective = if map_dow && value == 7 { 0 } else { value };
    if (value > max && !(map_dow && value == 7)) || effective < min || effective > max {
        return Err(format!(
            "cron: значение {value} вне диапазона {min}..={max}"
        ));
    }
    Ok(value)
}

/// Civil local time of one Unix timestamp in `zone`.
fn local_time(zone: ScheduleZone, unix_secs: i64) -> Option<NaiveDateTime> {
    match zone {
        ScheduleZone::Fixed(hours) => {
            let offset = FixedOffset::east_opt(hours.checked_mul(3_600)?)?;
            offset
                .timestamp_opt(unix_secs, 0)
                .single()
                .map(|dt| dt.naive_local())
        }
        ScheduleZone::Local => match chrono::Local.timestamp_opt(unix_secs, 0) {
            LocalResult::Single(dt) => Some(dt.naive_local()),
            LocalResult::Ambiguous(first, _) => Some(first.naive_local()),
            LocalResult::None => None,
        },
    }
}

/// Converts one local wall-clock time to candidate Unix timestamps.
///
/// A spring-forward gap yields no candidate. A fall-back fold yields both
/// instants; callers pick the earliest one strictly after their bound.
fn resolve_local(zone: ScheduleZone, naive: NaiveDateTime) -> Vec<i64> {
    match zone {
        ScheduleZone::Fixed(hours) => FixedOffset::east_opt(hours.saturating_mul(3_600))
            .and_then(|offset| offset.from_local_datetime(&naive).single())
            .map(|dt| vec![dt.timestamp()])
            .unwrap_or_default(),
        ScheduleZone::Local => match chrono::Local.from_local_datetime(&naive) {
            LocalResult::Single(dt) => vec![dt.timestamp()],
            LocalResult::Ambiguous(first, second) => {
                let first_ts = first.timestamp();
                let second_ts = second.timestamp();
                if first_ts == second_ts {
                    vec![first_ts]
                } else {
                    vec![first_ts.min(second_ts), first_ts.max(second_ts)]
                }
            }
            LocalResult::None => Vec::new(),
        },
    }
}

/// Next local slot for a cron expression after `from`.
pub(crate) fn next_slot(expr: &str, from: i64) -> Option<i64> {
    ScheduledCron::parse(expr).ok()?.next_after(from)
}

/// Upcoming slots for the panel preview.
pub(crate) fn preview_slots(expr: &str, from: i64, count: usize) -> Vec<i64> {
    ScheduledCron::parse(expr)
        .map(|cron| cron.next_runs(from, count))
        .unwrap_or_default()
}
