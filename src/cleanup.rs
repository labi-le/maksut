use crate::prelude::*;

/// Deletes `post-*` directories plus `attach-*` and `preview-*` files older
/// than `config().cleanup.max_age_secs`, leaving every other entry untouched.
pub(crate) fn cleanup_old_downloads(download_dir: &Path) {
    let Some(entries) = read_download_dir(download_dir) else {
        return;
    };
    let now = SystemTime::now();
    let max_age = Duration::from_secs(config().cleanup.max_age_secs);
    let mut removed = 0_usize;
    for dir_entry in entries {
        let entry = match dir_entry {
            Ok(entry) => entry,
            Err(error) => {
                tracing::error!(
                    dir = %download_dir.display(),
                    error = %error,
                    "unable to read directory entry for startup cleanup"
                );
                continue;
            }
        };
        if remove_stale_entry(&entry, now, max_age) {
            removed = removed.saturating_add(1);
        }
    }
    tracing::info!(removed, "startup cleanup finished");
}

/// Opens the download directory, logging and returning `None` on failure.
fn read_download_dir(download_dir: &Path) -> Option<fs::ReadDir> {
    match fs::read_dir(download_dir) {
        Ok(entries) => Some(entries),
        Err(error) => {
            tracing::error!(
                dir = %download_dir.display(),
                error = %error,
                "unable to scan directory for startup cleanup"
            );
            None
        }
    }
}

/// Removes one stale download entry and reports whether it was deleted.
fn remove_stale_entry(entry: &fs::DirEntry, now: SystemTime, max_age: Duration) -> bool {
    let Some(is_post) = stale_entry_kind(entry) else {
        return false;
    };
    let path = entry.path();
    let Some(metadata) = entry_metadata(entry, &path) else {
        return false;
    };
    if !has_expected_type(&metadata, is_post) {
        return false;
    }
    let Some(modified) = modified_time(&metadata, &path) else {
        return false;
    };
    if !is_older_than(now, modified, max_age) {
        return false;
    }
    remove_entry(&path, is_post)
}

/// Classifies a download entry: `Some(true)` for a `post-` directory,
/// `Some(false)` for an `attach-` or `preview-` file, `None` for anything else.
///
/// `preview-*` is the ffmpeg output `image_downscale` writes next to an
/// attachment; a killed process leaves it behind, so it ages out like the
/// attachment itself.
fn stale_entry_kind(entry: &fs::DirEntry) -> Option<bool> {
    let name = entry.file_name();
    let bytes = name.as_encoded_bytes();
    if bytes.starts_with(b"post-") {
        return Some(true);
    }
    (bytes.starts_with(b"attach-") || bytes.starts_with(b"preview-")).then_some(false)
}

/// Reads entry metadata, logging and returning `None` on failure.
fn entry_metadata(entry: &fs::DirEntry, path: &Path) -> Option<fs::Metadata> {
    match entry.metadata() {
        Ok(metadata) => Some(metadata),
        Err(error) => {
            tracing::error!(
                path = %path.display(),
                error = %error,
                "unable to inspect entry for startup cleanup"
            );
            None
        }
    }
}

/// Checks the entry type its name promises.
fn has_expected_type(metadata: &fs::Metadata, is_post: bool) -> bool {
    if is_post {
        metadata.is_dir()
    } else {
        metadata.is_file()
    }
}

/// Reads the modification time, logging and returning `None` on failure.
fn modified_time(metadata: &fs::Metadata, path: &Path) -> Option<SystemTime> {
    match metadata.modified() {
        Ok(modified) => Some(modified),
        Err(error) => {
            tracing::error!(
                path = %path.display(),
                error = %error,
                "unable to read modification time for startup cleanup"
            );
            None
        }
    }
}

/// Reports whether the entry is older than the cleanup age.
fn is_older_than(now: SystemTime, modified: SystemTime, max_age: Duration) -> bool {
    now.duration_since(modified).is_ok_and(|age| age > max_age)
}

/// Removes the entry, logging and reporting whether it was deleted.
fn remove_entry(path: &Path, is_post: bool) -> bool {
    let removal = if is_post {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match removal {
        Ok(()) => true,
        Err(error) => {
            tracing::error!(
                path = %path.display(),
                error = %error,
                "unable to remove entry during startup cleanup"
            );
            false
        }
    }
}
