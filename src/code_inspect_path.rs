//! Inspect path normalization, allowlist, and snapshot confinement checks.

use crate::prelude::{Path, PathBuf, fs};

/// Directory names never descended into.
pub(crate) const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "self-improve",
    "self_improve",
    "cookies",
    ".secrets",
    "node_modules",
];
/// Extensions eligible for inspection.
const ALLOWED_EXTENSIONS: &[&str] = &[
    "rs", "toml", "md", "py", "yaml", "yml", "json", "sh", "js", "css", "html", "nix",
];
/// Extensionless files eligible for inspection.
const ALLOWED_FILENAMES: &[&str] = &["Dockerfile"];

/// Reports whether `path` is an inspectable text file.
pub(crate) fn allowed(path: &Path) -> bool {
    let named = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| ALLOWED_FILENAMES.contains(&name));
    named
        || path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                ALLOWED_EXTENSIONS
                    .iter()
                    .any(|allowed| extension.eq_ignore_ascii_case(allowed))
            })
}

/// Reports whether a single path component is hidden or skipped.
fn is_skipped_name(name: &str) -> bool {
    name.starts_with('.') || SKIP_DIRS.contains(&name)
}

/// Reports whether the requested lexical path contains a hidden or skipped component.
fn is_skipped_relative(relative: &str) -> bool {
    relative
        .split('/')
        .any(|part| !matches!(part, "" | "." | "..") && is_skipped_name(part))
}

/// Reports whether `..` components climb above the snapshot root.
fn escapes_snapshot(relative: &str) -> bool {
    let mut depth = 0_usize;
    for part in relative.split('/') {
        match part {
            "" | "." => {}
            ".." if depth == 0 => return true,
            ".." => depth = depth.saturating_sub(1),
            _ => depth = depth.saturating_add(1),
        }
    }
    false
}

/// Reports whether `candidate` lies in a hidden or skipped directory.
fn is_skipped_path(base: &Path, candidate: &Path) -> bool {
    candidate.strip_prefix(base).map_or(true, |rel| {
        rel.components()
            .any(|component| component.as_os_str().to_str().is_some_and(is_skipped_name))
    })
}

/// Strips URL fragments, line suffixes, and the config alias from a user path.
pub(crate) fn normalize_inspect_path(relative: &str) -> &str {
    let source = relative.trim();
    if source.split('/').all(|part| part.is_empty() || part == ".") {
        return ".";
    }
    let trimmed = source.trim_start_matches('/').trim_start_matches("./");
    let without_hash = trimmed
        .split_once('#')
        .map_or(trimmed, |(path, _)| path.trim());
    let stripped = match without_hash.rsplit_once(':') {
        Some((path, suffix))
            if !suffix.is_empty()
                && suffix
                    .chars()
                    .all(|ch| ch.is_ascii_digit() || matches!(ch, 'L' | 'l' | '-' | '.')) =>
        {
            path.trim()
        }
        _ => without_hash,
    };
    if stripped == "config.toml" {
        "src/config_sections.rs"
    } else {
        stripped
    }
}

/// Rejection reason for an inspection path.
#[derive(Clone, Copy, Debug)]
pub(crate) enum PathRejection {
    /// The entry does not exist or resolves outside the snapshot.
    NotFound,
    /// A component is hidden or belongs to `SKIP_DIRS`.
    Skipped,
    /// The file type is not on the allowlist.
    UnsupportedExtension,
    /// The entry is neither a regular file nor a directory.
    NotFileOrDir,
}

impl PathRejection {
    /// Stable log field value for the rejection.
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::Skipped => "skipped",
            Self::UnsupportedExtension => "unsupported_extension",
            Self::NotFileOrDir => "not_file_or_dir",
        }
    }

    /// Message returned to the model for the rejection.
    pub(crate) fn message(self) -> String {
        match self {
            Self::NotFound => "Файл не найден или недоступен.".to_owned(),
            Self::Skipped => {
                "Путь в скрытом или пропущенном каталоге недоступен для проверки.".to_owned()
            }
            Self::UnsupportedExtension => format!(
                "Неподдерживаемый тип файла; доступны расширения: {} и файлы: {}.",
                ALLOWED_EXTENSIONS.join(", "),
                ALLOWED_FILENAMES.join(", ")
            ),
            Self::NotFileOrDir => "Путь не является обычным файлом или каталогом.".to_owned(),
        }
    }
}

/// Resolved inspectable path inside the snapshot.
#[derive(Debug)]
pub(crate) enum InspectTarget {
    /// An allowed regular file.
    File(PathBuf),
    /// A non-skipped directory.
    Dir(PathBuf),
}

/// Resolves an already-normalized path with its concrete rejection reason.
///
/// # Errors
///
/// Returns the [`PathRejection`] describing why the path cannot be inspected.
pub(crate) fn resolve_inspect_path(
    base: &Path,
    relative: &str,
) -> Result<InspectTarget, PathRejection> {
    let trimmed = relative.trim().trim_matches('/');
    if trimmed == "." {
        return Ok(InspectTarget::Dir(base.to_path_buf()));
    }
    if trimmed.is_empty() || escapes_snapshot(trimmed) {
        return Err(PathRejection::NotFound);
    }
    if is_skipped_relative(trimmed) {
        return Err(PathRejection::Skipped);
    }
    let Ok(candidate) = fs::canonicalize(base.join(trimmed)) else {
        return Err(PathRejection::NotFound);
    };
    if !candidate.starts_with(base) {
        return Err(PathRejection::NotFound);
    }
    if is_skipped_path(base, &candidate) {
        return Err(PathRejection::Skipped);
    }
    if candidate.is_dir() {
        return Ok(InspectTarget::Dir(candidate));
    }
    if !candidate.is_file() {
        return Err(PathRejection::NotFileOrDir);
    }
    if !allowed(&candidate) {
        return Err(PathRejection::UnsupportedExtension);
    }
    Ok(InspectTarget::File(candidate))
}

/// Resolves `relative` into an inspectable file inside `base`.
pub(crate) fn safe_path(base: &Path, relative: &str) -> Option<PathBuf> {
    match resolve_inspect_path(base, relative) {
        Ok(InspectTarget::File(path)) => Some(path),
        Ok(InspectTarget::Dir(_)) | Err(_) => None,
    }
}
