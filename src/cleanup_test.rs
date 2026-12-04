use crate::*;
use std::fs::OpenOptions;

/// Writes an empty file and backdates its mtime past the cleanup threshold.
///
/// # Panics
///
/// Panics when the fixture file cannot be created or its mtime cannot be set.
fn stale_file(path: &Path) {
    fs::write(path, b"x").unwrap();
    let age = Duration::from_secs(config().cleanup.max_age_secs.saturating_add(60));
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now().checked_sub(age).unwrap())
        .unwrap();
}

/// A killed ffmpeg pass leaves `preview-*` next to the attachment it was built
/// for; startup cleanup removes the stale file and keeps a fresh one.
///
/// # Panics
///
/// Panics when the fixture files cannot be written or an assertion fails.
#[test]
fn stale_preview_files_age_out_but_fresh_ones_stay() {
    let dir = tempfile::tempdir().unwrap();
    let preview = dir.path().join("preview-abc123.jpg");
    let attach = dir.path().join("attach-1-0.jpg");
    let keep = dir.path().join("keep.txt");
    let fresh = dir.path().join("preview-fresh.jpg");
    stale_file(&preview);
    stale_file(&attach);
    stale_file(&keep);
    fs::write(&fresh, b"x").unwrap();

    cleanup_old_downloads(dir.path());

    assert!(!preview.exists());
    assert!(!attach.exists());
    assert!(keep.exists());
    assert!(fresh.exists());
}
