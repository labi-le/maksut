use crate::image_downscale::jpeg_preview;
use crate::prelude::*;
use crate::test_support::ONE_PIXEL_PNG;
use std::process::Command;

/// # Panics
///
/// Panics when any assertion fails or when ffmpeg produces no preview.
#[tokio::test]
async fn downscales_into_a_bounded_jpeg_and_keeps_the_source() {
    if Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_err()
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("wallpaper.png");
    fs::write(&source, ONE_PIXEL_PNG).unwrap();
    let deadline = time::Instant::now()
        .checked_add(Duration::from_secs(10))
        .unwrap_or_else(time::Instant::now);

    let preview = jpeg_preview(&source, 10_000_000, deadline)
        .await
        .expect("ffmpeg must produce a preview");
    let preview_path: &Path = preview.as_ref();
    let bytes = fs::read(preview_path).unwrap();

    assert!(
        bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        "preview must be JPEG"
    );
    assert!(bytes.len() <= 10_000_000);
    assert_eq!(
        fs::read(&source).unwrap(),
        ONE_PIXEL_PNG,
        "the source file must stay untouched"
    );
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[tokio::test]
async fn an_expired_deadline_does_not_spawn_ffmpeg() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("wallpaper.png");
    fs::write(&source, ONE_PIXEL_PNG).unwrap();

    assert!(
        jpeg_preview(&source, 10_000_000, time::Instant::now())
            .await
            .is_none()
    );
}
