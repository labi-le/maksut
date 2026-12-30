use crate::config_sections::TimeSettings;
use crate::*;

/// Accepted `log.level` names.
const LOG_LEVELS: [&str; 6] = ["trace", "debug", "info", "warn", "error", "off"];

#[expect(
    clippy::multiple_inherent_impl,
    reason = "validation lives in its own module so the `Config` type declaration stays in `config.rs`"
)]
impl Config {
    /// Rejects values that would silently disable a bound: zero timeouts, zero
    /// retries, unbounded caches, or caps that exceed a hard protocol limit.
    ///
    /// # Errors
    ///
    /// Returns the first failing section's error.
    pub(crate) fn validate(&self) -> Result<(), String> {
        self.log.validate()?;
        self.time.validate()?;
        self.paths.validate()?;
        self.telegram.validate()?;
        self.chat.validate()?;
        self.github.validate()?;
        self.voice.validate()?;
        self.llm.validate()?;
        self.router.validate()?;
        self.search.validate()?;
        self.research.validate()?;
        self.read_url.validate()?;
        self.media.validate()?;
        self.memory.validate()?;
        self.media_cache.validate()?;
        self.garage.validate()?;
        self.code.validate()?;
        self.improve.validate()?;
        self.chat_audit.validate()?;
        self.scheduled.validate()?;
        self.cookies.validate()?;
        self.image_fetch.validate()?;
        self.cleanup.validate()?;
        self.usage.validate()?;
        self.web.validate()?;
        self.retry.validate()?;
        self.python_sandbox.validate()
    }
}

impl TimeSettings {
    /// # Errors
    ///
    /// Returns an error when the offset is outside `-12..=14` hours.
    pub(crate) fn validate(&self) -> Result<(), String> {
        match self.utc_offset_hours {
            Some(hours) if !(-12..=14).contains(&hours) => {
                Err("time.utc_offset_hours must be between -12 and 14".to_owned())
            }
            _ => Ok(()),
        }
    }
}

/// Checks a `u64` setting against an inclusive range.
///
/// # Errors
///
/// Returns an error naming `key` when `value` is outside `min..=max`.
pub(crate) fn count(key: &str, value: u64, min: u64, max: u64) -> Result<(), String> {
    if value < min || value > max {
        return Err(format!("{key} must be between {min} and {max}"));
    }
    Ok(())
}

/// Checks a `usize` setting against an inclusive range.
///
/// # Errors
///
/// Returns an error naming `key` when `value` is outside `min..=max`.
pub(crate) fn usize_count(key: &str, value: usize, min: usize, max: usize) -> Result<(), String> {
    if value < min || value > max {
        return Err(format!("{key} must be between {min} and {max}"));
    }
    Ok(())
}

/// Checks an `i64` setting against an inclusive range.
///
/// # Errors
///
/// Returns an error naming `key` when `value` is outside `min..=max`.
pub(crate) fn signed(key: &str, value: i64, min: i64, max: i64) -> Result<(), String> {
    if value < min || value > max {
        return Err(format!("{key} must be between {min} and {max}"));
    }
    Ok(())
}

/// Checks that a string setting is not blank.
///
/// # Errors
///
/// Returns an error naming `key` when the value is empty or whitespace.
pub(crate) fn non_empty(key: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("{key} must not be empty"));
    }
    Ok(())
}

impl LogSettings {
    /// Validates the log level and ring buffer bounds.
    ///
    /// # Errors
    ///
    /// Returns an error naming the offending key when a value is invalid.
    pub(crate) fn validate(&self) -> Result<(), String> {
        if !LOG_LEVELS.contains(&self.level.as_str()) {
            return Err(format!(
                "log.level must be one of {}",
                LOG_LEVELS.join(", ")
            ));
        }
        usize_count("log.ring_lines", self.ring_lines, 50, 15_000)?;
        usize_count(
            "log.ring_max_bytes",
            self.ring_max_bytes,
            0x4000,
            0x00C0_0000,
        )
    }
}

impl PathSettings {
    /// Validates that every configured path is non-empty.
    ///
    /// # Errors
    ///
    /// Returns an error naming the first empty path setting.
    pub(crate) fn validate(&self) -> Result<(), String> {
        for (key, value) in [
            ("paths.database_url", &self.database_url),
            ("paths.download_dir", &self.download_dir),
            ("paths.ytdlp_bin", &self.ytdlp_bin),
            ("paths.python_bin", &self.python_bin),
            ("paths.twitter_helper", &self.twitter_helper),
            ("paths.code_dir", &self.code_dir),
            ("paths.self_improve_dir", &self.self_improve_dir),
            ("paths.sticker_sets_file", &self.sticker_sets_file),
            (
                "paths.sticker_descriptions_file",
                &self.sticker_descriptions_file,
            ),
        ] {
            non_empty(key, value)?;
        }
        Ok(())
    }
}

impl TelegramSettings {
    /// Validates the Telegram timeouts and upload ceiling.
    ///
    /// # Errors
    ///
    /// Returns an error naming the offending key when a value is out of range.
    pub(crate) fn validate(&self) -> Result<(), String> {
        count(
            "telegram.connect_timeout_secs",
            self.connect_timeout_secs,
            1,
            180,
        )?;
        count(
            "telegram.request_timeout_secs",
            self.request_timeout_secs,
            1,
            10_800,
        )?;
        count(
            "telegram.pool_idle_timeout_secs",
            self.pool_idle_timeout_secs,
            1,
            10_800,
        )?;
        count(
            "telegram.tcp_keepalive_secs",
            self.tcp_keepalive_secs,
            1,
            10_800,
        )?;
        // Telegram's own upload ceiling; a larger value would fail every send.
        count(
            "telegram.file_limit_bytes",
            self.file_limit_bytes,
            1,
            50_000_000,
        )
    }
}

impl ChatSettings {
    /// Validates token budgets, capacity limits, and per-reply allowances.
    ///
    /// # Errors
    ///
    /// Returns an error naming the offending key when a value is out of range.
    pub(crate) fn validate(&self) -> Result<(), String> {
        self.validate_budgets()?;
        self.validate_capacity()?;
        self.validate_per_reply_calls()
    }

    /// # Errors
    ///
    /// Returns an error naming the offending key when a value is out of range.
    fn validate_budgets(&self) -> Result<(), String> {
        usize_count("chat.tool_rounds", self.tool_rounds, 1, 512)?;
        count("chat.max_tokens", u64::from(self.max_tokens), 1, 0x8000)?;
        count(
            "chat.status_max_tokens",
            u64::from(self.status_max_tokens),
            1,
            0x8000,
        )?;
        count(
            "chat.research_max_tokens",
            u64::from(self.research_max_tokens),
            1,
            0x8000,
        )?;
        count(
            "chat.reasoning_max_tokens",
            u64::from(self.reasoning_max_tokens),
            1,
            0x8000,
        )?;
        count(
            "chat.typing_keepalive_secs",
            self.typing_keepalive_secs,
            1,
            180,
        )?;
        count("chat.cooldown_ms", self.cooldown_ms, 0, 180_000)?;
        count(
            "chat.followup_window_secs",
            self.followup_window_secs,
            1,
            259_200,
        )?;
        usize_count("chat.reply_max_chars", self.reply_max_chars, 100, 4096)?;
        usize_count("chat.rich_max_chars", self.rich_max_chars, 100, 0x8000)?;
        usize_count(
            "chat.research_body_chars",
            self.research_body_chars,
            100,
            300_000,
        )?;
        usize_count(
            "chat.research_sources_chars",
            self.research_sources_chars,
            100,
            300_000,
        )?;
        usize_count(
            "chat.research_max_chars",
            self.research_max_chars,
            100,
            300_000,
        )?;
        if self.research_max_chars < self.research_body_chars {
            return Err("chat.research_max_chars must be at least chat.research_body_chars".into());
        }
        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error naming the offending key when a value is out of range.
    fn validate_capacity(&self) -> Result<(), String> {
        usize_count("chat.concurrency", self.concurrency, 1, 192)?;
        usize_count("chat.max_active_chats", self.max_active_chats, 1, 1_000_000)?;
        usize_count("chat.max_pace_entries", self.max_pace_entries, 1, 1_000_000)?;
        usize_count("chat.max_chat_locks", self.max_chat_locks, 1, 1_000_000)?;
        usize_count(
            "chat.max_user_rate_limits",
            self.max_user_rate_limits,
            1,
            1_000_000,
        )?;
        count(
            "chat.discovered_url_ttl_secs",
            self.discovered_url_ttl_secs,
            1,
            259_200,
        )?;
        usize_count(
            "chat.discovered_urls_per_chat",
            self.discovered_urls_per_chat,
            1,
            3072,
        )?;
        count(
            "chat.profile_cache_ttl_secs",
            self.profile_cache_ttl_secs,
            1,
            259_200,
        )?;
        usize_count(
            "chat.profile_cache_max_entries",
            self.profile_cache_max_entries,
            1,
            0x0003_0000,
        )?;
        count("chat.image_max_bytes", self.image_max_bytes, 1, 150_000_000)?;
        usize_count("chat.image_concurrency", self.image_concurrency, 1, 192)?;
        count("chat.image_timeout_secs", self.image_timeout_secs, 1, 1800)?;
        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error naming an out-of-range per-reply allowance.
    fn validate_per_reply_calls(&self) -> Result<(), String> {
        for (key, value) in [
            (
                "chat.read_url_calls_per_reply",
                self.read_url_calls_per_reply,
            ),
            (
                "chat.inspect_code_calls_per_reply",
                self.inspect_code_calls_per_reply,
            ),
            (
                "chat.chat_profile_calls_per_reply",
                self.chat_profile_calls_per_reply,
            ),
            (
                "chat.read_logs_calls_per_reply",
                self.read_logs_calls_per_reply,
            ),
            (
                "chat.remember_self_calls_per_reply",
                self.remember_self_calls_per_reply,
            ),
            ("chat.search_calls_per_reply", self.search_calls_per_reply),
            (
                "chat.research_calls_per_reply",
                self.research_calls_per_reply,
            ),
            (
                "chat.chat_search_calls_per_reply",
                self.chat_search_calls_per_reply,
            ),
            (
                "chat.usage_stats_calls_per_reply",
                self.usage_stats_calls_per_reply,
            ),
            (
                "chat.research_status_calls_per_reply",
                self.research_status_calls_per_reply,
            ),
            (
                "chat.research_cancel_calls_per_reply",
                self.research_cancel_calls_per_reply,
            ),
            ("chat.github_calls_per_reply", self.github_calls_per_reply),
            (
                "chat.github_comment_calls_per_reply",
                self.github_comment_calls_per_reply,
            ),
            (
                "chat.send_chat_media_calls_per_reply",
                self.send_chat_media_calls_per_reply,
            ),
            (
                "chat.transcribe_image_calls_per_reply",
                self.transcribe_image_calls_per_reply,
            ),
            ("chat.python_calls_per_reply", self.python_calls_per_reply),
        ] {
            usize_count(key, value, 1, 192)?;
        }
        Ok(())
    }
}

impl LlmSettings {
    /// Validates the LLM endpoint, timeouts, response cap, and reasoning tier.
    ///
    /// # Errors
    ///
    /// Returns an error naming the offending key when a value is invalid.
    pub(crate) fn validate(&self) -> Result<(), String> {
        non_empty("llm.base_url", &self.base_url)?;
        non_empty("llm.model", &self.model)?;
        count(
            "llm.request_timeout_secs",
            self.request_timeout_secs,
            1,
            1800,
        )?;
        usize_count(
            "llm.max_response_bytes",
            self.max_response_bytes,
            1024,
            12 * 1024 * 1024,
        )?;
        // An unknown tier would otherwise become `ReasoningMode::Fixed(<typo>)`
        // and make the provider reject every first attempt.
        if let Some(raw) = self.reasoning_effort.as_deref() {
            let tier = raw.trim().to_ascii_lowercase();
            if !tier.is_empty()
                && !matches!(tier.as_str(), "none" | "auto" | "low" | "medium" | "high")
            {
                return Err(
                    "llm.reasoning_effort must be one of none, low, medium, high, auto".into(),
                );
            }
        }
        self.reasoning.validate()
    }
}

impl ReasoningSettings {
    /// One of the three tiers `auto` can actually return; `none` and unknown
    /// names are configuration errors, not fallbacks.
    ///
    /// # Errors
    ///
    /// Returns an error naming `key` when the value is not a reasoning tier.
    fn tier(key: &str, value: &str) -> Result<Effort, String> {
        match Effort::parse(value) {
            Some(tier @ (Effort::Low | Effort::Medium | Effort::High)) => Ok(tier),
            _ => Err(format!(
                "{key} must be one of {}",
                ["low", "medium", "high"].join(", ")
            )),
        }
    }

    /// Validates the reasoning endpoint, tiers, and concurrency.
    ///
    /// # Errors
    ///
    /// Returns an error naming the offending key when a value is invalid.
    pub(crate) fn validate(&self) -> Result<(), String> {
        non_empty("llm.reasoning.model", &self.model)?;
        let default = Self::tier("llm.reasoning.default", &self.default)?;
        let max = Self::tier("llm.reasoning.max", &self.max)?;
        if default > max {
            return Err("llm.reasoning.default must not exceed llm.reasoning.max".into());
        }
        count("llm.reasoning.timeout_ms", self.timeout_ms, 100, 30_000)?;
        usize_count(
            "llm.reasoning.max_response_bytes",
            self.max_response_bytes,
            1024,
            3 * 1024 * 1024,
        )?;
        usize_count("llm.reasoning.concurrency", self.concurrency, 1, 192)?;
        if !self.min_confidence.is_finite() || !(0.0_f64..=1.0_f64).contains(&self.min_confidence) {
            return Err("llm.reasoning.min_confidence must be between 0 and 1".to_owned());
        }
        parse_http_endpoint(&self.url, "llm.reasoning.url").map(|_| ())
    }
}

impl SearchSettings {
    /// Validates the search endpoint and the deadline ordering.
    ///
    /// # Errors
    ///
    /// Returns an error naming the offending key when a value is invalid.
    pub(crate) fn validate(&self) -> Result<(), String> {
        if let Some(url) = &self.url {
            non_empty("search.url", url)?;
        }
        count("search.http_timeout_secs", self.http_timeout_secs, 1, 900)?;
        usize_count("search.max_bytes", self.max_bytes, 1024, 48 * 1024 * 1024)?;
        usize_count("search.result_chars", self.result_chars, 100, 300_000)?;
        count("search.auto_deadline_secs", self.auto_deadline_secs, 1, 900)?;
        count(
            "search.public_soft_deadline_secs",
            self.public_soft_deadline_secs,
            1,
            900,
        )?;
        count(
            "search.public_hard_deadline_secs",
            self.public_hard_deadline_secs,
            1,
            900,
        )?;
        if self.public_soft_deadline_secs > self.public_hard_deadline_secs {
            return Err(
                "search.public_soft_deadline_secs must not exceed search.public_hard_deadline_secs"
                    .into(),
            );
        }
        if self.public_hard_deadline_secs > self.auto_deadline_secs {
            return Err(
                "search.public_hard_deadline_secs must not exceed search.auto_deadline_secs".into(),
            );
        }
        Ok(())
    }
}
