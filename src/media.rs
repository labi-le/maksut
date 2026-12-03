use crate::*;
use std::io::{self, ErrorKind};
use tokio::task::spawn_blocking;

/// Media category derived from the file extension.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MediaKind {
    /// Still image.
    Photo,
    /// Playable video.
    Video,
    /// Playable audio.
    Audio,
    /// Anything sent as a document, including formats Telegram will not preview.
    Document,
}

/// Classifies `path` by its extension alone; unknown extensions return `None`
/// so the caller can count them as skipped instead of guessing a kind.
pub(crate) fn media_kind(path: &Path) -> Option<MediaKind> {
    let ext = path.extension()?.to_str()?;
    let kind = if ["jpg", "jpeg", "png"]
        .iter()
        .any(|item| ext.eq_ignore_ascii_case(item))
    {
        Some(MediaKind::Photo)
    } else if ext.eq_ignore_ascii_case("mp4") {
        Some(MediaKind::Video)
    } else if ["mp3", "m4a"]
        .iter()
        .any(|item| ext.eq_ignore_ascii_case(item))
    {
        Some(MediaKind::Audio)
    } else if [
        "webp", "gif", "heic", "heif", "mov", "mkv", "webm", "avi", "ogg", "opus", "wav", "flac",
        "aac", "aiff", "m4v", "3gp",
    ]
    .iter()
    .any(|item| ext.eq_ignore_ascii_case(item))
    {
        Some(MediaKind::Document)
    } else {
        None
    };
    tracing::trace!(
        kind = ?kind,
        extension_len = ext.chars().count(),
        "media kind classified"
    );
    kind
}

/// One finished file selected for upload.
pub(crate) struct MediaFile {
    /// Absolute path inside the download work directory.
    pub path: PathBuf,
    /// Kind used to choose the Telegram media type.
    pub kind: MediaKind,
}

/// Result of one selection pass over a download manifest.
pub(crate) struct Selection {
    /// Files that passed every filter, in manifest order.
    pub files: Vec<MediaFile>,
    /// Files rejected for any reason, summed across the counters below.
    pub skipped: usize,
    /// Files rejected because they exceed `max_bytes`.
    pub size_skipped: usize,
    /// Files dropped only because a configured count cap (`media.max_files` or
    /// the photo caps) was already full.
    pub limit_skipped: usize,
}

/// Reads the `yt-dlp` manifest and keeps only finished regular files that still
/// live directly inside `dir`; a missing manifest means nothing was downloaded.
///
/// # Errors
///
/// Propagates I/O errors from opening the manifest, reading its lines, and
/// canonicalising the directory or candidate paths.
pub(crate) fn select_media(dir: &Path, manifest: &Path, max_bytes: u64) -> io::Result<Selection> {
    let mut selected = Selection {
        files: Vec::new(),
        skipped: 0,
        size_skipped: 0,
        limit_skipped: 0,
    };
    let confirmed = match fs::File::open(manifest) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(selected),
        Err(error) => return Err(error),
    };
    let mut canonical_dir = None;
    for line in BufReader::new(confirmed).lines() {
        let line_text = line?;
        let path = PathBuf::from(line_text.trim_end_matches('\r'));
        // yt-dlp's output template places finished files directly in this work directory.
        if path.parent() != Some(dir)
            || path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains(".temp.mp4"))
            || selected.files.iter().any(|file| file.path == path)
        {
            continue;
        }
        let kind = media_kind(&path);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if metadata.is_symlink() || !metadata.is_file() {
            continue;
        }
        if canonical_dir.is_none() {
            canonical_dir = Some(fs::canonicalize(dir)?);
        }
        if fs::canonicalize(&path)?.parent() != canonical_dir.as_deref() {
            continue;
        }
        let Some(file_kind) = kind else {
            selected.skipped = selected.skipped.saturating_add(1);
            continue;
        };
        if metadata.len() == 0 {
            selected.skipped = selected.skipped.saturating_add(1);
            continue;
        }
        if metadata.len() > max_bytes {
            selected.skipped = selected.skipped.saturating_add(1);
            selected.size_skipped = selected.size_skipped.saturating_add(1);
            continue;
        }
        if selected.files.len() == config().media.max_files {
            selected.skipped = selected.skipped.saturating_add(1);
            selected.limit_skipped = selected.limit_skipped.saturating_add(1);
            continue;
        }
        selected.files.push(MediaFile {
            path,
            kind: file_kind,
        });
    }
    Ok(selected)
}

/// Sums the sizes of regular files directly inside `dir`, ignoring symlinks so
/// repeated scans cannot double-count.
///
/// # Errors
///
/// Propagates I/O errors from reading the directory and statting its entries.
pub(crate) fn disk_usage(dir: &Path) -> io::Result<u64> {
    let mut size = 0_u64;
    for entry in fs::read_dir(dir)? {
        let dir_entry = entry?;
        let metadata = fs::symlink_metadata(dir_entry.path())?;
        if metadata.is_file() {
            size = size.saturating_add(metadata.len());
        }
    }
    Ok(size)
}

/// Runs one directory scan on the blocking pool and maps a task panic to an
/// I/O error instead of unwinding the caller.
///
/// # Errors
///
/// Returns the scan's own I/O error, or a generic error when the blocking task
/// panics or is cancelled.
async fn spawn_blocking_scan<T>(
    task: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T>
where
    T: Send + 'static,
{
    spawn_blocking(task)
        .await
        .unwrap_or_else(|_| Err(io::Error::other("media scan task failed")))
}

/// Blocking-pool wrapper around [`select_media`].
///
/// # Errors
///
/// Returns the same I/O errors as [`select_media`].
pub(crate) async fn select_media_async(
    dir: &Path,
    manifest: &Path,
    max_bytes: u64,
) -> io::Result<Selection> {
    let dir_path = dir.to_path_buf();
    let manifest_path = manifest.to_path_buf();
    spawn_blocking_scan(move || select_media(&dir_path, &manifest_path, max_bytes)).await
}

/// Blocking-pool wrapper around [`disk_usage`].
///
/// # Errors
///
/// Returns the same I/O errors as [`disk_usage`].
pub(crate) async fn disk_usage_async(dir: &Path) -> io::Result<u64> {
    let dir_path = dir.to_path_buf();
    spawn_blocking_scan(move || disk_usage(&dir_path)).await
}
