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

use crate::web_config_file::{has_path, prune_empty_retry};
use crate::web_config_file::{
    normalize, persist as persist_file, read_document, remove_path, set_path,
};
use crate::web_config_meta::{
    EditKind, KeyView, SectionView, default_json, flatten_into, flatten_json, kind_of,
    kind_override, lookup, mask, metadata, section_title,
};
use crate::*;
use core::fmt::Display;
use std::io::ErrorKind;
use tokio::fs;
use toml_edit::{DocumentMut, Item};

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
    // An optional leaf is removed so `None` applies; writing its default back
    // would keep a value the owner asked to clear (`attempt_window_ms` on the
    // download plans defaults to `Some(45_000)`).
    if matches!(kind, EditKind::OptionalStr | EditKind::OptionalInt) {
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

/// Maps a serialization failure of the configuration to an internal error.
fn config_read_error(error: serde_json::Error) -> ConfigWriteError {
    ConfigWriteError::with_error("не удалось прочитать конфигурацию", error)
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
    pub(crate) fn rejected(message: impl Into<String>) -> Self {
        Self::Rejected(message.into())
    }

    /// Builds a conflict from an operator-facing message.
    fn conflict(message: impl Into<String>) -> Self {
        Self::Conflict(message.into())
    }

    /// Builds an internal failure from a static message.
    pub(crate) const fn internal(message: &'static str) -> Self {
        Self::Internal(message)
    }

    /// Logs the underlying error and builds an internal failure.
    pub(crate) fn with_error(message: &'static str, error: impl Display) -> Self {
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
        let mut values: HashMap<String, Value> = flatten_json(file)
            .map_err(config_read_error)?
            .into_iter()
            .collect();
        let mut active_values: HashMap<String, Value> = flatten_json(installed)
            .map_err(config_read_error)?
            .into_iter()
            .collect();
        let mut sections: Vec<SectionView> = Vec::new();
        for meta in metadata().map_err(config_read_error)? {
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
        let meta = metadata()
            .map_err(config_read_error)?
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
        let mut document = read_document(&self.path, self.allow_missing).await?;
        let defaults = default_json().map_err(config_read_error)?;
        // A retry table has no container-level serde default: one named field
        // without the rest is a hard parse error, so a first edit materializes
        // the plan's defaults before changing its leaf. Resetting an optional
        // leaf only deletes it, so it must not create the table.
        let optional_reset =
            reset && matches!(meta.kind, EditKind::OptionalStr | EditKind::OptionalInt);
        if key.starts_with("retry.") && !optional_reset {
            complete_retry_table(&mut document, key, &defaults)?;
        }
        let (replacement, echo) = if reset {
            (reset_retry_leaf(key, meta.kind, &defaults)?, Value::Null)
        } else {
            let submitted = value.ok_or_else(|| ConfigWriteError::rejected("нужно поле value"))?;
            normalize(meta.kind, submitted)?
        };
        if let Some(new_item) = replacement {
            set_path(&mut document, key, new_item)?;
        } else {
            remove_path(&mut document, key)?;
            prune_empty_retry(&mut document, key);
        }
        let text = document.to_string();
        // The candidate must load exactly like startup, or the file would make
        // the next start fail instead of applying the edit.
        let _preview: Config = Config::preview(&text).map_err(ConfigWriteError::rejected)?;
        persist_file(&self.path, &text).await?;
        Ok(mask(echo, meta.secret))
    }
}
