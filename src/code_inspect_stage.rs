//! Staged `inspect_code` pipeline: path resolution, blocking read/scan, progress phases.

use crate::chat_stub::TurnProgress;
use crate::code_inspect::{
    COLLECT_LIMIT, InspectOutcome, collect_files, dir_answer, file_answer, read_text,
    relative_path, tree_answer,
};
use crate::code_inspect_path::{InspectTarget, normalize_inspect_path, resolve_inspect_path};
use crate::prelude::*;
use crate::tool_progress;
use tokio::task::spawn_blocking;

/// Character cap for the rejected path echoed in the WARN log.
const REJECTED_PATH_CHARS: usize = 200;

/// Validated target of one inspection before reading or scanning.
enum Target {
    /// One inspectable file inside the snapshot.
    File {
        /// Canonical snapshot root.
        base: PathBuf,
        /// Canonical file path.
        file: PathBuf,
        /// Path relative to the snapshot for progress and links.
        relative: String,
    },
    /// A directory or the repository snapshot.
    Dir {
        /// Canonical snapshot root.
        base: PathBuf,
        /// Directory root to scan.
        root: PathBuf,
        /// Display path or `репозиторий`.
        relative: String,
    },
}

/// Result of resolving the model's path/query before any progress is shown.
enum Resolved {
    /// A target that passed path validation.
    Target(Target),
    /// A validation failure returned without touching progress.
    Error(String),
}

/// Target with its bounded content collected, ready for rendering/search.
enum Prepared {
    /// A single file with its already-read text.
    File {
        /// Canonical snapshot root.
        base: PathBuf,
        /// Canonical file path.
        file: PathBuf,
        /// Path relative to the snapshot for progress.
        relative: String,
        /// File contents already bounded by the size cap.
        text: String,
        /// Search query, empty for a plain read.
        query: String,
    },
    /// A directory or snapshot with its collected file list.
    Dir {
        /// Canonical snapshot root.
        base: PathBuf,
        /// Collected files under the scan root.
        files: Vec<PathBuf>,
        /// Search query, empty for a directory listing.
        query: String,
    },
    /// A failure surfaced before rendering.
    Error(String),
}

/// Resolves the requested path or snapshot without reading file contents.
fn resolve_target(snapshot_base: &Path, query: &str, path: Option<&str>) -> Resolved {
    let Ok(base) = fs::canonicalize(snapshot_base) else {
        tracing::warn!(reason = "snapshot", "code inspection rejected");
        return Resolved::Error("Снимок кода недоступен.".to_owned());
    };
    if let Some(raw_path) = path {
        let normalized_path = normalize_inspect_path(raw_path);
        match resolve_inspect_path(&base, normalized_path) {
            Ok(InspectTarget::File(file_path)) => {
                let relative = relative_path(&base, &file_path);
                return Resolved::Target(Target::File {
                    base,
                    file: file_path,
                    relative,
                });
            }
            Ok(InspectTarget::Dir(dir_path)) => {
                let relative = if dir_path == base {
                    "репозиторий".to_owned()
                } else {
                    relative_path(&base, &dir_path)
                };
                return Resolved::Target(Target::Dir {
                    base,
                    root: dir_path,
                    relative,
                });
            }
            Err(rejection) => {
                let logged = tool_progress::sanitize_fragment(raw_path, REJECTED_PATH_CHARS);
                tracing::warn!(
                    reason = "path",
                    detail = rejection.code(),
                    path = %logged,
                    "code inspection rejected"
                );
                return Resolved::Error(rejection.message());
            }
        }
    }
    if query.is_empty() {
        tracing::debug!(reason = "no_query", "code inspection rejected");
        return Resolved::Error("Укажи query или path.".to_owned());
    }
    let relative = "репозиторий".to_owned();
    Resolved::Target(Target::Dir {
        root: base.clone(),
        base,
        relative,
    })
}

/// Reads a file or collects directory files; the async caller owns progress.
fn prepare_target(target: Target, query: &str) -> Prepared {
    match target {
        Target::File {
            base,
            file,
            relative,
        } => {
            let Some(text) = read_text(&file) else {
                tracing::warn!(reason = "read", "code inspection rejected");
                return Prepared::Error("Файл пуст или слишком большой.".to_owned());
            };
            Prepared::File {
                base,
                file,
                relative,
                text,
                query: query.to_owned(),
            }
        }
        Target::Dir {
            base,
            root,
            relative: _,
        } => {
            let mut files = Vec::new();
            collect_files(&root, &mut files, COLLECT_LIMIT);
            Prepared::Dir {
                base,
                files,
                query: query.to_owned(),
            }
        }
    }
}

/// Finishes one prepared target with the read or search counters.
fn render_prepared(prepared: Prepared, started: time::Instant) -> InspectOutcome {
    match prepared {
        Prepared::Error(text) => InspectOutcome::failure(text),
        Prepared::File {
            base,
            file,
            relative: _,
            text,
            query,
        } => file_answer(&base, &file, &text, &query, started),
        Prepared::Dir { base, files, query } => {
            if query.is_empty() {
                dir_answer(&base, files, started)
            } else {
                tree_answer(&base, files, &query, started)
            }
        }
    }
}

/// Read-only code inspection outcome with its text and real counters.
pub(crate) fn inspect_outcome(
    snapshot_base: &Path,
    raw_query: &str,
    target_path: Option<&str>,
    started: time::Instant,
) -> InspectOutcome {
    let query = raw_query.trim();
    let path = target_path
        .map(str::trim)
        .filter(|candidate| !candidate.is_empty());
    match resolve_target(snapshot_base, query, path) {
        Resolved::Error(text) => InspectOutcome::failure(text),
        Resolved::Target(target) => {
            let prepared = prepare_target(target, query);
            render_prepared(prepared, started)
        }
    }
}

/// Runs one inspection with progress phases published by the async caller
/// around each `spawn_blocking` stage; the blocking closures never see the writer.
pub(crate) async fn inspect_with_progress(
    snapshot_base: &Path,
    raw_query: &str,
    target_path: Option<&str>,
    progress: Option<&TurnProgress>,
) -> String {
    let started = time::Instant::now();
    let query = raw_query.trim().to_owned();
    let path = target_path
        .map(str::trim)
        .filter(|candidate| !candidate.is_empty())
        .map(str::to_owned);
    if progress.is_none() {
        let base = snapshot_base.to_path_buf();
        let raw = raw_query.to_owned();
        return spawn_blocking(move || inspect_outcome(&base, &raw, path.as_deref(), started).text)
            .await
            .unwrap_or_else(|_| "Снимок кода недоступен.".to_owned());
    }
    let resolve_base = snapshot_base.to_path_buf();
    let resolve_query = query.clone();
    let resolved =
        spawn_blocking(move || resolve_target(&resolve_base, &resolve_query, path.as_deref()))
            .await
            .unwrap_or_else(|_| Resolved::Error("Снимок кода недоступен.".to_owned()));
    let target = match resolved {
        Resolved::Target(target) => target,
        Resolved::Error(text) => return text,
    };
    let is_file = matches!(
        target,
        Target::File {
            base: _,
            file: _,
            relative: _
        }
    );
    if let Some(writer) = progress {
        let first = match &target {
            Target::File {
                base: _,
                file: _,
                relative,
            } => format!("📂 Читаю {relative}"),
            Target::Dir {
                base: _,
                root: _,
                relative,
            } => format!("📂 Сканирую {relative}"),
        };
        writer.begin(&first).await;
    }
    let prepare_query = query.clone();
    let prepared = spawn_blocking(move || prepare_target(target, &prepare_query))
        .await
        .unwrap_or_else(|_| Prepared::Error("Снимок кода недоступен.".to_owned()));
    if let Prepared::Error(text) = &prepared {
        return text.clone();
    }
    if !query.is_empty()
        && let Some(writer) = progress
    {
        let bounded = tool_progress::bounded_query(&query);
        let middle = match &prepared {
            Prepared::File {
                base: _,
                file: _,
                relative,
                text: _,
                query: _,
            } => format!("🔎 Ищу «{bounded}» в {relative}"),
            Prepared::Dir {
                base: _,
                files: _,
                query: _,
            } => format!("🔎 Ищу «{bounded}» в файлах"),
            Prepared::Error(_) => String::new(),
        };
        if !middle.is_empty() {
            writer.show(&middle).await;
        }
    }
    let outcome = spawn_blocking(move || render_prepared(prepared, started))
        .await
        .unwrap_or_else(|_| InspectOutcome::failure("Снимок кода недоступен.".to_owned()));
    if let Some(writer) = progress
        && let Some(phase) = outcome.count_phase(is_file, !query.is_empty())
    {
        writer.show(&phase).await;
    }
    outcome.text
}
