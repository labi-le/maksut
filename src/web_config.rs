//! Editing `config.toml` from the Mini App.
//!
//! The running process keeps its installed `Config`, so an edit is a file
//! change that applies on the next start. Two rules keep that honest: a
//! candidate must pass the startup parser and validation before it replaces the
//! file, and a key that an environment variable currently overrides is refused
//! instead of written as a no-op.
//!
//! The editable surface is derived from the serialized `Config` and its
//! `Default`, so a new field appears in the editor without a second list. Only
//! leaf scalars, arrays, and optional strings are accepted; a value of the wrong
//! JSON type is rejected before it reaches the document.

use crate::*;
use core::fmt::Display;
use std::fs::Permissions;
use std::io::ErrorKind;
use tokio::fs;
use tokio::io::AsyncWriteExt as _;
use toml_edit::{Array as TomlArray, DocumentMut, Item, Table, Value as TomlValue};

/// A leaf value kind the editor accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) enum EditKind {
    /// A signed integer.
    #[serde(rename = "int")]
    Int,
    /// A floating-point number.
    #[serde(rename = "float")]
    Float,
    /// A boolean.
    #[serde(rename = "bool")]
    Bool,
    /// A non-empty string, including an enum name.
    #[serde(rename = "string")]
    Str,
    /// An array of strings.
    #[serde(rename = "string_list")]
    StringList,
    /// An array of integers.
    #[serde(rename = "int_list")]
    IntList,
    /// A string that may be absent, rendered as JSON `null`.
    #[serde(rename = "optional_string")]
    OptionalStr,
    /// An integer that may be absent, rendered as JSON `null`.
    #[serde(rename = "optional_int")]
    OptionalInt,
}

/// One editable key's static metadata.
struct KeyMeta {
    /// Dotted TOML path.
    key: String,
    /// Top-level section name.
    section: String,
    /// Russian label shown in the Mini App.
    label: String,
    /// Accepted value kind.
    kind: EditKind,
    /// Value from `Config::default()`, before environment overrides.
    default: Value,
    /// The environment variable that shadows this key at startup, if any.
    env: Option<&'static str>,
    /// Whether the value must be masked in every response.
    secret: bool,
}

/// A section with its keys, as rendered by the Mini App.
#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct SectionView {
    /// Top-level TOML section name.
    pub section: String,
    /// Russian section title, or the section name when unmapped.
    pub title: String,
    /// Leaves of that section.
    pub keys: Vec<KeyView>,
}

/// One config key with its current value and environment status.
#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct KeyView {
    /// Dotted TOML path.
    pub key: String,
    /// Russian label shown in the Mini App, or the key when unmapped.
    pub label: String,
    /// Accepted value kind.
    pub kind: EditKind,
    /// Value in `config.toml` (with environment overrides), read fresh on
    /// every request; `"***"` for a secret.
    pub value: Value,
    /// Value the running process installed at startup; `"***"` for a secret.
    pub active: Value,
    /// Value from `Config::default()`; `"***"` for a secret.
    pub default: Value,
    /// The environment variable that currently overrides the file value.
    pub env: Option<&'static str>,
    /// Whether that variable is set and non-blank.
    pub env_shadowed: bool,
    /// Always true: the running process keeps its installed `Config`.
    pub restart_required: bool,
    /// Whether the value must not be read back through the API.
    pub secret: bool,
}

/// Russian titles for the top-level sections.
const SECTION_TITLES: &[(&str, &str)] = &[
    ("log", "Логи"),
    ("paths", "Пути и файлы"),
    ("telegram", "Telegram"),
    ("chat", "Чат"),
    ("github", "GitHub"),
    ("voice", "Голос"),
    ("llm", "Модель"),
    ("router", "Роутер"),
    ("search", "Поиск"),
    ("research", "Ресерч"),
    ("read_url", "Чтение страниц"),
    ("media", "Медиа"),
    ("memory", "Память"),
    ("media_cache", "Кэш медиа"),
    ("garage", "Garage"),
    ("code", "Код"),
    ("improve", "Самоулучшение"),
    ("cookies", "Cookies"),
    ("image_fetch", "Загрузка картинок"),
    ("cleanup", "Очистка"),
    ("usage", "Статистика"),
    ("web", "Mini App"),
    ("retry", "Повторы"),
];

/// Russian labels for the keys an operator most often edits. Every other key
/// falls back to its dotted path, so an unmapped field still appears.
const KEY_LABELS: &[(&str, &str)] = &[
    ("log.level", "Уровень логов"),
    ("chat.reply_max_chars", "Максимальная длина ответа"),
    ("chat.tool_rounds", "Раундов вызова инструментов на ответ"),
    ("chat.followup_window_secs", "Окно продолжения разговора, с"),
    (
        "chat.discovered_url_ttl_secs",
        "Время жизни найденных ссылок, с",
    ),
    ("chat.max_active_chats", "Максимум активных чатов"),
    ("chat.rich_messages", "Форматировать богатыми сообщениями"),
    ("memory.ignore_secs", "Игнор после инъекции, с"),
    ("memory.recent_messages", "Сообщений контекста"),
    ("memory.summary_max_chars", "Длина сводки, символов"),
    ("media.max_files", "Файлов в одной доставке"),
    (
        "media.max_video_duration_secs",
        "Максимальная длительность видео, с",
    ),
    ("media.download_timeout_secs", "Таймаут загрузки, с"),
    ("media.max_bytes", "Максимальный размер файла, байт"),
    ("research.max_sources", "Источников в ресерче"),
    ("research.timeout_secs", "Таймаут ресерча, с"),
    ("read_url.timeout_secs", "Таймаут чтения страницы, с"),
    ("read_url.max_chars", "Символов из страницы"),
    ("code.memory_max_rows", "Строк памяти бота"),
    ("usage.retention_days", "Хранение статистики, дней"),
    ("web.enabled", "Mini App включён"),
    ("web.listen", "Адрес прослушивания"),
    ("web.public_url", "Публичный HTTPS-адрес"),
    ("web.auth_max_age_secs", "Свежесть initData, с"),
    ("llm.base_url", "Адрес модели"),
    ("llm.model", "Название модели"),
    ("llm.reasoning_effort", "Усилие рассуждения"),
    ("router.mode", "Режим роутера"),
    ("router.jev_min_confidence", "Порог роутера"),
    ("search.provider", "Провайдер поиска"),
    ("voice.enabled", "Транскрипция включена"),
    ("voice.base_url", "Адрес распознавания речи"),
    ("memory.embedding_url", "Адрес эмбеддингов"),
    ("memory.qdrant_url", "Адрес Qdrant"),
    ("garage.endpoint", "Адрес Garage"),
    ("paths.database_url", "Строка подключения SQLite"),
    ("paths.download_dir", "Каталог загрузок"),
    ("paths.code_dir", "Каталог кода"),
    ("paths.ytdlp_bin", "Бинарник yt-dlp"),
];

/// The environment variable that shadows a key at startup.
///
/// This mirrors `Config::apply_env`; a new override there needs an entry here
/// for the editor to mark and refuse the key.
fn env_variable(key: &str) -> Option<&'static str> {
    Some(match key {
        "paths.database_url" => "DATABASE_URL",
        "paths.download_dir" => "DOWNLOAD_DIR",
        "paths.ytdlp_bin" => "YTDLP_BIN",
        "paths.python_bin" => "PYTHON_BIN",
        "paths.twitter_helper" => "TWITTER_HELPER",
        "paths.code_dir" => "CODE_DIR",
        "paths.self_improve_dir" => "SELF_IMPROVE_DIR",
        "paths.cookies_file" => "COOKIES_FILE",
        "paths.rutracker_cookies_file" => "RUTRACKER_COOKIES_FILE",
        "paths.cookie_refresh_url" => "COOKIE_REFRESH_URL",
        "paths.sticker_sets_file" => "STICKER_SETS_FILE",
        "paths.sticker_descriptions_file" => "STICKER_DESCRIPTIONS_FILE",
        "llm.base_url" => "LLM_BASE_URL",
        "llm.model" => "LLM_MODEL",
        "llm.reasoning_effort" => "LLM_REASONING_EFFORT",
        "search.url" => "LLM_SEARCH_URL",
        "search.provider" => "SEARCH_PROVIDER",
        "voice.base_url" => "VOICE_BASE_URL",
        "voice.model" => "VOICE_MODEL",
        "memory.qdrant_url" => "QDRANT_URL",
        "memory.embedding_url" => "EMBEDDING_URL",
        "memory.embedding_model" => "EMBEDDING_MODEL",
        "memory.embedding_dim" => "EMBEDDING_DIM",
        "media.max_bytes" => "MAX_MEDIA_BYTES",
        "garage.endpoint" => "GARAGE_ENDPOINT",
        "garage.bucket" => "GARAGE_BUCKET",
        "garage.region" => "GARAGE_REGION",
        "garage.describe_model" => "GARAGE_DESCRIBE_MODEL",
        _ => return None,
    })
}

/// Reports whether a dotted path names a credential.
pub(crate) fn is_secret(key: &str) -> bool {
    key.split('.')
        .flat_map(|segment| segment.split('_'))
        .any(|word| matches!(word, "key" | "token" | "secret" | "password"))
}

/// Returns the Russian title for a section, or the section name.
fn section_title(section: &str) -> String {
    SECTION_TITLES
        .iter()
        .find(|(name, _)| *name == section)
        .map_or_else(|| section.to_owned(), |(_, title)| (*title).to_owned())
}

/// Returns the Russian label for a key, or the key itself.
fn key_label(key: &str) -> String {
    KEY_LABELS
        .iter()
        .find(|(name, _)| *name == key)
        .map_or_else(|| key.to_owned(), |(_, label)| (*label).to_owned())
}

/// Collects every leaf of a JSON value with its dotted path.
fn flatten_into(value: &Value, prefix: &str, out: &mut Vec<(String, Value)>) {
    match value {
        Value::Object(map) => {
            for (name, child) in map {
                let path = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}.{name}")
                };
                flatten_into(child, &path, out);
            }
        }
        leaf @ (Value::Null
        | Value::Bool(_)
        | Value::Number(_)
        | Value::String(_)
        | Value::Array(_)) => {
            out.push((prefix.to_owned(), leaf.clone()));
        }
    }
}

/// Serializes a config into its dotted leaf values.
///
/// # Errors
///
/// Returns `Internal` when the configuration cannot be serialized.
fn flatten_json(config: &Config) -> Result<Vec<(String, Value)>, ConfigWriteError> {
    let value = serde_json::to_value(config).map_err(|error| {
        ConfigWriteError::with_error("не удалось прочитать конфигурацию", error)
    })?;
    let mut leaves = Vec::new();
    flatten_into(&value, "", &mut leaves);
    Ok(leaves)
}

/// Explicit kinds for optional keys.
///
/// A `null` default is not enough to tell `Option<String>` from `Option<u64>`,
/// and `llm.reasoning_effort` defaults to `"auto"` rather than `null`, so
/// these kinds are stated instead of inferred.
const KIND_OVERRIDES: &[(&str, EditKind)] = &[
    ("paths.cookies_file", EditKind::OptionalStr),
    ("paths.rutracker_cookies_file", EditKind::OptionalStr),
    ("paths.cookie_refresh_url", EditKind::OptionalStr),
    ("llm.reasoning_effort", EditKind::OptionalStr),
    ("search.url", EditKind::OptionalStr),
    ("web.public_url", EditKind::OptionalStr),
    ("retry.llm.attempt_window_ms", EditKind::OptionalInt),
    ("retry.read_url.attempt_window_ms", EditKind::OptionalInt),
    ("retry.search.attempt_window_ms", EditKind::OptionalInt),
    ("retry.download.attempt_window_ms", EditKind::OptionalInt),
    (
        "retry.download_fallback.attempt_window_ms",
        EditKind::OptionalInt,
    ),
    ("retry.delivery.attempt_window_ms", EditKind::OptionalInt),
    (
        "retry.telegram_file.attempt_window_ms",
        EditKind::OptionalInt,
    ),
    // An empty default reveals no element type; without these two entries the
    // empty `Vec<u16>` lists are inferred as string lists and cannot be edited.
    ("retry.download.retry_statuses", EditKind::IntList),
    ("retry.download_fallback.retry_statuses", EditKind::IntList),
];

/// Returns the explicit kind for an optional key, when one is needed.
fn kind_override(key: &str) -> Option<EditKind> {
    KIND_OVERRIDES
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, kind)| *kind)
}

/// Derives the value kind from a serialized default.
///
/// An empty array has no element type to inspect, so it is treated as a string
/// list; the empty numeric defaults are named in [`KIND_OVERRIDES`].
fn kind_of(value: &Value) -> EditKind {
    match value {
        Value::Bool(_) => EditKind::Bool,
        Value::Number(number) if number.is_i64() || number.is_u64() => EditKind::Int,
        Value::Number(_) => EditKind::Float,
        Value::String(_) | Value::Object(_) => EditKind::Str,
        Value::Null => EditKind::OptionalStr,
        Value::Array(items) if items.iter().all(Value::is_string) => EditKind::StringList,
        Value::Array(_) => EditKind::IntList,
    }
}

/// Serializes the built-in defaults, the source of every `default` value.
///
/// # Errors
///
/// Returns `Internal` when the default configuration cannot be serialized.
fn default_json() -> Result<Value, ConfigWriteError> {
    serde_json::to_value(Config::default())
        .map_err(|error| ConfigWriteError::with_error("не удалось прочитать конфигурацию", error))
}

/// Looks up a dotted path inside a JSON tree.
fn lookup<'tree>(root: &'tree Value, path: &str) -> Option<&'tree Value> {
    path.split('.').try_fold(root, |node, part| node.get(part))
}

/// Reports whether the document already carries a dotted key.
fn has_path(document: &DocumentMut, key: &str) -> bool {
    let parts: Vec<&str> = key.split('.').collect();
    let Some((last, parents)) = parts.split_last() else {
        return false;
    };
    let mut table = document.as_table();
    for part in parents {
        let Some(entry) = table.get(part) else {
            return false;
        };
        let Some(next) = entry.as_table() else {
            return false;
        };
        table = next;
    }
    table.contains_key(last)
}

/// Builds the replacement item for a reset.
///
/// A `[retry.<plan>]` table cannot omit a required field, so resetting one of
/// those leaves writes the default value instead of deleting the key; the
/// optional `attempt_window_ms` is still removed. Every other section uses a
/// container-level serde default, so deleting the key is enough there.
///
/// # Errors
///
/// Returns `Rejected` when a default is not a value of the expected kind.
fn reset_retry_leaf(
    key: &str,
    kind: EditKind,
    defaults: &Value,
) -> Result<Option<Item>, ConfigWriteError> {
    if !key.starts_with("retry.") {
        return Ok(None);
    }
    let Some(default) = lookup(defaults, key) else {
        return Ok(None);
    };
    if matches!(default, Value::Null) {
        return Ok(None);
    }
    let (item, _) = normalize(kind, default)?;
    Ok(item)
}

/// Fills a `[retry.<plan>]` table from defaults before a leaf edit.
///
/// Existing leaves are kept, so a second edit only touches the requested key.
///
/// # Errors
///
/// Returns `Internal` when a default cannot be converted to a TOML item.
fn complete_retry_table(
    document: &mut DocumentMut,
    key: &str,
    defaults: &Value,
) -> Result<(), ConfigWriteError> {
    let mut parts = key.split('.');
    if parts.next() != Some("retry") {
        return Ok(());
    }
    let Some(plan) = parts.next().filter(|plan| !plan.is_empty()) else {
        return Ok(());
    };
    let parent = format!("retry.{plan}");
    let Some(subtree) = lookup(defaults, &parent) else {
        return Ok(());
    };
    let mut leaves = Vec::new();
    flatten_into(subtree, &parent, &mut leaves);
    for (path, default) in leaves {
        if path == key || has_path(document, &path) || matches!(default, Value::Null) {
            continue;
        }
        let kind = kind_override(&path).unwrap_or_else(|| kind_of(&default));
        if let (Some(item), _) = normalize(kind, &default)? {
            set_path(document, &path, item)?;
        }
    }
    Ok(())
}

/// Builds the editable metadata from the default configuration.
///
/// # Errors
///
/// Returns `Internal` when the default configuration cannot be serialized.
fn metadata() -> Result<Vec<KeyMeta>, ConfigWriteError> {
    flatten_json(&Config::default()).map(|leaves| {
        leaves
            .into_iter()
            .map(|(key, default)| {
                let section = key.split('.').next().unwrap_or_default().to_owned();
                KeyMeta {
                    label: key_label(&key),
                    kind: kind_override(&key).unwrap_or_else(|| kind_of(&default)),
                    env: env_variable(&key),
                    secret: is_secret(&key),
                    default,
                    section,
                    key,
                }
            })
            .collect()
    })
}

/// Why a config edit did not land. Rejections are the caller's input (400),
/// conflicts are environment overrides (409), and internal failures are the
/// volume or an unreadable file (500).
#[derive(Debug)]
pub(crate) enum ConfigWriteError {
    /// Caller input was invalid; maps to 400.
    Rejected(String),
    /// The key is shadowed by the environment; maps to 409.
    Conflict(String),
    /// A volume or file failure; maps to 500.
    Internal(&'static str),
}

impl ConfigWriteError {
    /// Builds a rejection from an operator-facing message.
    fn rejected(message: impl Into<String>) -> Self {
        Self::Rejected(message.into())
    }

    /// Builds a conflict from an operator-facing message.
    fn conflict(message: impl Into<String>) -> Self {
        Self::Conflict(message.into())
    }

    /// Builds an internal failure from a static message.
    const fn internal(message: &'static str) -> Self {
        Self::Internal(message)
    }

    /// Logs the underlying error and builds an internal failure.
    fn with_error(message: &'static str, error: impl Display) -> Self {
        tracing::warn!(%error, "{message}");
        Self::internal(message)
    }

    /// Returns the message to show the caller.
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::Rejected(message) | Self::Conflict(message) => message,
            Self::Internal(message) => message,
        }
    }

    /// Reports whether this failure is internal rather than a caller error.
    pub(crate) const fn is_internal(&self) -> bool {
        matches!(self, Self::Internal(_))
    }

    /// Reports whether the key is shadowed by the environment.
    pub(crate) const fn is_conflict(&self) -> bool {
        matches!(self, Self::Conflict(_))
    }
}

/// The environment variable that shadows a key at startup.
fn read_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.trim().is_empty())
}

/// Edits every leaf of one `config.toml` file.
pub(crate) struct ConfigEditor {
    /// File the editor rewrites.
    path: PathBuf,
    /// Injected so a test can decide what the environment contains without
    /// mutating the process-wide variables its siblings read.
    env: fn(&str) -> Option<String>,
    /// True for the implicit default `config.toml`.
    ///
    /// `Config::load` reads
    /// it as "run on defaults" when absent, so an edit may create it. An explicit
    /// `MAKSUT_CONFIG` path is an operator error when missing: rewriting it
    /// from an empty document would silently reset every other key.
    allow_missing: bool,
}

impl ConfigEditor {
    /// Builds an editor for the process's configured file.
    pub(crate) fn resolve() -> Self {
        Self::new(config_path(), read_env, explicit_config_path().is_none())
    }

    /// Builds an editor with an injected environment reader.
    pub(crate) fn new(path: PathBuf, env: fn(&str) -> Option<String>, allow_missing: bool) -> Self {
        Self {
            path,
            env,
            allow_missing,
        }
    }

    /// Reports whether an environment variable overrides the key at startup.
    fn shadowed(&self, name: &str) -> bool {
        (self.env)(name).is_some()
    }

    /// Returns the file path.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Reads the configuration currently in the file, the way startup would
    /// (parse, environment overrides, validation). A missing implicit file is
    /// the documented "run on defaults"; an unreadable or invalid file falls
    /// back to the installed configuration with a warning, because the editor
    /// already refuses to rewrite it.
    pub(crate) async fn current(&self) -> Config {
        match fs::read_to_string(&self.path).await {
            Ok(text) => match Config::preview(&text) {
                Ok(loaded) => loaded,
                Err(reason) => {
                    tracing::warn!(reason = %reason, "config.toml preview failed");
                    config().clone()
                }
            },
            Err(error) if error.kind() == ErrorKind::NotFound && self.allow_missing => {
                Config::preview("").unwrap_or_else(|reason| {
                    tracing::warn!(reason = %reason, "default config env overrides failed");
                    config().clone()
                })
            }
            Err(_) => config().clone(),
        }
    }

    /// Describes every leaf key of `config` grouped by section.
    ///
    /// # Errors
    ///
    /// Returns `Internal` when the configuration cannot be serialized.
    pub(crate) fn describe(
        &self,
        installed: &Config,
        file: &Config,
    ) -> Result<Vec<SectionView>, ConfigWriteError> {
        let mut values: HashMap<String, Value> = flatten_json(file)?.into_iter().collect();
        let mut active_values: HashMap<String, Value> =
            flatten_json(installed)?.into_iter().collect();
        let mut sections: Vec<SectionView> = Vec::new();
        for meta in metadata()? {
            let value = values
                .remove(&meta.key)
                .unwrap_or_else(|| meta.default.clone());
            let active = active_values
                .remove(&meta.key)
                .unwrap_or_else(|| meta.default.clone());
            let secret = meta.secret;
            let view = KeyView {
                key: meta.key,
                label: meta.label,
                kind: meta.kind,
                value: mask(value, secret),
                active: mask(active, secret),
                default: mask(meta.default, secret),
                env: meta.env,
                env_shadowed: meta.env.is_some_and(|name| self.shadowed(name)),
                restart_required: true,
                secret,
            };
            match sections.last_mut() {
                Some(section) if section.section == meta.section => section.keys.push(view),
                _ => sections.push(SectionView {
                    title: section_title(&meta.section),
                    section: meta.section,
                    keys: vec![view],
                }),
            }
        }
        Ok(sections)
    }

    /// Writes one key, or resets it to the default (removing the key where the
    /// section has a container-level serde default), after parsing and
    /// validating the candidate.
    ///
    /// # Errors
    ///
    /// Returns `Rejected` for an unknown key, a wrong value kind, or a
    /// candidate that fails startup parsing; `Conflict` when the environment
    /// shadows the key; `Internal` when the file cannot be read or replaced.
    pub(crate) async fn write(
        &self,
        key: &str,
        value: Option<&Value>,
        reset: bool,
    ) -> Result<Value, ConfigWriteError> {
        let meta = metadata()?
            .into_iter()
            .find(|entry| entry.key == key)
            .ok_or_else(|| ConfigWriteError::rejected(format!("неизвестный ключ: {key}")))?;
        if let Some(variable) = meta.env
            && self.shadowed(variable)
        {
            return Err(ConfigWriteError::conflict(format!(
                "{key} задаётся переменной окружения {variable}; правка файла не действует"
            )));
        }
        let mut document = self.document().await?;
        let defaults = default_json()?;
        // A retry table has no container-level serde default: one named field
        // without the rest is a hard parse error, so a first edit materializes
        // the plan's defaults before changing its leaf.
        if key.starts_with("retry.") {
            complete_retry_table(&mut document, key, &defaults)?;
        }
        let (replacement, echo) = if reset {
            (reset_retry_leaf(key, meta.kind, &defaults)?, Value::Null)
        } else {
            let submitted = value.ok_or_else(|| ConfigWriteError::rejected("нужно поле value"))?;
            normalize(meta.kind, submitted)?
        };
        match replacement {
            Some(new_item) => set_path(&mut document, key, new_item)?,
            None => remove_path(&mut document, key)?,
        }
        let text = document.to_string();
        // The candidate must load exactly like startup, or the file would make
        // the next start fail instead of applying the edit.
        let _preview: Config = Config::preview(&text).map_err(ConfigWriteError::rejected)?;
        self.persist(&text).await?;
        Ok(mask(echo, meta.secret))
    }

    /// Loads the current document, or an empty one for an allow-missing default.
    ///
    /// # Errors
    ///
    /// Returns `Internal` when the file cannot be read or parsed, or when an
    /// explicit `MAKSUT_CONFIG` path is missing.
    async fn document(&self) -> Result<DocumentMut, ConfigWriteError> {
        match fs::read_to_string(&self.path).await {
            Ok(text) => text
                .parse::<DocumentMut>()
                .map_err(|error| ConfigWriteError::with_error("config.toml не разбирается", error)),
            Err(error) if error.kind() == ErrorKind::NotFound && self.allow_missing => {
                Ok(DocumentMut::new())
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Err(ConfigWriteError::internal(
                "config.toml не найден по MAKSUT_CONFIG",
            )),
            Err(_) => Err(ConfigWriteError::internal(
                "не удалось прочитать config.toml",
            )),
        }
    }

    /// Replaces the file with `text` via a synced temp file and backup.
    ///
    /// # Errors
    ///
    /// Returns `Internal` when the temp file, backup, rename, or permission
    /// restore fails.
    async fn persist(&self, text: &str) -> Result<(), ConfigWriteError> {
        let path = self.path();
        let directory = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let filename = path.file_name().map_or_else(
            || "config.toml".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
        let temp = directory.join(format!(".{filename}.tmp"));
        let backup = directory.join(format!("{filename}.bak"));
        // A 0600 file must not become world-readable through the rewrite: the
        // temp file is created `0600` on Unix, because `File::create` would
        // expose the whole config through a default `0644` umask until the
        // rename. An existing wider mode is restored after the content is
        // complete.
        #[cfg(unix)]
        let permissions = existing_permissions(path).await;
        let mut options = fs::OpenOptions::new();
        let _built: &mut fs::OpenOptions = options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            let _mode: &mut fs::OpenOptions = options.mode(0o600);
        }
        let mut file = options.open(&temp).await.map_err(|error| {
            ConfigWriteError::with_error("не удалось создать временный файл", error)
        })?;
        file.write_all(text.as_bytes()).await.map_err(|error| {
            ConfigWriteError::with_error("не удалось записать config.toml", error)
        })?;
        file.sync_all().await.map_err(|error| {
            ConfigWriteError::with_error("не удалось записать config.toml", error)
        })?;
        drop(file);
        #[cfg(unix)]
        restore_permissions(&temp, permissions).await?;
        if fs::metadata(path).await.is_ok() {
            let _copied: u64 = fs::copy(path, &backup).await.map_err(|error| {
                ConfigWriteError::with_error("не удалось сохранить резервную копию", error)
            })?;
        }
        fs::rename(&temp, path).await.map_err(|error| {
            ConfigWriteError::with_error("не удалось заменить config.toml", error)
        })?;
        // A rename is durable only after the directory entry is synced; without
        // this a crash can silently restore the previous file after the API
        // reported the edit as written.
        sync_directory(directory).await;
        Ok(())
    }
}

/// Masks a secret value before it leaves the process.
pub(crate) fn mask(value: Value, secret: bool) -> Value {
    if secret {
        Value::String("***".to_owned())
    } else {
        value
    }
}

/// Converts a JSON value into the TOML item for its kind and echoes the
/// normalized value.
///
/// # Errors
///
/// Returns `Rejected` when the value does not match the kind.
fn normalize(kind: EditKind, value: &Value) -> Result<(Option<Item>, Value), ConfigWriteError> {
    let mismatch = || ConfigWriteError::rejected(format!("ожидался тип {kind:?}"));
    Ok(match kind {
        EditKind::Int | EditKind::OptionalInt => {
            let number = value.as_i64().ok_or_else(mismatch)?;
            (
                Some(Item::Value(TomlValue::from(number))),
                Value::from(number),
            )
        }
        EditKind::Float => {
            let number = value.as_f64().ok_or_else(mismatch)?;
            let echo = serde_json::Number::from_f64(number).map_or(Value::Null, Value::Number);
            (Some(Item::Value(TomlValue::from(number))), echo)
        }
        EditKind::Bool => {
            let flag = value.as_bool().ok_or_else(mismatch)?;
            (Some(Item::Value(TomlValue::from(flag))), Value::Bool(flag))
        }
        EditKind::Str | EditKind::OptionalStr => {
            let text = value.as_str().ok_or_else(mismatch)?;
            (
                Some(Item::Value(TomlValue::from(text))),
                Value::String(text.to_owned()),
            )
        }

        EditKind::StringList => {
            let items = value.as_array().ok_or_else(mismatch)?;
            let mut array = TomlArray::new();
            let mut echo = Vec::with_capacity(items.len());
            for item in items {
                let text = item.as_str().ok_or_else(mismatch)?;
                array.push(text);
                echo.push(Value::String(text.to_owned()));
            }
            (
                Some(Item::Value(TomlValue::Array(array))),
                Value::Array(echo),
            )
        }
        EditKind::IntList => {
            let items = value.as_array().ok_or_else(mismatch)?;
            let mut array = TomlArray::new();
            let mut echo = Vec::with_capacity(items.len());
            for item in items {
                let number = item.as_i64().ok_or_else(mismatch)?;
                array.push(number);
                echo.push(Value::from(number));
            }
            (
                Some(Item::Value(TomlValue::Array(array))),
                Value::Array(echo),
            )
        }
    })
}

/// Reads the existing mode so the rewrite can restore it after replacement.
#[cfg(unix)]
async fn existing_permissions(path: &Path) -> Option<Permissions> {
    fs::metadata(path)
        .await
        .ok()
        .map(|metadata| metadata.permissions())
}

/// Copies the previous mode onto the freshly written temp file.
///
/// # Errors
///
/// Returns `Internal` when the mode cannot be applied.
#[cfg(unix)]
async fn restore_permissions(
    path: &Path,
    permissions: Option<Permissions>,
) -> Result<(), ConfigWriteError> {
    let Some(restored) = permissions else {
        return Ok(());
    };
    fs::set_permissions(path, restored).await.map_err(|error| {
        ConfigWriteError::with_error("не удалось сохранить права config.toml", error)
    })
}

/// Syncs the directory entry after the rename so a crash cannot revert it.
async fn sync_directory(directory: &Path) {
    match fs::File::open(directory).await {
        Ok(directory_file) => {
            if directory_file.sync_all().await.is_err() {
                tracing::warn!(
                    stage = "web-config-sync",
                    "config.toml directory sync failed"
                );
            }
        }
        Err(_) => {
            tracing::warn!(
                stage = "web-config-sync",
                "unable to open the config directory for a sync"
            );
        }
    }
}

/// Writes one dotted key, keeping the existing value's decor so an inline
/// comment on that line survives the edit.
///
/// # Errors
///
/// Returns `Rejected` for an empty key and `Internal` when a parent section or
/// the leaf is not a table or scalar.
fn set_path(document: &mut DocumentMut, key: &str, item: Item) -> Result<(), ConfigWriteError> {
    let parts: Vec<&str> = key.split('.').collect();
    let Some((last, parents)) = parts.split_last() else {
        return Err(ConfigWriteError::rejected("пустой ключ"));
    };
    let mut table = document.as_table_mut();
    for part in parents {
        let entry = table
            .entry(part)
            .or_insert_with(|| Item::Table(Table::new()));
        table = entry
            .as_table_mut()
            .ok_or_else(|| ConfigWriteError::internal("секция в config.toml — не таблица"))?;
    }
    if let Some(existing) = table.get_mut(last) {
        let Some(old) = existing.as_value() else {
            return Err(ConfigWriteError::internal("ключ в config.toml — не скаляр"));
        };
        let decor = old.decor().clone();
        *existing = item;
        if let Some(new) = existing.as_value_mut() {
            *new.decor_mut() = decor;
        }
        return Ok(());
    }
    let _replaced: Option<Item> = table.insert(last, item);
    Ok(())
}

/// Removes one dotted key so the default applies. A missing parent or leaf is
/// not an error: the value is already what the caller asked for.
///
/// # Errors
///
/// Returns `Internal` when a parent section is not a table.
fn remove_path(document: &mut DocumentMut, key: &str) -> Result<(), ConfigWriteError> {
    let parts: Vec<&str> = key.split('.').collect();
    let Some((last, parents)) = parts.split_last() else {
        return Err(ConfigWriteError::rejected("пустой ключ"));
    };
    let mut table = document.as_table_mut();
    for part in parents {
        let Some(entry) = table.get_mut(part) else {
            return Ok(());
        };
        table = entry
            .as_table_mut()
            .ok_or_else(|| ConfigWriteError::internal("секция в config.toml — не таблица"))?;
    }
    let _removed: Option<Item> = table.remove(last);
    Ok(())
}
