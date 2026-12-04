use crate::image_downscale::{jpeg_preview, wait_for_preview};
use crate::prelude::*;
use crate::process::DownloadProcess;
use crate::test_support::ONE_PIXEL_PNG;
use std::process::Command;
use tokio::process::Command as TokioCommand;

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

/// Stops the writer as soon as the preview outgrows the byte cap.
///
/// # Panics
///
/// Panics when the fixture process cannot be spawned or an assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn an_oversized_preview_is_stopped_while_the_writer_runs() {
    if Command::new("sh").arg("-c").arg("exit 0").status().is_err() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("preview.jpg");
    let child = TokioCommand::new("sh")
        .arg("-c")
        .arg("dd if=/dev/zero of=\"$1\" bs=2048 count=1 2>/dev/null; sleep 10")
        .arg("sh")
        .arg(&output)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let mut process = DownloadProcess::new(child).unwrap();
    let deadline = time::Instant::now()
        .checked_add(Duration::from_secs(30))
        .unwrap_or_else(time::Instant::now);
    let started = time::Instant::now();

    let finished = wait_for_preview(&mut process, &output, 1024, deadline).await;

    assert!(!finished, "a preview above the cap must be rejected");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the writer must be stopped mid-write, not waited on"
    );
    process.stop();
    drop(process.wait().await);
}
