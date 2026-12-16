use crate::config_sections::TimeSettings;
use crate::*;
use std::io::ErrorKind;
use std::sync::OnceLock;
use tokio::fs::read_to_string;

/// Environment variable naming an explicit config file path.
const CONFIG_PATH_ENV: &str = "MAKSUT_CONFIG";
/// Config file read from the working directory when no override is set.
const DEFAULT_CONFIG_PATH: &str = "config.toml";

/// Everything tunable at deploy time.
///
/// Loaded once at startup (defaults, then `config.toml`, then the legacy
/// environment variables), validated, and read-only afterwards.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Config {
    /// Logging and in-process log ring.
    pub log: LogSettings,
    /// Display time zone for user-facing timestamps.
    pub time: TimeSettings,
    /// Filesystem and database locations.
    pub paths: PathSettings,
    /// Telegram client transport limits.
    pub telegram: TelegramSettings,
    /// Chat turn budgets and per-reply tool caps.
    pub chat: ChatSettings,
    /// The single repository the GitHub tools may reach.
    pub github: GithubSettings,
    /// Voice transcription limits.
    pub voice: VoiceSettings,
    /// Chat model endpoint and token limits.
    pub llm: LlmSettings,
    /// Turn routing model and confidence threshold.
    pub router: RouterSettings,
    /// Web search provider.
    pub search: SearchSettings,
    /// Research turn budgets.
    pub research: ResearchSettings,
    /// Reader fetch budgets and SSRF guards.
    pub read_url: ReadUrlSettings,
    /// Media download and upload limits.
    pub media: MediaSettings,
    /// Embedding and vector-memory endpoint.
    pub memory: MemorySettings,
    /// Media cache size and TTL.
    pub media_cache: MediaCacheSettings,
    /// Garage object-storage endpoint.
    pub garage: GarageSettings,
    /// Code inspection tool limits.
    pub code: CodeSettings,
    /// Self-improvement tool limits.
    pub improve: ImproveSettings,
    /// Cookie jar size limits.
    pub cookies: CookieSettings,
    /// Image fetch client and TTL limits.
    pub image_fetch: ImageFetchSettings,
    /// Daily chat audit schedule and bounds.
    pub chat_audit: ChatAuditSettings,
    /// Scheduled chat task limits and defaults.
    pub scheduled: ScheduledSettings,
    /// Cleanup retention.
    pub cleanup: CleanupSettings,
    /// Usage accounting retention and prices.
    pub usage: UsageSettings,
    /// Web settings listener and public URL.
    pub web: WebSettings,
    /// Per-plan retry budgets.
    pub retry: RetrySettings,
    /// Disposable Python sandbox client and quotas.
    pub python_sandbox: PythonSandboxSettings,
}

/// The configuration installed by startup, or defaults before installation.
static CONFIG: OnceLock<Config> = OnceLock::new();

/// The installed configuration. Startup installs the loaded file; anything
/// reading it before that (only unit tests) gets the documented defaults.
pub(crate) fn config() -> &'static Config {
    CONFIG.get_or_init(Config::default)
}

/// Installs the startup configuration; later reads see it through [`config()`].
///
/// # Errors
///
/// Returns an error when a configuration was already installed.
pub(crate) fn install(loaded: Config) -> Result<(), String> {
    if CONFIG.set(loaded).is_err() {
        return Err("configuration was installed twice".to_owned());
    }
    Ok(())
}

impl Config {
    /// Defaults, then the config file, then the legacy environment variables.
    ///
    /// # Errors
    ///
    /// Returns the first read, parse, environment, or validation failure.
    pub(crate) async fn load() -> Result<Self, String> {
        let explicit = explicit_config_path();
        Self::load_explicit(explicit.as_deref().map(Path::new)).await
    }

    /// Like [`Config::load`], with the config path supplied by the caller.
    ///
    /// # Errors
    ///
    /// Returns the first read, parse, environment, or validation failure; a
    /// missing explicit path is an error rather than a fall back to defaults.
    pub(crate) async fn load_explicit(explicit: Option<&Path>) -> Result<Self, String> {
        // A missing implicit file means "run on defaults"; a missing explicit
        // path is an operator error and must not degrade silently.
        let path = explicit.map_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH), Path::to_path_buf);
        let mut loaded = match read_to_string(&path).await {
            Ok(text) => {
                Self::parse(&text).map_err(|reason| format!("{}: {reason}", path.display()))?
            }
            Err(error) if error.kind() == ErrorKind::NotFound && explicit.is_none() => {
                Self::default()
            }
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        loaded.apply_env()?;
        loaded.validate()?;
        Ok(loaded)
    }

    /// Parses candidate TOML the way startup would, without installing it, so a
    /// candidate that fails validation never replaces the file.
    ///
    /// # Errors
    ///
    /// Returns any parse, environment, or validation failure of the candidate.
    pub(crate) fn preview(text: &str) -> Result<Self, String> {
        let mut loaded = Self::parse(text)?;
        loaded.apply_env()?;
        loaded.validate()?;
        Ok(loaded)
    }

    /// Parses TOML into a configuration without applying the environment.
    ///
    /// # Errors
    ///
    /// Returns an error naming the TOML syntax problem.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        toml::from_str::<Self>(text).map_err(|error| format!("invalid TOML: {error}"))
    }

    /// Per-file byte cap after resolving `media.max_bytes`.
    ///
    /// A positive value is
    /// clamped by `telegram.file_limit_bytes` because anything larger cannot be
    /// uploaded, while `-1` and `0` leave only that Bot API bound.
    pub(crate) fn max_media_bytes(&self) -> u64 {
        match u64::try_from(self.media.max_bytes) {
            Ok(configured) if configured > 0 => configured.min(self.telegram.file_limit_bytes),
            _ => self.telegram.file_limit_bytes,
        }
    }

    /// Video duration ceiling in seconds; `-1` and `0` disable the limit.
    pub(crate) fn max_video_duration_secs(&self) -> Option<u64> {
        u64::try_from(self.media.max_video_duration_secs)
            .ok()
            .filter(|seconds| *seconds > 0)
    }

    /// Applies the legacy environment overrides on top of the loaded file.
    ///
    /// # Errors
    ///
    /// Returns an error when a parsed override is not a valid value.
    pub(crate) fn apply_env(&mut self) -> Result<(), String> {
        self.apply_paths_env();
        self.apply_models_env()?;
        self.apply_search_env()?;
        self.apply_media_env()?;
        self.apply_garage_env();
        Ok(())
    }

    /// Applies the path and cookie-file overrides.
    fn apply_paths_env(&mut self) {
        if let Some(value) = env_value("DATABASE_URL") {
            self.paths.database_url = value;
        }
        if let Some(value) = env_value("DOWNLOAD_DIR") {
            self.paths.download_dir = value;
        }
        if let Some(value) = env_value("YTDLP_BIN") {
            self.paths.ytdlp_bin = value;
        }
        if let Some(value) = env_value("PYTHON_BIN") {
            self.paths.python_bin = value;
        }
        if let Some(value) = env_value("TWITTER_HELPER") {
            self.paths.twitter_helper = value;
        }
        if let Some(value) = env_value("CODE_DIR") {
            self.paths.code_dir = value;
        }
        if let Some(value) = env_value("SELF_IMPROVE_DIR") {
            self.paths.self_improve_dir = value;
        }
        if let Some(value) = env_value("COOKIES_FILE") {
            self.paths.cookies_file = Some(value);
        }
        if let Some(value) = env_value("RUTRACKER_COOKIES_FILE") {
            self.paths.rutracker_cookies_file = Some(value);
        }
        if let Some(value) = env_value("COOKIE_REFRESH_URL") {
            self.paths.cookie_refresh_url = Some(value);
        }
        if let Some(value) = env_value("STICKER_SETS_FILE") {
            self.paths.sticker_sets_file = value;
        }
        if let Some(value) = env_value("STICKER_DESCRIPTIONS_FILE") {
            self.paths.sticker_descriptions_file = value;
        }
    }

    /// Applies the model, voice, and memory endpoint overrides.
    ///
    /// # Errors
    ///
    /// Returns an error when `EMBEDDING_DIM` is not a non-negative integer.
    fn apply_models_env(&mut self) -> Result<(), String> {
        if let Some(value) = env_value("LLM_BASE_URL") {
            self.llm.base_url = value;
        }
        if let Some(value) = env_value("LLM_MODEL") {
            self.llm.model = value;
        }
        if let Some(value) = env_value("LLM_REASONING_EFFORT") {
            self.llm.reasoning_effort = Some(value);
        }
        if let Some(value) = env_value("LLM_SEARCH_URL") {
            self.search.url = Some(value);
        }
        if let Some(value) = env_value("VOICE_BASE_URL") {
            self.voice.base_url = value;
        }
        if let Some(value) = env_value("VOICE_MODEL") {
            self.voice.model = value;
        }
        if let Some(value) = env_value("QDRANT_URL") {
            self.memory.qdrant_url = value;
        }
        if let Some(value) = env_value("EMBEDDING_URL") {
            self.memory.embedding_url = value;
        }
        if let Some(value) = env_value("EMBEDDING_MODEL") {
            self.memory.embedding_model = value;
        }
        if let Some(value) = env_value("EMBEDDING_DIM") {
            self.memory.embedding_dim = value.parse().map_err(|error| {
                format!("EMBEDDING_DIM must be a non-negative integer: {error}")
            })?;
        }
        Ok(())
    }

    /// Applies the search provider override.
    ///
    /// # Errors
    ///
    /// Returns an error when `SEARCH_PROVIDER` names no known provider.
    fn apply_search_env(&mut self) -> Result<(), String> {
        if let Some(value) = env_value("SEARCH_PROVIDER") {
            self.search.provider = SearchProvider::from_name(&value).ok_or_else(|| {
                format!(
                    "SEARCH_PROVIDER must be one of {}",
                    SearchProvider::names().join(", ")
                )
            })?;
        }
        Ok(())
    }

    /// Applies the media size override.
    ///
    /// # Errors
    ///
    /// Returns an error when `MAX_MEDIA_BYTES` is not an integer.
    fn apply_media_env(&mut self) -> Result<(), String> {
        if let Some(value) = env_value("MAX_MEDIA_BYTES") {
            self.media.max_bytes = value.parse().map_err(|error| {
                format!("MAX_MEDIA_BYTES must be an integer byte count, -1 or 0: {error}")
            })?;
        }
        Ok(())
    }

    /// Applies the Garage endpoint overrides.
    fn apply_garage_env(&mut self) {
        if let Some(value) = env_value("GARAGE_ENDPOINT") {
            self.garage.endpoint = value;
        }
        if let Some(value) = env_value("GARAGE_BUCKET") {
            self.garage.bucket = value;
        }
        if let Some(value) = env_value("GARAGE_REGION") {
            self.garage.region = value;
        }
        if let Some(value) = env_value("GARAGE_DESCRIBE_MODEL") {
            self.garage.describe_model = value;
        }
    }
}

/// Reads an environment variable, treating an empty or blank value as unset.
fn env_value(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.trim().is_empty())
}

/// The config file named by `MAKSUT_CONFIG`, when set and non-blank.
pub(crate) fn explicit_config_path() -> Option<String> {
    env::var(CONFIG_PATH_ENV)
        .ok()
        .map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty())
}

/// The file startup reads and the web settings page rewrites: `MAKSUT_CONFIG`
/// when set, otherwise `config.toml` in the process working directory.
pub(crate) fn config_path() -> PathBuf {
    explicit_config_path()
        .as_deref()
        .map_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH), PathBuf::from)
}

/// Parses an operator-supplied http(s) endpoint `name` for the config field.
///
/// # Errors
///
/// Returns an error when `raw` is not a URL, or when it carries credentials,
/// a query, a fragment, a non-http(s) scheme, or no host.
pub(crate) fn parse_http_endpoint(raw: &str, name: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|error| format!("{name} must be a valid URL: {error}"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(format!(
            "{name} must be an http(s) URL without credentials, query, or fragment"
        ));
    }
    Ok(url)
}
