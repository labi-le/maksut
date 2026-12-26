use crate::config_validate::{count, non_empty, signed, usize_count};
use crate::{
    ChatAuditSettings, CleanupSettings, CodeSettings, CookieSettings, GithubSettings,
    ImageFetchSettings, ImproveSettings, PythonSandboxSettings, RetryPolicy, RetrySettings,
    RouterMode, RouterSettings, ScheduledSettings, SocketAddr, UsageSettings, VoiceSettings,
    WebSettings, parse_http_endpoint,
};

impl VoiceSettings {
    /// Checks the voice transcription limits.
    ///
    /// # Errors
    ///
    /// Returns the first malformed or out-of-range setting.
    pub(crate) fn validate(&self) -> Result<(), String> {
        drop(parse_http_endpoint(&self.base_url, "voice.base_url")?);
        count("voice.timeout_secs", self.timeout_secs, 5, 360)?;
        count("voice.max_bytes", self.max_bytes, 0x0001_0000, 62_914_560)?;
        count("voice.max_duration_secs", self.max_duration_secs, 5, 5400)?;
        usize_count(
            "voice.max_transcript_chars",
            self.max_transcript_chars,
            100,
            24_000,
        )?;
        usize_count("voice.concurrency", self.concurrency, 1, 48)
    }
}

impl WebSettings {
    /// Checks the web settings listener, public URL, and body limits.
    ///
    /// # Errors
    ///
    /// Returns the first malformed or out-of-range setting.
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.listen.parse::<SocketAddr>().is_err() {
            return Err("web.listen must be a socket address like 0.0.0.0:8090".into());
        }
        if let Some(raw) = &self.public_url {
            let url = parse_http_endpoint(raw, "web.public_url")?;
            if url.scheme() != "https" {
                return Err("web.public_url must use https".into());
            }
            // The router serves `/`, `/app.js`, `/style.css` and `/api/*` at the
            // root and the documented nginx snippet does not strip a prefix, so
            // a path segment would load a page whose API calls 404.
            if url.path() != "/" {
                return Err("web.public_url must not carry a path prefix".into());
            }
        }
        count(
            "web.auth_max_age_secs",
            self.auth_max_age_secs,
            60,
            1_814_400,
        )?;
        usize_count("web.max_body_bytes", self.max_body_bytes, 1024, 0x0030_0000)
    }
}

impl CodeSettings {
    /// Checks the code inspection tool limits.
    ///
    /// # Errors
    ///
    /// Returns the first out-of-range setting.
    pub(crate) fn validate(&self) -> Result<(), String> {
        count(
            "code.max_file_bytes",
            self.max_file_bytes,
            1024,
            48 * 1024 * 1024,
        )?;
        usize_count("code.max_output_chars", self.max_output_chars, 100, 600_000)?;
        usize_count("code.max_matches", self.max_matches, 1, 3000)?;
        usize_count("code.max_line_chars", self.max_line_chars, 20, 12_288)?;
        signed("code.memory_max_rows", self.memory_max_rows, 1, 3000)?;
        usize_count("code.memory_max_chars", self.memory_max_chars, 100, 60_000)?;
        usize_count("code.topic_max_chars", self.topic_max_chars, 10, 1500)?;
        usize_count("code.fact_max_chars", self.fact_max_chars, 10, 6000)?;
        usize_count("code.url_max_chars", self.url_max_chars, 32, 12_288)
    }
}

impl ImproveSettings {
    /// Checks the self-improvement tool limits.
    ///
    /// # Errors
    ///
    /// Returns the first out-of-range setting.
    pub(crate) fn validate(&self) -> Result<(), String> {
        usize_count("improve.goal_max_chars", self.goal_max_chars, 100, 60_000)?;
        usize_count(
            "improve.feedback_max_chars",
            self.feedback_max_chars,
            100,
            300_000,
        )?;
        usize_count(
            "improve.previous_spec_max_chars",
            self.previous_spec_max_chars,
            100,
            600_000,
        )?;
        usize_count(
            "improve.previous_review_max_chars",
            self.previous_review_max_chars,
            100,
            600_000,
        )?;
        usize_count(
            "improve.status_max_chars",
            self.status_max_chars,
            100,
            12_288,
        )?;
        usize_count(
            "improve.result_goal_max_chars",
            self.result_goal_max_chars,
            100,
            60_000,
        )?;
        usize_count(
            "improve.result_summary_max_chars",
            self.result_summary_max_chars,
            100,
            30_000,
        )?;
        usize_count("improve.result_files", self.result_files, 1, 300)?;
        usize_count("improve.result_tasks", self.result_tasks, 1, 300)?;
        usize_count(
            "improve.result_max_chars",
            self.result_max_chars,
            100,
            300_000,
        )
    }
}

impl CookieSettings {
    /// Checks the cookie jar size limits.
    ///
    /// # Errors
    ///
    /// Returns the first out-of-range setting.
    pub(crate) fn validate(&self) -> Result<(), String> {
        count(
            "cookies.max_jar_bytes",
            self.max_jar_bytes,
            1024,
            192 * 1024 * 1024,
        )?;
        usize_count(
            "cookies.max_header_bytes",
            self.max_header_bytes,
            256,
            0x0003_0000,
        )
    }
}

impl ImageFetchSettings {
    /// Checks the image fetch client and TTL limits.
    ///
    /// # Errors
    ///
    /// Returns the first out-of-range setting.
    pub(crate) fn validate(&self) -> Result<(), String> {
        usize_count(
            "image_fetch.max_pinned_clients",
            self.max_pinned_clients,
            1,
            30_000,
        )?;
        count(
            "image_fetch.pinned_client_ttl_secs",
            self.pinned_client_ttl_secs,
            1,
            259_200,
        )
    }
}

impl ScheduledSettings {
    /// Checks task limits, budgets, and retention bounds.
    ///
    /// # Errors
    ///
    /// Returns the first malformed or out-of-range setting.
    pub(crate) fn validate(&self) -> Result<(), String> {
        usize_count(
            "scheduled.max_tasks_per_chat",
            self.max_tasks_per_chat,
            1,
            300,
        )?;
        count(
            "scheduled.min_interval_minutes",
            u64::from(self.min_interval_minutes),
            1,
            4320,
        )?;
        usize_count(
            "scheduled.max_prompt_chars",
            self.max_prompt_chars,
            1,
            10 * 1024,
        )?;
        for (key, value) in [
            ("scheduled.task_spend_cap_usd", self.task_spend_cap_usd),
            ("scheduled.chat_spend_cap_usd", self.chat_spend_cap_usd),
        ] {
            if !value.is_finite() || !(0.0_f64..=1000.0_f64).contains(&value) {
                return Err(format!("{key} must be between 0 and 1000"));
            }
        }
        usize_count("scheduled.max_tool_rounds", self.max_tool_rounds, 1, 768)?;
        usize_count("scheduled.max_search_calls", self.max_search_calls, 0, 96)?;
        usize_count("scheduled.max_concurrency", self.max_concurrency, 1, 48)?;
        usize_count("scheduled.history_limit", self.history_limit, 1, 1500)?;
        count("scheduled.retention_days", self.retention_days, 1, 3650)
    }
}

impl CleanupSettings {
    /// Checks the cleanup retention window.
    ///
    /// # Errors
    ///
    /// Returns an error when `cleanup.max_age_secs` is out of range.
    pub(crate) fn validate(&self) -> Result<(), String> {
        count("cleanup.max_age_secs", self.max_age_secs, 60, 7_776_000)
    }
}

impl UsageSettings {
    /// Checks usage retention and per-token prices.
    ///
    /// # Errors
    ///
    /// Returns the first out-of-range retention or non-finite price.
    pub(crate) fn validate(&self) -> Result<(), String> {
        count("usage.retention_days", self.retention_days, 1, 3650)?;
        for (key, value) in [
            ("usage.input_price_per_m", self.input_price_per_m),
            (
                "usage.cached_input_price_per_m",
                self.cached_input_price_per_m,
            ),
            ("usage.output_price_per_m", self.output_price_per_m),
        ] {
            if !value.is_finite() || !(0.0_f64..=1000.0_f64).contains(&value) {
                return Err(format!("{key} must be between 0 and 1000"));
            }
        }
        Ok(())
    }
}

impl GithubSettings {
    /// Checks the GitHub repository and API limits.
    ///
    /// # Errors
    ///
    /// Returns the first malformed repository, endpoint, or out-of-range limit.
    pub(crate) fn validate(&self) -> Result<(), String> {
        let repo = self.repo.trim();
        let (owner, name) = repo.split_once('/').unwrap_or(("", ""));
        let valid_part = |part: &str| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        };
        if !valid_part(owner) || !valid_part(name) {
            return Err("github.repo must be owner/name".into());
        }
        drop(parse_http_endpoint(&self.api_base, "github.api_base")?);
        count("github.timeout_secs", self.timeout_secs, 1, 180)?;
        usize_count(
            "github.max_response_bytes",
            self.max_response_bytes,
            1024,
            12 * 1024 * 1024,
        )?;
        count("github.cache_ttl_secs", self.cache_ttl_secs, 1, 10_800)
    }
}

impl RetrySettings {
    /// Checks every retry plan.
    ///
    /// # Errors
    ///
    /// Returns the first plan with an out-of-range retry budget.
    pub(crate) fn validate(&self) -> Result<(), String> {
        self.llm.validate("retry.llm")?;
        self.read_url.validate("retry.read_url")?;
        self.search.validate("retry.search")?;
        self.download.validate("retry.download")?;
        self.download_fallback.validate("retry.download_fallback")?;
        self.delivery.validate("retry.delivery")?;
        self.telegram_file.validate("retry.telegram_file")?;
        self.selector.validate("retry.selector")?;
        self.voice_stt.validate("retry.voice_stt")?;
        for (prefix, policy) in [
            ("retry.selector", &self.selector),
            ("retry.voice_stt", &self.voice_stt),
        ] {
            if policy.attempts != 1 {
                return Err(format!("{prefix}.attempts must be 1"));
            }
            if !policy.retry_statuses.is_empty() {
                return Err(format!("{prefix}.retry_statuses must be empty"));
            }
            if policy.retry_transport {
                return Err(format!("{prefix}.retry_transport must be false"));
            }
        }
        Ok(())
    }
}

impl RetryPolicy {
    /// Checks one plan's attempt, backoff, and status budgets.
    ///
    /// # Errors
    ///
    /// Returns an error naming `prefix` for the first out-of-range field, a
    /// backoff inversion, or a status set the plan cannot use.
    pub(crate) fn validate(&self, prefix: &str) -> Result<(), String> {
        count(
            &format!("{prefix}.attempts"),
            u64::from(self.attempts),
            1,
            10,
        )?;
        count(
            &format!("{prefix}.base_backoff_ms"),
            self.base_backoff_ms,
            1,
            180_000,
        )?;
        count(
            &format!("{prefix}.max_backoff_ms"),
            self.max_backoff_ms,
            1,
            360_000,
        )?;
        if self.max_backoff_ms < self.base_backoff_ms {
            return Err(format!(
                "{prefix}.max_backoff_ms must be at least {prefix}.base_backoff_ms"
            ));
        }
        for status in &self.retry_statuses {
            count(
                &format!("{prefix}.retry_statuses"),
                u64::from(*status),
                100,
                599,
            )?;
        }
        if matches!(prefix, "retry.download" | "retry.download_fallback")
            && !self.retry_statuses.is_empty()
        {
            return Err(format!(
                "{prefix}.retry_statuses is not used: yt-dlp does not expose HTTP statuses"
            ));
        }
        if prefix == "retry.delivery" && self.retry_statuses.iter().any(|status| *status != 429) {
            return Err(format!(
                "{prefix}.retry_statuses only accepts 429: a 5xx reply may already have been delivered"
            ));
        }
        if let Some(window) = self.attempt_window_ms {
            count(&format!("{prefix}.attempt_window_ms"), window, 1, 360_000)?;
        }
        Ok(())
    }
}

impl RouterSettings {
    /// Checks the turn router endpoint and confidence bounds.
    ///
    /// # Errors
    ///
    /// Returns the first malformed endpoint or out-of-range setting.
    pub(crate) fn validate(&self) -> Result<(), String> {
        non_empty("router.jev_model", &self.jev_model)?;
        count("router.jev_timeout_ms", self.jev_timeout_ms, 50, 30_000)?;
        usize_count(
            "router.jev_max_response_bytes",
            self.jev_max_response_bytes,
            1024,
            3 * 1024 * 1024,
        )?;
        usize_count("router.jev_concurrency", self.jev_concurrency, 1, 192)?;
        if !self.jev_min_confidence.is_finite()
            || !(0.0_f64..=1.0_f64).contains(&self.jev_min_confidence)
        {
            return Err("router.jev_min_confidence must be between 0 and 1".into());
        }
        if self.mode == RouterMode::Jev {
            drop(parse_http_endpoint(&self.jev_url, "router.jev_url")?);
        }
        Ok(())
    }
}

impl ChatAuditSettings {
    /// Checks the audit schedule and digest bounds.
    ///
    /// # Errors
    ///
    /// Returns an error naming the offending key when a value is invalid.
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.enabled && self.chat_id == 0 {
            return Err("chat_audit.chat_id must be set when chat_audit.enabled = true".to_owned());
        }
        count("chat_audit.hour", u64::from(self.hour), 0, 23)?;
        count("chat_audit.lookback_hours", self.lookback_hours, 1, 2160)?;
        usize_count("chat_audit.min_incidents", self.min_incidents, 0, 3000)?;
        usize_count(
            "chat_audit.max_digest_chars",
            self.max_digest_chars,
            1000,
            600_000,
        )
    }
}

impl PythonSandboxSettings {
    /// Checks the socket path and the hard upper bounds of the sandbox client.
    ///
    /// # Errors
    ///
    /// Returns the first malformed or out-of-range setting.
    pub(crate) fn validate(&self) -> Result<(), String> {
        non_empty("python_sandbox.socket_path", &self.socket_path)?;
        count(
            "python_sandbox.request_timeout_secs",
            self.request_timeout_secs,
            2,
            180,
        )?;
        // The supervisor hard caps are 32 KiB code and 32 KiB combined output;
        // configuration may lower them but not widen the contract.
        usize_count(
            "python_sandbox.max_code_bytes",
            self.max_code_bytes,
            1024,
            32 * 1024,
        )?;
        usize_count(
            "python_sandbox.max_output_bytes",
            self.max_output_bytes,
            1024,
            32 * 1024,
        )?;
        count(
            "python_sandbox.user_cooldown_secs",
            self.user_cooldown_secs,
            0,
            10_800,
        )?;
        count(
            "python_sandbox.chat_cooldown_secs",
            self.chat_cooldown_secs,
            0,
            10_800,
        )?;
        usize_count(
            "python_sandbox.max_rate_entries",
            self.max_rate_entries,
            1,
            1_000_000,
        )
    }
}
