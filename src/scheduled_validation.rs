//! Prompt and cron validation for scheduled tasks.

use crate::config;
use crate::scheduled_cron::ScheduledCron;

/// Trims and validates a prompt against the configured character cap.
///
/// # Errors
///
/// Returns a Russian message when the prompt is blank or too long.
pub(crate) fn validate_prompt(raw: &str) -> Result<String, String> {
    let prompt = raw.trim();
    if prompt.is_empty() {
        return Err("промпт не должен быть пустым".to_owned());
    }
    let limit = config().scheduled.max_prompt_chars;
    if prompt.chars().count() > limit {
        return Err(format!("промпт длиннее {limit} символов"));
    }
    Ok(prompt.to_owned())
}

/// Trims and validates a cron expression.
///
/// # Errors
///
/// Returns a Russian message when the cron syntax, frequency, or horizon fails.
pub(crate) fn validate_cron(raw: &str) -> Result<String, String> {
    let expr = raw.trim();
    if expr.len() > 128 {
        return Err("cron слишком длинный".to_owned());
    }
    let cron = ScheduledCron::parse(expr)?;
    cron.validate(config().scheduled.min_interval_minutes)?;
    Ok(expr.to_owned())
}
