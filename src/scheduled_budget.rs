#![expect(
    clippy::float_arithmetic,
    reason = "the panel stores spend caps in USD and SQLite stores micro-dollars"
)]

//! Spend-cap conversion, validation, and display-day boundaries for scheduled tasks.

use crate::*;

/// Largest accepted spend cap: $1000 per day.
const MAX_SPEND_CAP_MICRODOLLARS: i64 = 1_000_000_000;

/// Converts a USD cap to micro-dollars, rejecting non-finite or negative values.
///
/// # Errors
///
/// Returns a Russian message when the value is negative, non-finite, or above
/// the supported daily cap.
pub(crate) fn usd_to_microdollars(usd: f64) -> Result<i64, String> {
    if !usd.is_finite() || usd < 0.0_f64 {
        return Err("лимит расходов должен быть неотрицательным числом".to_owned());
    }
    let micros = (usd * 1_000_000.0_f64).round();
    if micros > f64_of_i64(MAX_SPEND_CAP_MICRODOLLARS) {
        return Err("лимит расходов больше $1000 в день".to_owned());
    }
    format!("{micros:.0}")
        .parse::<i64>()
        .ok()
        .ok_or_else(|| "лимит расходов вне диапазона".to_owned())
}

/// Exact conversion from micro-dollars to USD for the wire shape.
pub(crate) fn microdollars_to_usd(micros: i64) -> f64 {
    f64_of_i64(micros.max(0)) / 1_000_000.0_f64
}

/// `f64` conversion for the cap bound; caps are far below 2^53.
fn f64_of_i64(value: i64) -> f64 {
    let magnitude = u64::try_from(value).unwrap_or_default();
    let high = u32::try_from(magnitude >> 32_i32).unwrap_or_default();
    let low = u32::try_from(magnitude & 0xFFFF_FFFF).unwrap_or_default();
    f64::from(high).mul_add(4_294_967_296.0_f64, f64::from(low))
}

/// Default per-task daily cap from configuration.
pub(crate) fn default_spend_cap_microdollars() -> i64 {
    usd_to_microdollars(config().scheduled.task_spend_cap_usd).unwrap_or(200_000)
}

/// Chat-wide daily cap from configuration.
pub(crate) fn chat_spend_cap_microdollars() -> i64 {
    usd_to_microdollars(config().scheduled.chat_spend_cap_usd).unwrap_or(500_000)
}

/// Display-day boundaries `[start, end)` for a timestamp and offset.
pub(crate) const fn day_bounds(now: i64, offset_secs: i64) -> (i64, i64) {
    let shifted = now.saturating_add(offset_secs);
    let start_shifted = shifted.div_euclid(86_400).saturating_mul(86_400);
    let start = start_shifted.saturating_sub(offset_secs);
    (start, start.saturating_add(86_400))
}

/// Current display-day boundaries.
pub(crate) fn today_bounds(now: i64) -> (i64, i64) {
    day_bounds(now, time_fmt::offset_seconds_at(now))
}

/// Validates a spend cap.
///
/// # Errors
///
/// Returns a Russian message when the cap is outside the supported range.
pub(crate) fn validate_spend_cap(micros: i64) -> Result<(), String> {
    if !(0..=MAX_SPEND_CAP_MICRODOLLARS).contains(&micros) {
        return Err("лимит расходов должен быть от 0 до $1000 в день".to_owned());
    }
    Ok(())
}
