//! Tests for display-time formatting.

use crate::time_fmt::{
    format_compact_day_with, format_day_with, format_log_stamp_with, format_stamp_with,
    format_weekday_time_with, hour_with,
};

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn formats_a_fixed_offset() {
    let ts = 1_793_538_240;
    assert_eq!(format_weekday_time_with(ts, 0), "2026-11-01 (вс) 13:04 UTC");
    assert_eq!(
        format_weekday_time_with(ts, 10_800),
        "2026-11-01 (вс) 16:04 UTC+3"
    );
    assert_eq!(format_stamp_with(ts, 7_200), "2026-11-01 15:04");
    assert_eq!(
        format_log_stamp_with(ts, 19_800),
        "2026-11-01 18:34:00 UTC+5:30"
    );
    assert_eq!(format_day_with(ts, 10_800), "2026-11-01");
    assert_eq!(format_compact_day_with(ts, 10_800), "20261101");
    assert_eq!(hour_with(ts, 10_800), 16);
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn rolls_the_day_over_at_the_display_midnight() {
    let ts = 1_796_853_600;
    assert_eq!(format_day_with(ts, 0), "2026-12-09");
    assert_eq!(format_day_with(ts, 10_800), "2026-12-10");
    assert_eq!(hour_with(ts, 10_800), 1);
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn clamps_pre_epoch_input() {
    assert_eq!(format_stamp_with(-10, 10_800), "1970-01-01 03:00");
}
