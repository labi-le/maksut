//! Metadata for the `config.toml` editor.
//!
//! Kinds, defaults, labels and the environment map are derived from serialized
//! `Config` / `Config::default()`, so a new field appears in the web editor
//! without a second list. Kinds a default cannot reveal are overridden here.

use crate::*;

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
pub(crate) struct KeyMeta {
    /// Dotted TOML path.
    pub key: String,
    /// Top-level section name.
    pub section: String,
    /// Russian label shown in the web editor.
    pub label: String,
    /// Accepted value kind.
    pub kind: EditKind,
    /// Value from `Config::default()`, before environment overrides.
    pub default: Value,
    /// The environment variable that shadows this key at startup, if any.
    pub env: Option<&'static str>,
    /// Whether the value must be masked in every response.
    pub secret: bool,
}

/// A section with its keys, as rendered by the web editor.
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
    /// Russian label shown in the web editor, or the key when unmapped.
    pub label: String,
    /// Accepted value kind.
    pub kind: EditKind,
    /// Value in `config.toml` without environment overrides, read fresh on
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
    ("time", "Время"),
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
    ("scheduled", "Задачи по расписанию"),
    ("cookies", "Cookies"),
    ("image_fetch", "Загрузка картинок"),
    ("cleanup", "Очистка"),
    ("usage", "Статистика"),
    ("web", "Веб-настройки"),
    ("retry", "Повторы"),
    ("python_sandbox", "Python-песочница"),
];

/// Russian labels for the keys an operator most often edits. Every other key
/// falls back to its dotted path, so an unmapped field still appears.
const KEY_LABELS: &[(&str, &str)] = &[
    ("log.level", "Уровень логов"),
    ("time.utc_offset_hours", "Смещение от UTC, часов"),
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
    ("web.enabled", "Веб-настройки включены"),
    ("web.listen", "Адрес прослушивания"),
    ("web.public_url", "Публичный HTTPS-адрес"),
    ("web.auth_max_age_secs", "Время жизни сессии, секунд"),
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
pub(crate) fn section_title(section: &str) -> String {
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
pub(crate) fn flatten_into(value: &Value, prefix: &str, out: &mut Vec<(String, Value)>) {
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
/// Returns the serialization error.
pub(crate) fn flatten_json(config: &Config) -> Result<Vec<(String, Value)>, serde_json::Error> {
    let value = serde_json::to_value(config)?;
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
    ("time.utc_offset_hours", EditKind::OptionalInt),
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
    ("retry.selector.attempt_window_ms", EditKind::OptionalInt),
    ("retry.voice_stt.attempt_window_ms", EditKind::OptionalInt),
    // An empty default reveals no element type; without these entries the
    // empty `Vec<u16>` lists are inferred as string lists and cannot be edited.
    ("retry.download.retry_statuses", EditKind::IntList),
    ("retry.download_fallback.retry_statuses", EditKind::IntList),
    ("retry.selector.retry_statuses", EditKind::IntList),
    ("retry.voice_stt.retry_statuses", EditKind::IntList),
];

/// Returns the explicit kind for an optional key, when one is needed.
pub(crate) fn kind_override(key: &str) -> Option<EditKind> {
    KIND_OVERRIDES
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, kind)| *kind)
}

/// Derives the value kind from a serialized default.
///
/// An empty array has no element type to inspect, so it is treated as a string
/// list; the empty numeric defaults are named in [`KIND_OVERRIDES`].
pub(crate) fn kind_of(value: &Value) -> EditKind {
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
/// Returns the serialization error.
pub(crate) fn default_json() -> Result<Value, serde_json::Error> {
    serde_json::to_value(Config::default())
}

/// Looks up a dotted path inside a JSON tree.
pub(crate) fn lookup<'tree>(root: &'tree Value, path: &str) -> Option<&'tree Value> {
    path.split('.').try_fold(root, |node, part| node.get(part))
}

/// Builds the editable metadata from the default configuration.
///
/// # Errors
///
/// Returns the serialization error.
pub(crate) fn metadata() -> Result<Vec<KeyMeta>, serde_json::Error> {
    let leaves = flatten_json(&Config::default())?;
    Ok(leaves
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
        .collect())
}

/// Masks a secret value before it leaves the process.
pub(crate) fn mask(value: Value, secret: bool) -> Value {
    if secret {
        Value::String("***".to_owned())
    } else {
        value
    }
}
