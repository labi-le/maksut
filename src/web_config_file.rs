//! File and TOML mechanics for the `config.toml` editor.
//!
//! Document read/write, atomic persistence, and dotted-path edits live here;
//! metadata is in `web_config_meta` and the editor in `web_config`.

use crate::web_config::ConfigWriteError;
use crate::web_config_meta::EditKind;
use crate::*;
use std::fs::Permissions;
use std::io::ErrorKind;
use tokio::fs;
use tokio::io::AsyncWriteExt as _;
use toml_edit::{Array as TomlArray, DocumentMut, Item, Table, Value as TomlValue};

/// Reports whether the document already carries a dotted key.
pub(crate) fn has_path(document: &DocumentMut, key: &str) -> bool {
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

/// Converts a JSON value into the TOML item for its kind and echoes the
/// normalized value.
///
/// # Errors
///
/// Returns `Rejected` when the value does not match the kind.
pub(crate) fn normalize(
    kind: EditKind,
    value: &Value,
) -> Result<(Option<Item>, Value), ConfigWriteError> {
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

/// Loads the current document, or an empty one for an allow-missing default.
///
/// # Errors
///
/// Returns `Internal` when the file cannot be read or parsed, or when an
/// explicit `MAKSUT_CONFIG` path is missing.
pub(crate) async fn read_document(
    path: &Path,
    allow_missing: bool,
) -> Result<DocumentMut, ConfigWriteError> {
    match fs::read_to_string(path).await {
        Ok(text) => text
            .parse::<DocumentMut>()
            .map_err(|error| ConfigWriteError::with_error("config.toml не разбирается", error)),
        Err(error) if error.kind() == ErrorKind::NotFound && allow_missing => {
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
pub(crate) async fn persist(path: &Path, text: &str) -> Result<(), ConfigWriteError> {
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
    file.write_all(text.as_bytes())
        .await
        .map_err(|error| ConfigWriteError::with_error("не удалось записать config.toml", error))?;
    file.sync_all()
        .await
        .map_err(|error| ConfigWriteError::with_error("не удалось записать config.toml", error))?;
    drop(file);
    #[cfg(unix)]
    restore_permissions(&temp, permissions).await?;
    if fs::metadata(path).await.is_ok() {
        let _copied: u64 = fs::copy(path, &backup).await.map_err(|error| {
            ConfigWriteError::with_error("не удалось сохранить резервную копию", error)
        })?;
    }
    fs::rename(&temp, path)
        .await
        .map_err(|error| ConfigWriteError::with_error("не удалось заменить config.toml", error))?;
    // A rename is durable only after the directory entry is synced; without
    // this a crash can silently restore the previous file after the API
    // reported the edit as written.
    sync_directory(directory).await;
    Ok(())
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
pub(crate) fn set_path(
    document: &mut DocumentMut,
    key: &str,
    item: Item,
) -> Result<(), ConfigWriteError> {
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
pub(crate) fn remove_path(document: &mut DocumentMut, key: &str) -> Result<(), ConfigWriteError> {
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

/// Drops an empty `[retry.<plan>]` table (and then an empty `[retry]`) after
/// its last leaf was deleted. An empty retry table is a parse error because
/// `RetryPolicy` has no container-level serde default.
pub(crate) fn prune_empty_retry(document: &mut DocumentMut, key: &str) {
    let mut parts = key.split('.');
    if parts.next() != Some("retry") {
        return;
    }
    let Some(plan) = parts.next() else {
        return;
    };
    let root = document.as_table_mut();
    let retry_empty = {
        let Some(retry_table) = root.get_mut("retry").and_then(Item::as_table_mut) else {
            return;
        };
        let plan_empty = retry_table
            .get(plan)
            .and_then(Item::as_table)
            .is_some_and(|table| table.iter().next().is_none());
        if plan_empty {
            let _removed: Option<Item> = retry_table.remove(plan);
        }
        retry_table.iter().next().is_none()
    };
    if retry_empty {
        let _removed: Option<Item> = root.remove("retry");
    }
}
