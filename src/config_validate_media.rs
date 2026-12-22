use crate::config_validate::{count, non_empty, signed, usize_count};
use crate::{
    GarageSettings, MediaCacheSettings, MediaSettings, MemorySettings, ReadUrlSettings,
    ResearchSettings, parse_http_endpoint,
};

impl ResearchSettings {
    /// Checks research limits for ordering and bounds.
    ///
    /// # Errors
    ///
    /// Returns the first field that is out of range or inconsistently ordered.
    pub(crate) fn validate(&self) -> Result<(), String> {
        count("research.cooldown_secs", self.cooldown_secs, 0, 10_800)?;
        usize_count("research.min_queries", self.min_queries, 1, 30)?;
        usize_count("research.max_queries", self.max_queries, 1, 30)?;
        if self.max_queries < self.min_queries {
            return Err("research.max_queries must be at least research.min_queries".into());
        }
        usize_count("research.results_per_query", self.results_per_query, 1, 60)?;
        usize_count("research.max_sources", self.max_sources, 1, 150)?;
        usize_count("research.title_chars", self.title_chars, 10, 3000)?;
        usize_count("research.snippet_chars", self.snippet_chars, 10, 15_000)?;
        usize_count("research.dossier_chars", self.dossier_chars, 100, 300_000)?;
        count("research.timeout_secs", self.timeout_secs, 1, 900)?;
        usize_count("research.query_min_chars", self.query_min_chars, 1, 300)?;
        usize_count("research.query_max_chars", self.query_max_chars, 1, 3000)?;
        if self.query_max_chars < self.query_min_chars {
            return Err(
                "research.query_max_chars must be at least research.query_min_chars".into(),
            );
        }
        usize_count(
            "research.question_max_chars",
            self.question_max_chars,
            10,
            12_000,
        )?;
        usize_count("research.url_max_chars", self.url_max_chars, 32, 24_576)?;
        usize_count("research.max_tracked", self.max_tracked, 1, 12_288)?;
        count(
            "research.tracked_ttl_secs",
            self.tracked_ttl_secs,
            1,
            259_200,
        )?;
        usize_count("research.torrent_hits", self.torrent_hits, 1, 60)?;
        usize_count(
            "research.torrent_max_bytes",
            self.torrent_max_bytes,
            1024,
            12 * 1024 * 1024,
        )?;
        usize_count("research.max_attachments", self.max_attachments, 0, 30)?;
        count(
            "research.attachment_max_bytes",
            self.attachment_max_bytes,
            1024,
            50_000_000,
        )
    }
}

impl ReadUrlSettings {
    /// Checks `read_url` limits for ordering and bounds.
    ///
    /// # Errors
    ///
    /// Returns the first field that is out of range or inconsistently ordered.
    pub(crate) fn validate(&self) -> Result<(), String> {
        usize_count("read_url.max_bytes", self.max_bytes, 1024, 48 * 1024 * 1024)?;
        usize_count("read_url.max_chars", self.max_chars, 100, 1_500_000)?;
        usize_count("read_url.title_chars", self.title_chars, 10, 6000)?;
        count("read_url.timeout_secs", self.timeout_secs, 1, 360)?;
        count(
            "read_url.total_timeout_secs",
            self.total_timeout_secs,
            1,
            900,
        )?;
        if self.total_timeout_secs < self.timeout_secs {
            return Err(
                "read_url.total_timeout_secs must be at least read_url.timeout_secs".into(),
            );
        }
        // AGENTS.md bounds the manual redirect chain at five hops; configuration
        // may lower it but not widen it.
        usize_count("read_url.max_redirects", self.max_redirects, 1, 5)?;
        count("read_url.cache_ttl_secs", self.cache_ttl_secs, 1, 259_200)?;
        usize_count("read_url.cache_entries", self.cache_entries, 1, 3072)?;
        usize_count(
            "read_url.cache_chars",
            self.cache_chars,
            1024,
            3 * 1024 * 1024,
        )?;
        usize_count(
            "read_url.max_discovered_links",
            self.max_discovered_links,
            1,
            3072,
        )?;
        usize_count("read_url.max_link_chars", self.max_link_chars, 32, 24_576)?;
        usize_count(
            "read_url.footer_budget_chars",
            self.footer_budget_chars,
            0,
            300_000,
        )?;
        usize_count(
            "read_url.max_html_elements",
            self.max_html_elements,
            100,
            600_000,
        )?;
        usize_count("read_url.max_html_depth", self.max_html_depth, 8, 512)
    }
}

impl MediaSettings {
    /// Checks media limits and the special signed `-1`/`0` values.
    ///
    /// # Errors
    ///
    /// Returns the first field that is out of range or an invalid sentinel.
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.max_bytes < -1 || (self.max_bytes > 0 && self.max_bytes < 1024) {
            return Err(
                "media.max_bytes must be -1 (no limit), 0 (disabled) or at least 1024 bytes".into(),
            );
        }
        if self.max_bytes > 2 * 1024 * 1024 * 1024 {
            return Err("media.max_bytes must not exceed 2147483648 bytes".into());
        }
        usize_count("media.max_files", self.max_files, 1, 150)?;
        usize_count("media.max_tiktok_photos", self.max_tiktok_photos, 1, 105)?;
        usize_count(
            "media.user_download_limit",
            self.user_download_limit,
            1,
            192,
        )?;
        usize_count(
            "media.concurrent_downloads",
            self.concurrent_downloads,
            1,
            48,
        )?;
        count(
            "media.download_timeout_secs",
            self.download_timeout_secs,
            1,
            10_800,
        )?;
        if self.max_video_duration_secs < -1 || self.max_video_duration_secs > 86_400 {
            return Err(
                "media.max_video_duration_secs must be -1 (no limit), 0 (disabled) or 1..86400"
                    .into(),
            );
        }
        count(
            "media.youtube_probe_timeout_secs",
            self.youtube_probe_timeout_secs,
            1,
            1800,
        )?;
        count(
            "media.max_metadata_bytes",
            self.max_metadata_bytes,
            1024,
            192 * 1024 * 1024,
        )?;
        count(
            "media.mp4_mux_headroom",
            self.mp4_mux_headroom,
            0,
            3 * 1024 * 1024,
        )?;
        count(
            "media.max_twitter_json_bytes",
            self.max_twitter_json_bytes,
            1024,
            3 * 1024 * 1024,
        )?;
        count(
            "media.max_video_dimension",
            u64::from(self.max_video_dimension),
            16,
            7680,
        )?;
        count(
            "media.max_video_pixels",
            u64::from(self.max_video_pixels),
            1,
            33_177_600,
        )?;
        count(
            "media.cookie_refresh_timeout_secs",
            self.cookie_refresh_timeout_secs,
            1,
            1800,
        )
    }
}

impl GarageSettings {
    /// Checks the endpoint, bucket, region and size limits.
    ///
    /// # Errors
    ///
    /// Returns the first field that is malformed or out of range.
    pub(crate) fn validate(&self) -> Result<(), String> {
        if !self.endpoint.trim().is_empty() {
            drop(parse_http_endpoint(&self.endpoint, "garage.endpoint")?);
        }
        // The bucket becomes the first path segment of every signed request.
        if self.bucket.is_empty()
            || self.bucket.len() > 63
            || !self.bucket.chars().all(|ch| {
                ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '-' | '.' | '_')
            })
        {
            return Err("garage.bucket must be 1-63 characters of [a-z0-9._-]".into());
        }
        if self.region.is_empty()
            || self.region.len() > 64
            || !self.region.chars().all(|ch| ch.is_ascii_graphic())
            || self.region.contains('/')
        {
            return Err("garage.region must be 1-64 printable ASCII characters without '/'".into());
        }
        count("garage.max_bytes", self.max_bytes, 1024, 20 * 1024 * 1024)?;
        count("garage.max_video_secs", self.max_video_secs, 1, 10_800)?;
        usize_count("garage.concurrency", self.concurrency, 1, 48)?;
        count("garage.timeout_secs", self.timeout_secs, 1, 900)?;
        usize_count(
            "garage.describe_max_chars",
            self.describe_max_chars,
            40,
            12_000,
        )?;
        usize_count(
            "garage.transcribe_max_chars",
            self.transcribe_max_chars,
            40,
            12_000,
        )
    }
}

impl MemorySettings {
    /// Checks memory retention, compaction, embedding and search limits.
    ///
    /// # Errors
    ///
    /// Returns the first field that is out of range or inconsistent.
    pub(crate) fn validate(&self) -> Result<(), String> {
        self.validate_messages()?;
        self.validate_embeddings()?;
        self.validate_search()
    }

    /// Checks the message-retention and compaction limits.
    ///
    /// # Errors
    ///
    /// Returns the first field that is out of range or inconsistently ordered.
    fn validate_messages(&self) -> Result<(), String> {
        signed("memory.ignore_secs", self.ignore_secs, 1, 7_776_000)?;
        usize_count(
            "memory.summary_max_chars",
            self.summary_max_chars,
            100,
            60_000,
        )?;
        usize_count("memory.recent_messages", self.recent_messages, 1, 3000)?;
        usize_count(
            "memory.recent_max_chars",
            self.recent_max_chars,
            100,
            3_000_000,
        )?;
        usize_count("memory.keep_newest", self.keep_newest, 1, 3000)?;
        usize_count("memory.keep_fresh", self.keep_fresh, 1, 15_000)?;
        if self.keep_fresh < self.keep_newest {
            return Err("memory.keep_fresh must be at least memory.keep_newest".into());
        }
        signed(
            "memory.compact_after_secs",
            self.compact_after_secs,
            60,
            7_776_000,
        )?;
        usize_count(
            "memory.compact_batch_messages",
            self.compact_batch_messages,
            1,
            30_000,
        )?;
        usize_count(
            "memory.compact_batch_chars",
            self.compact_batch_chars,
            100,
            3_000_000,
        )?;
        usize_count(
            "memory.compact_message_chars",
            self.compact_message_chars,
            10,
            300_000,
        )?;
        usize_count("memory.compact_passes", self.compact_passes, 1, 30)?;
        count(
            "memory.compact_interval_secs",
            self.compact_interval_secs,
            1,
            259_200,
        )?;
        signed("memory.load_limit", self.load_limit, 1, 300_000)
    }

    /// Checks the embedding endpoint and batch limits.
    ///
    /// # Errors
    ///
    /// Returns the first field that is malformed or out of range.
    fn validate_embeddings(&self) -> Result<(), String> {
        if !self.embedding_url.trim().is_empty() {
            drop(parse_http_endpoint(
                &self.embedding_url,
                "memory.embedding_url",
            )?);
        }
        if self.embedding_model.chars().count() > 100 {
            return Err("memory.embedding_model must be at most 100 characters".into());
        }
        usize_count("memory.embedding_dim", self.embedding_dim, 0, 8192)?;
        usize_count("memory.embedding_batch", self.embedding_batch, 1, 384)?;
        usize_count(
            "memory.embedding_max_chars",
            self.embedding_max_chars,
            50,
            12_000,
        )?;
        usize_count(
            "memory.embedding_max_response_bytes",
            self.embedding_max_response_bytes,
            64 * 1024,
            96 * 1024 * 1024,
        )?;
        usize_count("memory.embedding_passes", self.embedding_passes, 1, 60)?;
        count(
            "memory.embedding_interval_secs",
            self.embedding_interval_secs,
            10,
            259_200,
        )
    }

    /// Checks the search and Qdrant limits.
    ///
    /// # Errors
    ///
    /// Returns the first field that is malformed or out of range.
    fn validate_search(&self) -> Result<(), String> {
        signed("memory.search_scan_rows", self.search_scan_rows, 1, 60_000)?;
        usize_count("memory.search_limit", self.search_limit, 1, 60)?;
        if !self.search_min_score.is_finite() || !(0.0..=1.0).contains(&self.search_min_score) {
            return Err("memory.search_min_score must be between 0.0 and 1.0".into());
        }
        usize_count(
            "memory.search_chunk_chars",
            self.search_chunk_chars,
            50,
            6000,
        )?;
        usize_count(
            "memory.search_max_chars",
            self.search_max_chars,
            200,
            60_000,
        )?;
        usize_count(
            "memory.search_recent_messages",
            self.search_recent_messages,
            0,
            150,
        )?;
        if !self.qdrant_url.trim().is_empty() {
            drop(parse_http_endpoint(&self.qdrant_url, "memory.qdrant_url")?);
        }
        if self.qdrant_collection.trim().is_empty()
            || self.qdrant_collection.chars().count() > 128
            || !self
                .qdrant_collection
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
        {
            return Err(
                "memory.qdrant_collection must be 1..=128 characters of [A-Za-z0-9_-]".into(),
            );
        }
        count(
            "memory.qdrant_timeout_secs",
            self.qdrant_timeout_secs,
            1,
            180,
        )?;
        usize_count(
            "memory.qdrant_max_response_bytes",
            self.qdrant_max_response_bytes,
            64 * 1024,
            48 * 1024 * 1024,
        )?;
        usize_count("memory.self_fact_limit", self.self_fact_limit, 1, 150)?;
        if !self.selector_collection.is_empty()
            && (self.selector_collection.chars().count() > 128
                || !self
                    .selector_collection
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'))
        {
            return Err(
                "memory.selector_collection must be empty or 1..=128 characters of [A-Za-z0-9_-]"
                    .into(),
            );
        }
        if self.selector_collection.is_empty() {
            let derived = format!(
                "{}_chat_selector_v1_{}",
                self.qdrant_collection, self.embedding_dim
            );
            if derived.chars().count() > 128 {
                return Err("memory.selector_collection derived name is too long".into());
            }
        }
        non_empty("memory.selector_model", &self.selector_model)?;
        if self.selector_model.chars().count() > 100 {
            return Err("memory.selector_model must be at most 100 characters".into());
        }
        usize_count(
            "memory.chat_search_window_rows",
            self.chat_search_window_rows,
            1,
            5000,
        )?;
        usize_count(
            "memory.chat_search_window_bytes",
            self.chat_search_window_bytes,
            1,
            0x0010_0000,
        )
    }
}

impl MediaCacheSettings {
    /// Checks the media-cache TTL and publication limits.
    ///
    /// # Errors
    ///
    /// Returns the first field that is out of range.
    pub(crate) fn validate(&self) -> Result<(), String> {
        signed("media_cache.ttl_seconds", self.ttl_seconds, 1, 7_776_000)?;
        signed(
            "media_cache.max_publications",
            self.max_publications,
            1,
            30_000,
        )?;
        usize_count(
            "media_cache.max_description_utf16",
            self.max_description_utf16,
            16,
            12_288,
        )?;
        usize_count(
            "media_cache.max_file_id_bytes",
            self.max_file_id_bytes,
            16,
            12_288,
        )
    }
}
