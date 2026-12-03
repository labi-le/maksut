use crate::*;
#[cfg(unix)]
use std::os::unix::fs::symlink;

/// Selects only regular media confirmed by the manifest, skipping links and
/// partial sidecars.
///
/// # Panics
///
/// Panics when a fixture file cannot be created or the selection counts differ.
#[test]
fn selects_only_confirmed_regular_media_without_symlinks_or_sidecars() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("completed-paths.txt");
    fs::write(dir.path().join("1.jpg"), [1_u8; 3]).unwrap();
    fs::write(dir.path().join("2.mp4"), [2_u8; 4]).unwrap();
    fs::write(dir.path().join("3.mp3"), [3_u8; 5]).unwrap();
    fs::write(dir.path().join("4.jpg.part"), [4_u8; 8]).unwrap();
    fs::write(dir.path().join("5.temp.mp4"), [5_u8; 3]).unwrap();
    #[cfg(unix)]
    symlink(dir.path().join("1.jpg"), dir.path().join("6.jpg")).unwrap();
    fs::write(
        &manifest,
        format!(
            "{}\n{}\n{}\n{}\n{}\n",
            dir.path().join("1.jpg").display(),
            dir.path().join("2.mp4").display(),
            dir.path().join("3.mp3").display(),
            dir.path().join("5.temp.mp4").display(),
            dir.path().join("6.jpg").display()
        ),
    )
    .unwrap();
    let result = select_media(dir.path(), &manifest, 4).unwrap();
    assert_eq!(result.files.len(), 2);
    assert_eq!(result.skipped, 1);
    assert_eq!(result.files[0].kind, MediaKind::Photo);
    assert_eq!(result.files[1].kind, MediaKind::Video);
}

/// Applies the file-count and size limits before handing media to Telegram.
///
/// # Panics
///
/// Panics when a fixture file cannot be created or a limit count differs.
#[test]
fn enforces_file_count_and_size_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("completed-paths.txt");
    let mut paths = String::new();
    for index in 0_i32..12_i32 {
        let path = dir.path().join(format!("{index:02}.jpg"));
        fs::write(&path, [0_u8; 2]).unwrap();
        paths.push_str(&path.display().to_string());
        paths.push('\n');
    }
    fs::write(&manifest, paths).unwrap();
    let result = select_media(dir.path(), &manifest, 2).unwrap();
    assert_eq!(result.files.len(), config().media.max_files);
    assert_eq!(result.skipped, 2);
    assert_eq!(result.limit_skipped, 2);
    assert_eq!(result.size_skipped, 0);
    let limited = select_media(dir.path(), &manifest, 1).unwrap();
    assert!(limited.files.is_empty());
    assert_eq!(limited.skipped, 12);
    assert_eq!(limited.limit_skipped, 0);
    assert_eq!(limited.size_skipped, 12);
}
