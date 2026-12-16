use crate::*;
use std::collections::HashSet;
use tokio::fs;
use tokio::sync::Mutex;
use tokio::task::{JoinError, spawn_blocking};

/// Runtime configuration shared by every handler.
#[derive(Clone)]
pub(crate) struct Settings {
    /// Telegram id allowed to use owner-only commands.
    pub owner_id: UserId,
    /// Bot username used for addressing detection.
    pub bot_username: String,
    /// Telegram client used by background tasks and manual scheduled runs.
    pub bot: Option<Bot>,
    /// Shared SQLite pool.
    pub database: SqlitePool,
    /// Directory for downloaded media.
    pub download_dir: PathBuf,
    /// `yt-dlp` executable.
    pub ytdlp_bin: PathBuf,
    /// Python interpreter for helper scripts.
    pub python_bin: PathBuf,
    /// Twitter download helper executable.
    pub twitter_helper: PathBuf,
    /// Netscape cookie jar for media downloads.
    pub cookies_file: Option<PathBuf>,
    /// Endpoint that refreshes the cookie jar.
    pub cookie_refresh_url: Option<Url>,
    /// Chat model client, absent when no API key is configured.
    pub chat: Option<ChatConfig>,
    /// Base URL for voice transcription.
    pub voice_base_url: Url,
    /// S3-compatible object store, absent when unconfigured.
    pub garage: Option<Arc<garage::GarageClient>>,
    /// Per-chat reply router.
    pub router: Router,
    /// Per-chat write locks.
    pub chat_locks: Arc<Mutex<HashMap<i64, Arc<RwLock<()>>>>>,
    /// Scheduled tasks currently executing in this process.
    pub scheduled_in_flight: Arc<Mutex<HashSet<i64>>>,
    /// Per-chat locks serializing scheduled runs and their spend accounting.
    pub scheduled_chat_locks: Arc<Mutex<HashMap<i64, Arc<Mutex<()>>>>>,
    /// Self-improvement queue root.
    pub self_improve_dir: PathBuf,
    /// Sticker reply catalog.
    pub sticker_replies: StickerReplies,
    /// Sticker metadata cache.
    pub sticker_catalog: Arc<RwLock<StickerCatalog>>,
    /// Largest media file the bot will accept.
    pub max_media_bytes: u64,
    /// Global download concurrency limiter.
    pub downloads: Arc<Semaphore>,
    /// Per-user download rate limits.
    pub user_rate_limits: Arc<RwLock<HashMap<UserId, Arc<Semaphore>>>>,
}

impl Settings {
    /// Loads and installs the configuration before anything else reads it.
    ///
    /// # Errors
    ///
    /// Returns a message when the configuration, logging, or required environment is invalid.
    pub(crate) async fn load() -> Result<Self, String> {
        let loaded = Config::load().await?;
        install(loaded)?;
        logging::init()?;
        Self::from_config().await
    }

    /// Builds the runtime settings from the installed configuration.
    ///
    /// # Errors
    ///
    /// Returns a message when a required environment variable, endpoint, or filesystem check fails.
    async fn from_config() -> Result<Self, String> {
        let cfg = config();
        let owner_id = env::var("OWNER_ID")
            .map_err(|error| format!("OWNER_ID is required: {error}"))?
            .parse::<u64>()
            .map_err(|error| format!("OWNER_ID must be a Telegram user ID: {error}"))?;
        let database = open_database(&cfg.paths.database_url)
            .await
            .map_err(|error| format!("Unable to open the SQLite database: {error}"))?;
        let download_dir = PathBuf::from(&cfg.paths.download_dir);
        fs::create_dir_all(&download_dir)
            .await
            .map_err(|error| format!("Unable to create DOWNLOAD_DIR: {error}"))?;
        let cookies_file = cfg.paths.cookies_file.as_deref().map(PathBuf::from);
        if let Some(path) = &cookies_file {
            check_cookies(path).await?;
        }
        let _warm_result: Result<(), JoinError> = spawn_blocking(chat_urls::warm_repo_files).await;
        let chat = match env::var("LLM_API_KEY") {
            Ok(key) if !key.trim().is_empty() => {
                let base = parse_http_endpoint(&cfg.llm.base_url, "llm.base_url")?;
                let tavily_key = env::var("TAVILY_API_KEY")
                    .ok()
                    .filter(|value| !value.trim().is_empty());
                let search = cfg
                    .search
                    .url
                    .clone()
                    .unwrap_or_else(|| search_default(cfg.search.provider).to_owned());
                let search_url = parse_http_endpoint(&search, "search.url")?;
                Some(
                    ChatConfig::new(
                        base,
                        key,
                        cfg.llm.model.clone(),
                        search_url,
                        cfg.search.provider,
                        tavily_key,
                    )
                    .with_reasoning_classifier(&cfg.llm),
                )
            }
            _ => None,
        };
        let router = Router::from_config(&cfg.router)?;
        let voice_base_url = parse_http_endpoint(&cfg.voice.base_url, "voice.base_url")?;
        let cookie_refresh_url = cfg
            .paths
            .cookie_refresh_url
            .as_deref()
            .map(|value| parse_http_endpoint(value, "cookie_refresh_url"))
            .transpose()?;
        let database_file = cfg
            .paths
            .database_url
            .split('?')
            .next()
            .unwrap_or("")
            .trim_end_matches('/');
        let database_filename = Path::new(database_file).file_name();
        let settings = Self {
            owner_id: UserId(owner_id),
            bot_username: String::new(),
            bot: None,
            database,
            download_dir,
            ytdlp_bin: PathBuf::from(&cfg.paths.ytdlp_bin),
            python_bin: PathBuf::from(&cfg.paths.python_bin),
            twitter_helper: PathBuf::from(&cfg.paths.twitter_helper),
            cookies_file,
            cookie_refresh_url,
            chat,
            voice_base_url,
            garage: garage::GarageClient::from_config().map(Arc::new),
            router,
            chat_locks: Arc::new(Mutex::new(HashMap::new())),
            scheduled_in_flight: Arc::new(Mutex::new(HashSet::new())),
            scheduled_chat_locks: Arc::new(Mutex::new(HashMap::new())),
            self_improve_dir: PathBuf::from(&cfg.paths.self_improve_dir),
            sticker_replies: StickerReplies::default(),
            sticker_catalog: Arc::new(RwLock::new(StickerCatalog::default())),
            max_media_bytes: cfg.max_media_bytes(),
            downloads: Arc::new(Semaphore::new(cfg.media.concurrent_downloads)),
            user_rate_limits: Arc::new(RwLock::new(HashMap::new())),
        };
        tracing::info!(
            database_file = ?database_filename,
            download_dir = %settings.download_dir.display(),
            chat_enabled = settings.chat.is_some(),
            garage = settings.garage.is_some(),
            cookies = settings.cookies_file.is_some(),
            cookie_refresh = settings.cookie_refresh_url.is_some(),
            "settings loaded"
        );
        Ok(settings)
    }

    /// Returns the write lock for `key`, evicting idle entries under pressure.
    pub(crate) async fn chat_lock(&self, key: i64) -> Arc<RwLock<()>> {
        let limit = config().chat.max_chat_locks;
        let mut locks = self.chat_locks.lock().await;
        if locks.len() >= limit && !locks.contains_key(&key) {
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
            if locks.len() >= limit {
                let idle = locks
                    .iter()
                    .find(|(_, lock)| Arc::strong_count(lock) == 1)
                    .map(|(idle_key, _)| *idle_key);
                if let Some(idle_id) = idle {
                    let _evicted_lock: Option<Arc<RwLock<()>>> = locks.remove(&idle_id);
                }
            }
        }
        Arc::clone(locks.entry(key).or_default())
    }

    /// Returns the mutex that serializes scheduled runs in one chat.
    pub(crate) async fn scheduled_chat_lock(&self, chat_id: i64) -> Arc<Mutex<()>> {
        let limit = config().chat.max_chat_locks;
        let mut locks = self.scheduled_chat_locks.lock().await;
        if locks.len() >= limit && !locks.contains_key(&chat_id) {
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
            if locks.len() >= limit {
                let idle = locks
                    .iter()
                    .find(|(_, lock)| Arc::strong_count(lock) == 1)
                    .map(|(idle_key, _)| *idle_key);
                if let Some(idle_id) = idle {
                    let _evicted_lock: Option<Arc<Mutex<()>>> = locks.remove(&idle_id);
                }
            }
        }
        Arc::clone(locks.entry(chat_id).or_default())
    }

    /// Returns the write lock that serializes one user's turn in a chat.
    pub(crate) async fn user_turn_lock(&self, chat_id: ChatId, user_id: UserId) -> Arc<RwLock<()>> {
        let key = chat_id.0 ^ ((i64::from_le_bytes(user_id.0.to_le_bytes())).rotate_left(32) | 1);
        self.chat_lock(key).await
    }

    /// Returns the download semaphore that rate-limits one user.
    pub(crate) async fn user_rate_limit(&self, user_id: UserId) -> Arc<Semaphore> {
        let limit = config().chat.max_user_rate_limits;
        let permits = config().media.user_download_limit;
        let mut limits = self.user_rate_limits.write().await;
        if limits.len() >= limit && !limits.contains_key(&user_id) {
            limits.retain(|_, semaphore| {
                semaphore.available_permits() < permits || Arc::strong_count(semaphore) > 1
            });
            if limits.len() >= limit {
                let idle = limits
                    .iter()
                    .find(|(_, semaphore)| Arc::strong_count(semaphore) == 1)
                    .map(|(idle_user, _)| *idle_user);
                if let Some(idle_user_id) = idle {
                    let _evicted_limit: Option<Arc<Semaphore>> = limits.remove(&idle_user_id);
                }
            }
        }
        Arc::clone(
            limits
                .entry(user_id)
                .or_insert_with(|| Arc::new(Semaphore::new(permits))),
        )
    }
}

/// Chooses the built-in search endpoint for `provider`.
const fn search_default(provider: SearchProvider) -> &'static str {
    match provider {
        SearchProvider::Auto | SearchProvider::Public | SearchProvider::Firecrawl => {
            DEFAULT_FIRECRAWL_URL
        }
        SearchProvider::Parallel => DEFAULT_PARALLEL_MCP_URL,
        SearchProvider::Exa => DEFAULT_EXA_MCP_URL,
        SearchProvider::Tavily => "https://api.tavily.com/search",
        SearchProvider::DuckDuckGo => DEFAULT_SEARCH_URL,
        SearchProvider::Startpage => DEFAULT_STARTPAGE_URL,
        SearchProvider::Mojeek => DEFAULT_MOJEEK_URL,
        SearchProvider::Ecosia => DEFAULT_ECOSIA_URL,
    }
}

/// Verifies that the cookie jar exists and is readable.
///
/// # Errors
///
/// Returns a message when `path` is missing, not a regular file, or unreadable.
async fn check_cookies(path: &Path) -> Result<(), String> {
    let readable = match fs::metadata(path).await {
        Ok(metadata) if metadata.is_file() => fs::File::open(path).await.is_ok(),
        _ => false,
    };
    if readable {
        Ok(())
    } else {
        Err("cookies_file must point to a readable regular file".into())
    }
}
