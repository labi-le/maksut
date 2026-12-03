use crate::*;
use std::io::ErrorKind;
use std::sync::OnceLock;
use tokio::fs::read_to_string;

const CONFIG_PATH_ENV: &str = "MAKSUT_CONFIG";
const DEFAULT_CONFIG_PATH: &str = "config.toml";

/// Everything tunable at deploy time: limits, deadlines, retries, model and
/// paths. Loaded once at startup (defaults, then `config.toml`, then the legacy
/// environment variables), validated, and read-only afterwards.
#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) log: LogSettings,
    pub(crate) paths: PathSettings,
    pub(crate) telegram: TelegramSettings,
    pub(crate) chat: ChatSettings,
    pub(crate) github: GithubSettings,
    pub(crate) voice: VoiceSettings,
    pub(crate) llm: LlmSettings,
    pub(crate) router: RouterSettings,
    pub(crate) search: SearchSettings,
    pub(crate) research: ResearchSettings,
    pub(crate) read_url: ReadUrlSettings,
    pub(crate) media: MediaSettings,
    pub(crate) memory: MemorySettings,
    pub(crate) media_cache: MediaCacheSettings,
    pub(crate) garage: GarageSettings,
    pub(crate) code: CodeSettings,
    pub(crate) improve: ImproveSettings,
    pub(crate) cookies: CookieSettings,
    pub(crate) image_fetch: ImageFetchSettings,
    pub(crate) cleanup: CleanupSettings,
    pub(crate) usage: UsageSettings,
    pub(crate) web: WebSettings,
    pub(crate) retry: RetrySettings,
}

static CONFIG: OnceLock<Config> = OnceLock::new();

/// The installed configuration. Startup installs the loaded file; anything
/// reading it before that (only unit tests) gets the documented defaults.
pub(crate) fn config() -> &'static Config {
    CONFIG.get_or_init(Config::default)
}

pub(crate) fn install(loaded: Config) -> Result<(), String> {
    if CONFIG.set(loaded).is_err() {
        return Err("configuration was installed twice".to_owned());
    }
    Ok(())
}

impl Config {
    /// Defaults, then the config file, then the legacy environment variables.
    pub(crate) async fn load() -> Result<Self, String> {
        let explicit = explicit_config_path();
        Self::load_explicit(explicit.as_deref().map(Path::new)).await
    }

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
    pub(crate) fn preview(text: &str) -> Result<Self, String> {
        let mut loaded = Self::parse(text)?;
        loaded.apply_env()?;
        loaded.validate()?;
        Ok(loaded)
    }

    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        toml::from_str::<Self>(text).map_err(|error| format!("invalid TOML: {error}"))
    }

    /// Per-file byte cap after resolving `media.max_bytes`: a positive value is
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

    pub(crate) fn apply_env(&mut self) -> Result<(), String> {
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
        if let Some(value) = env_value("SEARCH_PROVIDER") {
            self.search.provider = SearchProvider::from_name(&value).ok_or_else(|| {
                format!(
                    "SEARCH_PROVIDER must be one of {}",
                    SearchProvider::names().join(", ")
                )
            })?;
        }
        if let Some(value) = env_value("MAX_MEDIA_BYTES") {
            self.media.max_bytes = value.parse().map_err(|error| {
                format!("MAX_MEDIA_BYTES must be an integer byte count, -1 or 0: {error}")
            })?;
        }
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
        Ok(())
    }
}

fn env_value(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.trim().is_empty())
}

pub(crate) fn explicit_config_path() -> Option<String> {
    env::var(CONFIG_PATH_ENV)
        .ok()
        .map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty())
}

/// The file startup reads and the Mini App rewrites: `MAKSUT_CONFIG` when set,
/// otherwise `config.toml` in the process working directory.
pub(crate) fn config_path() -> PathBuf {
    explicit_config_path()
        .as_deref()
        .map_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH), PathBuf::from)
}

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
