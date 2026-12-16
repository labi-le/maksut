use crate::scheduled_cron::{ScheduleZone, ScheduledCron};
use crate::scheduled_runner;
use chrono::{FixedOffset, NaiveDate, NaiveDateTime, TimeZone as _};

/// Builds a fixed-offset timestamp.
///
/// # Panics
///
/// Panics when the fixed offset or calendar time is invalid.
fn local(offset_hours: i32, year: i32, month: u32, day: u32, hour: u32, minute: u32) -> i64 {
    FixedOffset::east_opt(offset_hours.saturating_mul(3_600))
        .unwrap()
        .with_ymd_and_hms(year, month, day, hour, minute, 0)
        .unwrap()
        .timestamp()
}

/// # Panics
///
/// Panics when a valid cron expression is rejected or scheduled differently.
#[test]
fn five_field_cron_computes_next_slot_in_display_zone() {
    let zone = ScheduleZone::Fixed(3);
    let cron = ScheduledCron::parse("0 10 * * *").unwrap();
    let from = local(3, 2026, 1, 1, 3, 0);
    assert_eq!(
        cron.next_after_in(zone, from),
        Some(local(3, 2026, 1, 1, 10, 0))
    );
    assert_eq!(
        cron.next_runs_in(zone, from, 2),
        vec![local(3, 2026, 1, 1, 10, 0), local(3, 2026, 1, 2, 10, 0)]
    );
}

/// # Panics
///
/// Panics when validation accepts a schedule outside the interval floor.
#[test]
fn frequency_floor_is_semantic_not_syntactic() {
    let zone = ScheduleZone::Fixed(0);
    let now = local(0, 2026, 1, 1, 0, 0);
    let ok = ScheduledCron::parse("*/30 * * * *").unwrap();
    ok.validate_in(zone, now, 30).unwrap();
    for expr in ["*/15 * * * *", "1,2,3 * * * *", "0,1 * * * *"] {
        let cron = ScheduledCron::parse(expr).unwrap();
        let error = cron.validate_in(zone, now, 30).unwrap_err();
        assert!(error.contains("слишком частый"), "{expr}: {error}");
    }
    let daily = ScheduledCron::parse("0 10 * * *").unwrap();
    daily.validate_in(zone, now, 30).unwrap();
}

/// # Panics
///
/// Panics when frequency validation depends on where the sampling window ends.
#[test]
fn frequency_floor_checks_the_whole_day_and_midnight_boundary() {
    let zone = ScheduleZone::Fixed(0);
    let now = local(0, 2026, 1, 1, 0, 0);
    let dense = ScheduledCron::parse(
        "0,2,4,6,8,10,12,14,16,18,20,22,24,26,28,30,32,34,36,38,40,42,44,46,48,50,52,54,56,59 0,5,10,15,23 * * *",
    )
    .unwrap();
    let error = dense.validate_in(zone, now, 2).unwrap_err();
    assert!(error.contains("слишком частый"), "{error}");
    dense.validate_in(zone, now, 1).unwrap();
    let weekly = ScheduledCron::parse("0,59 0,23 * * 1").unwrap();
    weekly.validate_in(zone, now, 2).unwrap();
}

/// # Panics
///
/// Panics when a Vixie day-of-month/day-of-week match differs from OR semantics.
#[test]
fn dom_and_dow_use_vixie_or_semantics() {
    let zone = ScheduleZone::Fixed(3);
    let cron = ScheduledCron::parse("0 0 1 * 1").unwrap();
    let from = local(3, 2026, 1, 1, 3, 0);
    // Monday 2026-01-05 comes before the next 1st of month.
    assert_eq!(
        cron.next_after_in(zone, from),
        Some(local(3, 2026, 1, 5, 0, 0))
    );
    let only_dom = ScheduledCron::parse("0 0 1 * *").unwrap();
    assert_eq!(
        only_dom.next_after_in(zone, from),
        Some(local(3, 2026, 2, 1, 0, 0))
    );
}

/// # Panics
///
/// Panics when a fall-back fold hides the second occurrence of a local time.
#[test]
fn fall_back_fold_keeps_the_second_occurrence() {
    let date = NaiveDate::from_ymd_opt(2025, 10, 26).unwrap();
    let resolver = |naive: NaiveDateTime| {
        let hour = chrono::Timelike::hour(&naive);
        let minute = chrono::Timelike::minute(&naive);
        match (hour, minute) {
            (2, 0) => vec![1_000, 5_000],
            (2, 30) => vec![1_300, 5_300],
            _ => vec![naive.and_utc().timestamp()],
        }
    };
    let cron = ScheduledCron::parse("30 2 * * *").unwrap();
    assert_eq!(
        cron.first_time_on_with(date, 1_400, resolver),
        Some(5_300),
        "the second 02:30 after the first 02:30 is the next slot"
    );
    let pair = ScheduledCron::parse("0,30 2 * * *").unwrap();
    assert_eq!(
        pair.first_time_on_with(date, 1_100, resolver),
        Some(1_300),
        "the earliest candidate across folded wall times wins"
    );
}

/// # Panics
///
/// Panics when a star-step day field is treated as restricted.
#[test]
fn star_step_fields_are_not_restricted() {
    let zone = ScheduleZone::Fixed(0);
    let cron = ScheduledCron::parse("0 9 1 * */2").unwrap();
    let from = local(0, 2026, 1, 1, 10, 0);
    // Thursday 2026-01-01 is an allowed weekday, but January 1 already passed;
    // the next allowed 1st is Sunday 2026-02-01, not Saturday 2026-01-03.
    assert_eq!(
        cron.next_after_in(zone, from),
        Some(local(0, 2026, 2, 1, 9, 0))
    );
}

/// # Panics
///
/// Panics when impossible dates or malformed fields are accepted.
#[test]
fn invalid_and_impossible_expressions_are_rejected() {
    let zone = ScheduleZone::Fixed(0);
    let now = local(0, 2026, 1, 1, 0, 0);
    let impossible = ScheduledCron::parse("0 0 30 2 *").unwrap();
    assert_eq!(impossible.next_after_in(zone, now), None);
    assert!(impossible.validate_in(zone, now, 30).is_err());
    for expr in [
        "0 10 * *",
        "0 10 * * * *",
        "60 10 * * *",
        "0 24 * * *",
        "0 0 0 * *",
        "0 0 * 13 *",
        "*/0 * * * *",
        "10-5 * * * *",
        "0 10 * * 8",
        "mon * * * *",
    ] {
        assert!(ScheduledCron::parse(expr).is_err(), "{expr}");
    }
}

/// # Panics
///
/// Panics when lists, ranges, steps, or Sunday `7` map incorrectly.
#[test]
fn lists_ranges_steps_and_sunday_seven_work() {
    let zone = ScheduleZone::Fixed(0);
    let from = local(0, 2026, 1, 1, 0, 0);
    let steps = ScheduledCron::parse("5-10/2 * * * *").unwrap();
    assert_eq!(
        steps.next_after_in(zone, from),
        Some(local(0, 2026, 1, 1, 0, 5))
    );
    let seven = ScheduledCron::parse("0 0 * * 7").unwrap();
    let zero = ScheduledCron::parse("0 0 * * 0").unwrap();
    assert_eq!(
        seven.next_after_in(zone, from),
        zero.next_after_in(zone, from)
    );
    assert_eq!(
        seven.next_after_in(zone, from),
        Some(local(0, 2026, 1, 4, 0, 0))
    );
    let daily = ScheduledCron::parse("0 0 * * *").unwrap();
    assert_eq!(daily.next_runs_in(zone, from, 2).len(), 2);
}

/// # Panics
///
/// Panics when the minute-boundary wait is wrong.
#[test]
fn tick_wait_aligns_to_the_next_minute() {
    assert_eq!(scheduled_runner::next_tick_secs(120), 60);
    assert_eq!(scheduled_runner::next_tick_secs(121), 59);
    assert_eq!(scheduled_runner::next_tick_secs(179), 1);
}
