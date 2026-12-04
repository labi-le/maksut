//! Editing `config.toml` from the Mini App.
//!
//! The running process keeps its installed `Config`, so an edit is a file
//! change that applies on the next start. Two rules keep that honest: a
//! candidate must pass the startup parser and validation before it replaces the
//! file, and a key that an environment variable currently overrides is refused
//! instead of written as a no-op. Only whitelisted scalar keys are editable, so
//! a web edit can never point the bot at another database, host, or binary.

use crate::*;
use core::fmt::Display;
use std::fs::Permissions;
use std::io::ErrorKind;
use tokio::fs;
use tokio::io::AsyncWriteExt as _;
use toml_edit::{DocumentMut, Item, Table, Value as TomlValue};

/// Scalar kinds the editor accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum EditKind {
    /// A signed integer.
    Int,
    /// A string.
    Str,
}

impl EditKind {
    /// Returns the Russian noun used in rejection messages.
    const fn describe(self) -> &'static str {
        match self {
            Self::Int => "целое число",
            Self::Str => "строку",
        }
    }
}

/// A typed value for one editable key.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(untagged)]
pub(crate) enum EditValue {
    /// A signed integer value.
    Int(i64),
    /// A string value.
    Str(String),
}

impl EditValue {
    /// Reports whether this value has the given kind.
    const fn matches(&self, kind: EditKind) -> bool {
        matches!(
            (kind, self),
            (EditKind::Int, Self::Int(_)) | (EditKind::Str, Self::Str(_))
        )
    }
}

/// One whitelisted key and how the editor presents it.
pub(crate) struct EditableKey {
    /// Dotted TOML path.
    pub key: &'static str,
    /// Russian label shown in the Mini App.
    pub label: &'static str,
    /// Accepted value kind.
    pub kind: EditKind,
    /// The environment variable that shadows this key at startup, if any.
    pub env: Option<&'static str>,
}

/// The whole editable surface. Every entry is a scalar that only this process
/// reads, so a restart cannot leave another service on an older value.
pub(crate) const EDITABLE: &[EditableKey] = &[
    EditableKey {
        key: "log.level",
        label: "Уровень логов",
        kind: EditKind::Str,
        env: None,
    },
    EditableKey {
        key: "chat.reply_max_chars",
        label: "Максимальная длина ответа",
        kind: EditKind::Int,
        env: None,
    },
    EditableKey {
        key: "chat.tool_rounds",
        label: "Раундов вызова инструментов на ответ",
        kind: EditKind::Int,
        env: None,
    },
    EditableKey {
        key: "chat.followup_window_secs",
        label: "Окно продолжения разговора, с",
        kind: EditKind::Int,
        env: None,
    },
    EditableKey {
        key: "chat.discovered_url_ttl_secs",
        label: "Время жизни найденных ссылок, с",
        kind: EditKind::Int,
        env: None,
    },
    EditableKey {
        key: "chat.max_active_chats",
        label: "Максимум активных чатов",
        kind: EditKind::Int,
        env: None,
    },
    EditableKey {
        key: "memory.ignore_secs",
        label: "Игнор после инъекции, с",
        kind: EditKind::Int,
        env: None,
    },
    EditableKey {
        key: "memory.recent_messages",
        label: "Сообщений контекста",
        kind: EditKind::Int,
        env: None,
    },
    EditableKey {
        key: "memory.summary_max_chars",
        label: "Длина сводки, символов",
        kind: EditKind::Int,
        env: None,
    },
    EditableKey {
        key: "media.max_files",
        label: "Файлов в одной доставке",
        kind: EditKind::Int,
        env: None,
    },
    EditableKey {
        key: "media.max_video_duration_secs",
        label: "Максимальная длительность видео, с",
        kind: EditKind::Int,
        env: None,
    },
    EditableKey {
        key: "media.download_timeout_secs",
        label: "Таймаут загрузки, с",
        kind: EditKind::Int,
        env: None,
    },
    EditableKey {
        key: "media.max_bytes",
        label: "Максимальный размер файла, байт",
        kind: EditKind::Int,
        env: Some("MAX_MEDIA_BYTES"),
    },
    EditableKey {
        key: "research.max_sources",
        label: "Источников в ресерче",
        kind: EditKind::Int,
        env: None,
    },
    EditableKey {
        key: "research.timeout_secs",
        label: "Таймаут ресерча, с",
        kind: EditKind::Int,
        env: None,
    },
    EditableKey {
        key: "read_url.timeout_secs",
        label: "Таймаут чтения страницы, с",
        kind: EditKind::Int,
        env: None,
    },
    EditableKey {
        key: "read_url.max_chars",
        label: "Символов из страницы",
        kind: EditKind::Int,
        env: None,
    },
    EditableKey {
        key: "code.memory_max_rows",
        label: "Строк памяти бота",
        kind: EditKind::Int,
        env: None,
    },
    EditableKey {
        key: "usage.retention_days",
        label: "Хранение статистики, дней",
        kind: EditKind::Int,
        env: None,
    },
];

/// One editable key with its current value and environment status.
#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct KeyView {
    /// Dotted TOML path.
    pub key: &'static str,
    /// Russian label shown in the Mini App.
    pub label: &'static str,
    /// Accepted value kind.
    pub kind: EditKind,
    /// Configured value, before runtime resolution.
    pub value: EditValue,
    /// Whether the environment overrides the file value.
    pub env_shadowed: bool,
    /// The overriding variable, if any.
    pub env_variable: Option<&'static str>,
    /// Always true: the running process keeps its installed `Config`.
    pub restart_required: bool,
}

/// The configured value of each whitelisted key.
///
/// Used for display and edit prefill. Runtime resolution is not applied here:
/// `media.max_bytes` is clamped by `telegram.file_limit_bytes` and `-1`/`0`
/// resolve to that bound, so returning the clamp would make a save overwrite
/// the configured value.
pub(crate) fn effective(config: &Config, key: &str) -> Option<EditValue> {
    Some(match key {
        "log.level" => EditValue::Str(config.log.level.clone()),
        "chat.reply_max_chars" => edit_int(config.chat.reply_max_chars)?,
        "chat.tool_rounds" => edit_int(config.chat.tool_rounds)?,
        "chat.followup_window_secs" => edit_int(config.chat.followup_window_secs)?,
        "chat.discovered_url_ttl_secs" => edit_int(config.chat.discovered_url_ttl_secs)?,
        "chat.max_active_chats" => edit_int(config.chat.max_active_chats)?,
        "memory.ignore_secs" => EditValue::Int(config.memory.ignore_secs),
        "memory.recent_messages" => edit_int(config.memory.recent_messages)?,
        "memory.summary_max_chars" => edit_int(config.memory.summary_max_chars)?,
        "media.max_files" => edit_int(config.media.max_files)?,
        "media.max_video_duration_secs" => EditValue::Int(config.media.max_video_duration_secs),
        "media.download_timeout_secs" => edit_int(config.media.download_timeout_secs)?,
        "media.max_bytes" => EditValue::Int(config.media.max_bytes),
        "research.max_sources" => edit_int(config.research.max_sources)?,
        "research.timeout_secs" => edit_int(config.research.timeout_secs)?,
        "read_url.timeout_secs" => edit_int(config.read_url.timeout_secs)?,
        "read_url.max_chars" => edit_int(config.read_url.max_chars)?,
        "code.memory_max_rows" => EditValue::Int(config.code.memory_max_rows),
        "usage.retention_days" => edit_int(config.usage.retention_days)?,
        _ => return None,
    })
}

/// Converts an integer field to the editor's value type.
fn edit_int<T>(value: T) -> Option<EditValue>
where
    i64: TryFrom<T>,
{
    i64::try_from(value).ok().map(EditValue::Int)
}

/// The environment variable that shadows a key at startup.
fn read_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.trim().is_empty())
}

/// Why a config edit did not land. Rejections are the caller's input (400);
/// internal failures are the volume or an unreadable file (500).
#[derive(Debug)]
pub(crate) enum ConfigWriteError {
    /// Caller input was invalid; maps to 400.
    Rejected(String),
    /// A volume or file failure; maps to 500.
    Internal(&'static str),
}

impl ConfigWriteError {
    /// Builds a rejection from an operator-facing message.
    fn rejected(message: impl Into<String>) -> Self {
        Self::Rejected(message.into())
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
            Self::Rejected(message) => message,
            Self::Internal(message) => message,
        }
    }

    /// Reports whether this failure is internal rather than a rejection.
    pub(crate) const fn is_internal(&self) -> bool {
        matches!(self, Self::Internal(_))
    }
}

/// Edits the whitelisted scalar keys of one `config.toml` file.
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

    /// Describes every editable key with its current value.
    pub(crate) fn describe(&self, config: &Config) -> Vec<KeyView> {
        EDITABLE
            .iter()
            .filter_map(|entry| {
                let value = effective(config, entry.key)?;
                Some(KeyView {
                    key: entry.key,
                    label: entry.label,
                    kind: entry.kind,
                    value,
                    env_shadowed: entry.env.is_some_and(|name| self.shadowed(name)),
                    env_variable: entry.env,
                    restart_required: true,
                })
            })
            .collect()
    }

    /// Writes one whitelisted key after parsing and validating the candidate.
    ///
    /// # Errors
    ///
    /// Returns `Rejected` for an unknown key, an environment-shadowed key, a
    /// value of the wrong kind, or a candidate that fails startup parsing.
    /// Returns `Internal` when the file cannot be read or replaced.
    pub(crate) async fn write(&self, key: &str, value: &EditValue) -> Result<(), ConfigWriteError> {
        let entry = EDITABLE
            .iter()
            .find(|entry| entry.key == key)
            .ok_or_else(|| ConfigWriteError::rejected(format!("неизвестный ключ: {key}")))?;
        if let Some(variable) = entry.env
            && self.shadowed(variable)
        {
            return Err(ConfigWriteError::rejected(format!(
                "{key} задаётся переменной окружения {variable}; правка файла не действует"
            )));
        }
        if !value.matches(entry.kind) {
            return Err(ConfigWriteError::rejected(format!(
                "{key} ожидает {}",
                entry.kind.describe()
            )));
        }
        let mut document = self.document().await?;
        let item = match value {
            EditValue::Int(number) => Item::Value(TomlValue::from(*number)),
            EditValue::Str(text) => Item::Value(TomlValue::from(text.as_str())),
        };
        set_path(&mut document, key, item)?;
        let text = document.to_string();
        // The candidate must load exactly like startup, or the file would make
        // the next start fail instead of applying the edit.
        let _preview: Config = Config::preview(&text).map_err(ConfigWriteError::rejected)?;
        self.persist(&text).await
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
