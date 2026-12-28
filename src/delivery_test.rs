use crate::attachment_image::{AttachmentOrigin, PreparedAttachment};
use crate::bounded_fetch::Fetched;
use crate::chat_delivery::ReplyAnchor;
use crate::dialogue_action::ActionAnchor;
use crate::feature_support::*;
use crate::fetch_error::{FetchCategory, FetchError};
use crate::research_attachments::ResearchAttachment;
use crate::test_support::*;
use crate::*;

#[cfg(unix)]
use core::fmt::{Result as FmtResult, Write as _};
use core::sync::atomic::{AtomicUsize, Ordering};
use std::process::Command;
use teloxide::types::User;
use tokio::net::TcpListener;
use tokio::sync::Mutex;

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn video_delivery_deletes_only_after_success_and_keeps_the_video_type() {
    let root = tempfile::tempdir().unwrap();
    let fixture = root.path().join("real.webm");
    if Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=32x32:rate=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=1",
            "-t",
            "1",
            "-c:v",
            "libvpx",
            "-c:a",
            "libopus",
            "-y",
        ])
        .arg(&fixture)
        .status()
        .is_ok_and(|status| status.success())
    {
        assert!(fixture.exists());
    }
    let oversized = root.path().join("oversized.mkv");
    if fixture.exists() {
        assert!(
            Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=4000x100:rate=1",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:duration=1",
                    "-t",
                    "1",
                    "-c:v",
                    "mpeg4",
                    "-c:a",
                    "aac",
                    "-y"
                ])
                .arg(&oversized)
                .status()
                .unwrap()
                .success()
        );
    }
    for (extension, contents, video_ok, delete_ok, expect_video, expect_delete) in [
        ("mp4", "video", true, true, true, true),
        ("mp4", "video", false, true, true, false),
        ("webm", "invalid webm", true, true, false, false),
        ("webm", "real webm", true, true, true, true),
        ("mp4", "unsupported pair", true, true, true, false),
        ("mkv", "oversized mkv", true, true, false, false),
        ("mp4", "partial", true, true, true, false),
        ("mp4", "video", true, false, true, true),
    ] {
        if matches!(contents, "real webm" | "oversized mkv") && !fixture.exists() {
            continue;
        }
        let scenario = tempfile::tempdir_in(root.path()).unwrap();
        let script = format!(
            r#"#!/bin/sh
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output) shift; dir=${{1%/*}} ;;
    --print-to-file) shift; shift; manifest=$1 ;;
  esac
  shift
done
{create_file}
printf '%s\n' "$dir/finished.{extension}" > "$manifest"
{manifest_extra}
{exit}
"#,
            create_file = if contents == "real webm" {
                format!("cp '{}' \"$dir/finished.webm\"", fixture.display())
            } else if contents == "oversized mkv" {
                format!("cp '{}' \"$dir/finished.mkv\"", oversized.display())
            } else if contents == "unsupported pair" {
                format!(
                    "cp '{}' \"$dir/finished.mp4\"\nprintf unsupported > \"$dir/finished.flv\"",
                    av_fixture().display()
                )
            } else if extension == "mp4" {
                format!("cp '{}' \"$dir/finished.mp4\"", av_fixture().display())
            } else {
                format!("printf '%s' '{contents}' > \"$dir/finished.{extension}\"")
            },
            manifest_extra = if contents == "unsupported pair" {
                "printf '%s\\n' \"$dir/finished.flv\" >> \"$manifest\""
            } else {
                ""
            },
            exit = if contents == "partial" {
                "exit 9"
            } else {
                "exit 0"
            }
        );
        let mut cfg = fake_settings(scenario.path(), &script).await;
        cfg.max_media_bytes = 1_000_000;
        if !delete_ok {
            set_group_enabled(&cfg.database, ChatId(-100_123), true)
                .await
                .unwrap();
        }
        let (bot, records, server) = recording_bot(video_ok, delete_ok).await;
        let message = serde_json::from_value::<Message>(serde_json::json!({
            "message_id": 73_i32, "date": 1_700_000_000_i32,
            "chat": {"id": if delete_ok { 1_i32 } else { -100_123_i32 },
                "type": if delete_ok { "private" } else { "group" }},
            "from": {"id": 1_i32, "is_bot": false, "first_name": "Owner"},
            "text": "https://youtu.be/abc?a=1&b=2"
        }))
        .unwrap();
        time::timeout(
            Duration::from_secs(15),
            Box::pin(handle_message(bot, message, Arc::new(cfg))),
        )
        .await
        .expect("Bot API interaction stalled")
        .unwrap();
        let requests = records.lock().await;
        assert_eq!(
            requests
                .iter()
                .any(|(path, _)| api_method_is(path, "sendVideo")),
            expect_video
        );
        assert_eq!(
            requests
                .iter()
                .any(|(path, _)| api_method_is(path, "deleteMessage")),
            expect_delete
        );
        assert!(
            !requests
                .iter()
                .any(|(path, _)| api_method_is(path, "sendDocument"))
        );
        if contents == "unsupported pair" {
            assert!(
                requests
                    .iter()
                    .any(|(path, body)| api_method_is(path, "sendMessage")
                        && body.contains("Некоторые файлы пропущены"))
            );
        }
        if contents == "oversized mkv" {
            assert!(
                requests
                    .iter()
                    .any(|(path, body)| api_method_is(path, "sendMessage")
                        && body.contains("Разрешение видео превышает допустимый предел"))
            );
        }
        if expect_video {
            let video = requests
                .iter()
                .find(|(path, _)| api_method_is(path, "sendVideo"))
                .unwrap();
            assert!(video.1.contains("<code>От Owner</code>"));
            assert!(video.1.contains("https://youtu.be/abc?a=1&amp;b=2"));
            if contents == "real webm" {
                assert!(
                    video.1.contains(".mp4"),
                    "converted video upload must be MP4"
                );
            }
            assert!(video.1.contains("HTML"));
        }
        assert!(!requests.iter().any(|(path, body)| {
            api_method_is(path, "sendMessage") && body.contains("can_delete_messages")
        }));
        let messages: Vec<_> = requests
            .iter()
            .filter(|(path, _)| api_method_is(path, "sendMessage"))
            .collect();
        assert_eq!(
            messages.len(),
            usize::from(
                !expect_delete
                    || !video_ok
                    || contents == "unsupported pair"
                    || contents == "partial"
                    || contents == "oversized mkv"
            ),
            "success must be quiet; failures must explain why"
        );
        assert!(!messages
            .iter()
            .any(|(_, body)| body.contains("Отправлено:") || body.contains("Отправлено файлов")));
        if contents == "partial" {
            assert!(messages[0].1.contains("Загрузка завершилась с ошибкой"));
        }
        drop(requests);
        server.abort();
    }
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn metadata_caption_instagram_description_precedes_sender_code_and_preserves_query() {
    let root = tempfile::tempdir().unwrap();
    let url = "https://instagram.com/p/DdwhVt0RuIq/?stkn=one&next=two";
    let (calls, probes) = Box::pin(metadata_caption_recorded_delivery(
        root.path(),
        url,
        CaptionDelivery {
            metadata: serde_json::json!({
                "description": "Какой красивый котик & <милый>",
                "formats": [{"url": "https://example.org/real.mp4"}],
                "thumbnails": []
            }),
            downloaded: (None, None),
            message_text: None,
            sender: serde_json::json!({"id": 1_i32, "is_bot": false, "first_name": "Kitty", "username": "cat_sender"}),
            video_ok: true,
        },
    ))
    .await;
    assert_eq!(probes, 1, "Instagram should fetch post metadata only once");
    assert_eq!(
        metadata_caption_from_video(&calls),
        "Какой красивый котик &amp; &lt;милый&gt;\n<code>От Kitty</code>\n<a href=\"https://instagram.com/p/DdwhVt0RuIq/?stkn=one&amp;next=two\">Ссылка</a>"
    );
    let video_index = calls
        .iter()
        .position(|(path, _)| api_method_is(path, "sendVideo"))
        .unwrap();
    let delete_index = calls
        .iter()
        .position(|(path, _)| api_method_is(path, "deleteMessage"))
        .expect("successful upload deletes source message");
    assert!(
        video_index < delete_index,
        "the source cannot be deleted before video delivery"
    );
    assert!(
        !calls
            .iter()
            .any(|(path, _)| api_method_is(path, "sendDocument"))
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn metadata_caption_youtube_uses_download_description_when_probe_has_no_metadata() {
    let root = tempfile::tempdir().unwrap();
    let (calls, probes) = Box::pin(metadata_caption_recorded_delivery(
        root.path(),
        "https://youtu.be/abc",
        CaptionDelivery {
            metadata: serde_json::json!({"formats": []}),
            downloaded: (None, Some("Видео & <кот>")),
            message_text: None,
            sender: serde_json::json!({"id": 1_i32, "is_bot": false, "first_name": "Kitty", "username": "cat_sender"}),
            video_ok: true,
        },
    ))
    .await;
    assert_eq!(
        probes, 1,
        "YouTube format probe must not be repeated for the description"
    );
    assert_eq!(
        metadata_caption_from_video(&calls),
        "Видео &amp; &lt;кот&gt;\n<code>От Kitty</code>\n<a href=\"https://youtu.be/abc\">Ссылка</a>"
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn metadata_caption_keeps_post_title_before_description() {
    let root = tempfile::tempdir().unwrap();
    let (calls, _) = Box::pin(metadata_caption_recorded_delivery(
        root.path(),
        "https://youtu.be/abc",
        CaptionDelivery {
            metadata: serde_json::json!({"formats": []}),
            downloaded: (Some("Заголовок & <ролик>"), Some("Описание")),
            message_text: None,
            sender: serde_json::json!({"id": 1_i32, "is_bot": false, "first_name": "Kitty"}),
            video_ok: true,
        },
    ))
    .await;
    assert_eq!(
        metadata_caption_from_video(&calls),
        "Заголовок &amp; &lt;ролик&gt;\n\nОписание\n<code>От Kitty</code>\n<a href=\"https://youtu.be/abc\">Ссылка</a>"
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn metadata_caption_ignores_synthesized_placeholder_title() {
    let root = tempfile::tempdir().unwrap();
    let (calls, _) = Box::pin(metadata_caption_recorded_delivery(
        root.path(),
        "https://youtu.be/abc",
        CaptionDelivery {
            metadata: serde_json::json!({"formats": []}),
            downloaded: (Some("Video by someone"), Some("Описание")),
            message_text: None,
            sender: serde_json::json!({"id": 1_i32, "is_bot": false, "first_name": "Kitty"}),
            video_ok: true,
        },
    ))
    .await;
    assert_eq!(
        metadata_caption_from_video(&calls),
        "Описание\n<code>От Kitty</code>\n<a href=\"https://youtu.be/abc\">Ссылка</a>"
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn metadata_caption_does_not_copy_the_sender_text() {
    let root = tempfile::tempdir().unwrap();
    let (calls, _) = Box::pin(metadata_caption_recorded_delivery(
        root.path(),
        "https://youtu.be/abc",
        CaptionDelivery {
            metadata: serde_json::json!({"formats": []}),
            downloaded: (Some("Заголовок"), Some("Описание")),
            message_text: Some("девочка зажигает\nсмотрите до конца https://youtu.be/abc"),
            sender: serde_json::json!({"id": 1_i32, "is_bot": false, "first_name": "Вадик"}),
            video_ok: true,
        },
    ))
    .await;
    assert_eq!(
        metadata_caption_from_video(&calls),
        "Заголовок\n\nОписание\n<code>От Вадик</code>\n<a href=\"https://youtu.be/abc\">Ссылка</a>"
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn metadata_caption_without_description_starts_with_escaped_name_in_code() {
    for description in [None, Some("")] {
        let root = tempfile::tempdir().unwrap();
        let (calls, _) = Box::pin(metadata_caption_recorded_delivery(
            root.path(),
            "https://instagram.com/p/abc/",
            CaptionDelivery {
                metadata: serde_json::json!({"formats": [{"url": "https://example.org/video.mp4"}],
                    "description": description}),
                downloaded: (None, None),
                message_text: None,
                sender: serde_json::json!({"id": 1_i32, "is_bot": false, "first_name": "Alice & <Bob>"}),
                video_ok: true,
            },
        ))
        .await;
        assert_eq!(
            metadata_caption_from_video(&calls),
            "<code>От Alice &amp; &lt;Bob&gt;</code>\n<a href=\"https://instagram.com/p/abc/\">Ссылка</a>"
        );
    }
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn metadata_caption_long_html_and_emoji_remains_within_telegram_utf16_limit() {
    let root = tempfile::tempdir().unwrap();
    let description = "🐈 & <милый> ".repeat(180);
    let (calls, _) = Box::pin(metadata_caption_recorded_delivery(
        root.path(),
        "https://instagram.com/p/abc/",
        CaptionDelivery {
            metadata: serde_json::json!({"formats": [{"url": "https://example.org/video.mp4"}],
                "description": description}),
            downloaded: (None, None),
            message_text: None,
            sender: serde_json::json!({"id": 1_i32, "is_bot": false, "first_name": "Kitty", "username": "cat_sender"}),
            video_ok: true,
        },
    ))
    .await;
    let caption = metadata_caption_from_video(&calls);
    let footer = "\n<code>От Kitty</code>\n<a href=\"https://instagram.com/p/abc/\">Ссылка</a>";
    let text = caption
        .strip_suffix(footer)
        .expect("sender attribution and source link survive truncation");
    assert!(text.starts_with("🐈 &amp; &lt;милый&gt; "), "{text}");
    assert!(
        caption.encode_utf16().count() <= 1024,
        "Telegram caption exceeds 1024 UTF-16 units"
    );
    assert_eq!(
        text.bytes().filter(|byte| *byte == b'&').count(),
        text.matches("&amp;").count() + text.matches("&lt;").count() + text.matches("&gt;").count(),
        "truncation must not split escaped HTML entities"
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn metadata_caption_failed_video_upload_keeps_source_message() {
    let root = tempfile::tempdir().unwrap();
    let (calls, _) = Box::pin(metadata_caption_recorded_delivery(
        root.path(),
        "https://instagram.com/p/abc/",
        CaptionDelivery {
            metadata: serde_json::json!({"formats": [{"url": "https://example.org/video.mp4"}],
                "description": "Описание"}),
            downloaded: (None, None),
            message_text: None,
            sender: serde_json::json!({"id": 1_i32, "is_bot": false, "first_name": "Kitty", "username": "cat_sender"}),
            video_ok: false,
        },
    ))
    .await;
    assert!(
        calls
            .iter()
            .any(|(path, _)| api_method_is(path, "sendVideo"))
    );
    assert!(
        !calls
            .iter()
            .any(|(path, _)| api_method_is(path, "deleteMessage")),
        "an unsuccessful upload must leave the original source link"
    );
}

/// Writes playlist fixture files and returns their descriptions.
///
/// # Panics
///
/// Panics when a path is not valid UTF-8, a row cannot be serialized, or the
/// fixture files cannot be written.
#[cfg(unix)]
fn large_playlist_fixture(root: &Path, work: &Path) -> Vec<String> {
    let descriptions: Vec<_> = (0..config().media.max_files)
        .map(|index| {
            if index == config().media.max_files.saturating_sub(1) {
                "Последний котик".to_owned()
            } else {
                format!("Описание {index} {}", "x".repeat(8192))
            }
        })
        .collect();
    let mut paths = String::new();
    let mut rows = String::new();
    for (index, description) in descriptions.iter().enumerate() {
        let path = work.join(format!("finished-{index}.mp4"));
        let _paths_written: FmtResult = writeln!(paths, "{}", path.display());
        let _rows_written: FmtResult = writeln!(
            rows,
            "{}\t\"\"\t{}",
            serde_json::to_string(path.to_str().unwrap()).unwrap(),
            serde_json::to_string(description).unwrap()
        );
    }
    assert!(
        rows.len() > 64 * 1024,
        "fixture must exceed the former stdout cap"
    );
    fs::write(root.join("paths"), paths).unwrap();
    fs::write(root.join("rows"), rows).unwrap();
    descriptions
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn metadata_caption_large_playlist_keeps_last_video_description_after_64k_stdout() {
    let root = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir_in(root.path()).unwrap();
    let url = allowed_url("https://youtu.be/abc").unwrap();
    let sender = serde_json::from_value::<User>(serde_json::json!({
        "id": 1_i32, "is_bot": false, "first_name": "Kitty", "username": "cat_sender"
    }))
    .unwrap();
    let descriptions = large_playlist_fixture(root.path(), work.path());
    let script = format!(
        r#"#!/bin/sh
# CUSTOM_METADATA
for arg in "$@"; do
  if [ "$arg" = --dump-single-json ]; then
    printf 'probe\n' >> '{0}/probes'
    printf '%s\n' '{{"formats":[]}}'
    exit 0
  fi
done
printf 'download\n' >> '{0}/attempts'
while [ "$#" -gt 0 ]; do
  case "$1" in
    --print-to-file) shift; shift; manifest=$1 ;;
  esac
  shift
done
while IFS= read -r path; do
  printf video > "$path"
  printf '%s\n' "$path" >> "$manifest"
done < '{0}/paths'
cat '{0}/rows'
"#,
        root.path().display()
    );
    let cfg = fake_settings(root.path(), &script).await;
    let result = time::timeout(
        Duration::from_secs(5),
        download_with_timeout(&url, &cfg, work.path(), Duration::from_secs(4)),
    )
    .await
    .expect("large playlist stdout stalled")
    .unwrap();
    assert!(
        result.process_ok,
        "all finished videos should be downloadable"
    );
    assert_eq!(result.selection.files.len(), config().media.max_files);
    assert_eq!(result.selection.skipped, 0);
    assert_eq!(
        fs::read_to_string(root.path().join("probes")).unwrap(),
        "probe\n"
    );
    assert_eq!(
        fs::read_to_string(root.path().join("attempts")).unwrap(),
        "download\n"
    );

    let first_path = &result.selection.files[0].path;
    let first_description = result
        .file_descriptions
        .iter()
        .find(|(path, _)| path == first_path)
        .map(|(_, text)| text.as_str());
    assert_eq!(first_description, Some(descriptions[0].as_str()));
    let first_caption = media_caption(&sender, &url, first_description).unwrap();
    assert!(
        first_caption.starts_with("Описание 0 "),
        "first video lost its description"
    );
    assert!(
        first_caption
            .ends_with("\n<code>От Kitty</code>\n<a href=\"https://youtu.be/abc\">Ссылка</a>")
    );

    let last_path = &result.selection.files[config().media.max_files - 1].path;
    let last_description = result
        .file_descriptions
        .iter()
        .find(|(path, _)| path == last_path)
        .map(|(_, text)| text.as_str());
    assert_eq!(
        last_description,
        Some("Последний котик"),
        "the final video must retain its own after_move description"
    );
    assert_eq!(
        media_caption(&sender, &url, last_description).unwrap(),
        "Последний котик\n<code>От Kitty</code>\n<a href=\"https://youtu.be/abc\">Ссылка</a>"
    );
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn features_albums_preserve_contiguous_compatible_runs_order_and_per_item_captions() {
    let fixture = FeatureFixture::new(
        &[
            "jpg", "mp4", "png", "mp3", "m4a", "webp", "ogg", "jpg", "webp", "mp3",
        ],
        "exit 0",
    )
    .await;
    Box::pin(fixture.send(1, 1, "Alice & <Bob>", LINK)).await;
    let requests = fixture.api.snapshot().await;
    let media: Vec<_> = requests
        .iter()
        .filter(|request| request.is_media())
        .collect();
    assert_eq!(
        media
            .iter()
            .map(|request| request.method.as_str())
            .collect::<Vec<_>>(),
        [
            "sendmediagroup",
            "sendmediagroup",
            "sendmediagroup",
            "sendphoto",
            "senddocument",
            "sendaudio"
        ],
        "compatible adjacent items belong in albums; singleton runs use the correct method"
    );
    let kinds = [
        "photo", "video", "photo", "audio", "audio", "document", "document", "photo", "document",
        "audio",
    ];
    let mut index = 0;
    for request in &media {
        let items = request.media();
        if request.method == "sendmediagroup" {
            assert!((2..=10).contains(&items.len()));
        }
        for item in items {
            assert_eq!(item["type"], kinds[index]);
            let expected = if kinds[index] == "video" {
                fs::read(av_fixture()).unwrap()
            } else {
                format!("asset-{index:02}").into_bytes()
            };
            assert_eq!(
                request.upload(&item).unwrap(),
                expected,
                "publication order changed before delivery"
            );
            assert_eq!(item["parse_mode"], "HTML");
            if item["type"] == "video" {
                assert_eq!(item["supports_streaming"], true);
            }
            let caption = item["caption"].as_str().unwrap();
            assert!(caption.contains(&format!("Post {index} &amp; &lt;source&gt;")));
            assert!(caption.contains("<code>От Alice &amp; &lt;Bob&gt;</code>"));
            assert!(caption.contains(
                "href=\"https://www.youtube.com/playlist?list=features&amp;variant=one\""
            ));
            assert!(
                !caption.contains("tg://")
                    && !caption.contains("never_mention_username")
                    && !caption.contains("Never use surname")
            );
            assert!(caption.encode_utf16().count() <= 1024);
            index += 1;
        }
    }
    assert_eq!(index, kinds.len());
    assert_eq!(
        requests.last().unwrap().method,
        "deletemessage",
        "source is deleted only after all compatible groups and singletons succeed"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.method == "sendmessage")
    );
    feature_silent(&requests);
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn features_shared_caption_is_attached_once_per_album() {
    let fixture = FeatureFixture::new(&["jpg", "jpg", "jpg"], "exit 0").await;
    // A post without its own text (e.g. a TikTok photo set) produces the same
    // attribution caption for every image; Telegram shows album captions per
    // item, so repeating it per image looks like a duplicated message.
    let mut script = feature_script(fixture.root.path(), &["jpg", "jpg", "jpg"], "exit 0");
    for index in 0_i32..3_i32 {
        script = script.replace(
            &serde_json::to_string(&format!("Post {index} & <source>")).unwrap(),
            &serde_json::to_string("Общий текст").unwrap(),
        );
    }
    fs::write(&fixture.cfg.ytdlp_bin, script).unwrap();
    Box::pin(fixture.send(1, 1, "Denis", LINK)).await;
    let requests = fixture.api.snapshot().await;
    let media: Vec<_> = requests
        .iter()
        .filter(|request| request.is_media())
        .collect();
    assert_eq!(media.len(), 1);
    assert_eq!(media[0].method, "sendmediagroup");
    let items = media[0].media();
    assert_eq!(items.len(), 3);
    let caption = items[0]["caption"]
        .as_str()
        .expect("first album item keeps the caption");
    assert!(caption.starts_with("Общий текст"));
    assert!(caption.contains("<code>От Denis</code>"));
    assert_eq!(items[0]["parse_mode"], "HTML");
    for item in &items[1..] {
        assert_eq!(
            item["caption"],
            Value::Null,
            "an identical caption must not repeat per album item"
        );
        assert_eq!(item["parse_mode"], Value::Null);
    }
    assert_eq!(requests.last().unwrap().method, "deletemessage");
    feature_silent(&requests);
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn features_message_with_own_text_keeps_the_source_even_after_full_delivery() {
    let fixture = FeatureFixture::new(&["jpg"], "exit 0").await;
    Box::pin(fixture.send_text(1, 1, "Alice", &format!("смотрите какой котик {LINK}"))).await;
    let requests = fixture.api.snapshot().await;
    assert!(requests.iter().any(FeatureRequest::is_media));
    assert!(
        !requests
            .iter()
            .any(|request| request.method == "deletemessage"),
        "the sender's own words must survive delivery"
    );
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn features_bare_link_message_is_still_deleted_after_full_delivery() {
    let fixture = FeatureFixture::new(&["jpg"], "exit 0").await;
    Box::pin(fixture.send(1, 1, "Alice", LINK)).await;
    let requests = fixture.api.snapshot().await;
    assert_eq!(requests.last().unwrap().method, "deletemessage");
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn features_ten_photos_are_one_album_without_losing_the_last_item() {
    let fixture = FeatureFixture::new(&["jpg"; 10], "exit 0").await;
    Box::pin(fixture.send(1, 1, "Owner", LINK)).await;
    let requests = fixture.api.snapshot().await;
    let media: Vec<_> = requests
        .iter()
        .filter(|request| request.is_media())
        .collect();
    assert_eq!(media.len(), 1, "the Telegram album boundary is ten items");
    assert_eq!(media[0].method, "sendmediagroup");
    let items = media[0].media();
    assert_eq!(items.len(), 10);
    assert_eq!(media[0].upload(&items[9]).unwrap(), b"asset-09");
    assert_eq!(requests.last().unwrap().method, "deletemessage");
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn features_album_rejection_or_network_ambiguity_never_retries_as_singles_or_caches() {
    let mut reasons = Vec::new();
    for (reply, cause, journal_cause) in [
        (
            FeatureReply::reject(&format!(
                "Bad Request: not enough rights to send photos https://evil.invalid/?token={SECRET} Cookie: {SECRET} BOT_TOKEN={SECRET}"
            )),
            &["прав", "rights"][..],
            &["rights", "forbidden", "blocked", "kicked"][..],
        ),
        (
            FeatureReply::reject("Bad Request: file is too big"),
            &["размер", "слишком больш", "size"][..],
            &["size", "large", "big"][..],
        ),
        (
            FeatureReply::rate_limit(),
            &["17", "429", "част", "лимит", "подожд"][..],
            &["429", "rate", "limit"][..],
        ),
        (
            FeatureReply::Disconnect,
            &["сет", "соедин", "связ", "network", "тайм", "врем"][..],
            &["network", "timeout", "connection"][..],
        ),
        (
            FeatureReply::InvalidResponse,
            &["некоррект", "неверн", "ответ", "invalid response"][..],
            &["invalid", "response", "json"][..],
        ),
    ] {
        let fixture = FeatureFixture::new(&["jpg", "png"], "exit 0").await;
        fixture.api.reject_next(reply).await;
        Box::pin(fixture.send(1, 1, "Owner", LINK)).await;
        let requests = fixture.api.snapshot().await;
        let media: Vec<_> = requests
            .iter()
            .filter(|request| request.is_media())
            .collect();
        assert_eq!(
            media.len(),
            1,
            "an ambiguous album must never be resent as individual files"
        );
        assert_eq!(media[0].method, "sendmediagroup");
        feature_retained(&requests);
        let reason = feature_reason(&requests, cause);
        assert!(
            !reasons.contains(&reason),
            "distinct Telegram failure causes must stay distinguishable"
        );
        reasons.push(reason);
        feature_journal_is_safe(&fixture.cfg.database).await;
        feature_journal_cause(&fixture.cfg.database, journal_cause).await;
        let before = fixture.calls();
        fixture.api.clear().await;
        Box::pin(fixture.send(1, 1, "Owner", LINK)).await;
        assert_eq!(
            fixture.calls(),
            before + 1,
            "failed album must not populate the cache"
        );
    }
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn features_incomplete_sources_skipped_files_and_partial_delivery_never_cache_or_delete() {
    for (extensions, tail, reject_second) in [
        (
            vec!["mp4"],
            "printf '%s\\n' 'ERROR: HTTP Error 403' >&2\nexit 9",
            false,
        ),
        (vec!["mp4", "flv"], "exit 0", false),
        (vec!["mp4", "mp3"], "exit 0", true),
    ] {
        let fixture = FeatureFixture::new(&extensions, tail).await;
        if reject_second {
            fixture.api.reject_next(FeatureReply::MissingIds).await;
            fixture
                .api
                .reject_next(FeatureReply::reject(
                    "Bad Request: not enough rights to send messages",
                ))
                .await;
            fixture
                .api
                .reject_next(FeatureReply::reject(
                    "Bad Request: not enough rights to send messages",
                ))
                .await;
        }
        Box::pin(fixture.send(1, 1, "Owner", LINK)).await;
        let requests = fixture.api.snapshot().await;
        feature_retained(&requests);
        assert!(
            requests.iter().any(FeatureRequest::is_media),
            "finished source items should still deliver"
        );
        feature_silent(&requests);
        let calls = fixture.calls();
        fixture.api.clear().await;
        Box::pin(fixture.send(1, 1, "Second try", LINK)).await;
        assert_eq!(
            fixture.calls(),
            calls + 1,
            "incomplete source/delivery cannot cache its successful subset"
        );
    }
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn features_single_photo_and_audio_document_fallback_cache_the_actual_delivered_type() {
    for extension in ["jpg", "mp3"] {
        let fixture = FeatureFixture::new(&[extension], "exit 0").await;
        fixture
            .api
            .reject_next(FeatureReply::reject(
                "Bad Request: invalid media content type",
            ))
            .await;
        Box::pin(fixture.send(1, 1, "Original", LINK)).await;
        let requests = fixture.api.snapshot().await;
        let media: Vec<_> = requests
            .iter()
            .filter(|request| request.is_media())
            .collect();
        assert_eq!(
            media.len(),
            2,
            "single photo/audio upload keeps the existing document fallback"
        );
        assert_eq!(media[1].method, "senddocument");
        assert_eq!(requests.last().unwrap().method, "deletemessage");
        feature_silent(&requests);
        let recent = load_memory(&fixture.cfg.database, ChatId(1), 999)
            .await
            .unwrap();
        assert!(
            recent.iter().any(|message| message.role == "assistant"
                && message
                    .text
                    .contains("[отправил файл по ссылке https://www.youtube.com/playlist]")),
            "delivered media must be recorded in chat_messages so follow-up chat knows what was sent: {:?}",
            recent
                .iter()
                .map(|message| &message.text)
                .collect::<Vec<_>>()
        );
        let calls = fixture.calls();
        fixture.api.clear().await;
        Box::pin(fixture.send(1, 1, "Current", LINK)).await;
        assert_eq!(
            fixture.calls(),
            calls,
            "the document fallback response ID is reusable"
        );
        let cached_requests = fixture.api.snapshot().await;
        let cached_media: Vec<_> = cached_requests
            .iter()
            .filter(|request| request.is_media())
            .collect();
        assert_eq!(cached_media.len(), 1);
        assert_eq!(
            cached_media[0].method, "senddocument",
            "cached fallback ID must never be recast as photo/audio"
        );
        assert_eq!(cached_media[0].uploads, Vec::new());
        assert_eq!(cached_media[0].media()[0]["media"], "features-document-1");
        assert!(
            cached_media[0].media()[0]["caption"]
                .as_str()
                .unwrap()
                .contains("<code>От Current</code>")
        );
        feature_silent(&cached_requests);
    }
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn features_single_video_retries_once_after_a_network_error() {
    let fixture = FeatureFixture::new(&["mp4"], "exit 0").await;
    fixture.api.reject_next(FeatureReply::Disconnect).await;
    Box::pin(fixture.send(1, 1, "Original", LINK)).await;
    let requests = fixture.api.snapshot().await;
    let media: Vec<_> = requests
        .iter()
        .filter(|request| request.is_media())
        .collect();
    assert_eq!(media.len(), 2, "the failed video upload is retried once");
    assert!(
        media.iter().all(|request| request.method == "sendvideo"),
        "a successful retry must stay a video, not a document"
    );
    assert_eq!(
        requests.last().unwrap().method,
        "deletemessage",
        "the source is deleted only after the retry delivered the video"
    );
    feature_silent(&requests);
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn features_single_video_network_failure_falls_back_to_document() {
    let fixture = FeatureFixture::new(&["mp4"], "exit 0").await;
    fixture.api.reject_next(FeatureReply::Disconnect).await;
    fixture.api.reject_next(FeatureReply::Disconnect).await;
    Box::pin(fixture.send(1, 1, "Original", LINK)).await;
    let requests = fixture.api.snapshot().await;
    let media: Vec<_> = requests
        .iter()
        .filter(|request| request.is_media())
        .collect();
    assert_eq!(
        media
            .iter()
            .map(|request| request.method.as_str())
            .collect::<Vec<_>>(),
        ["sendvideo", "sendvideo", "senddocument"],
        "a persistent upload failure must not lose the downloaded video"
    );
    assert_eq!(requests.last().unwrap().method, "deletemessage");
    feature_silent(&requests);
    let recent = load_memory(&fixture.cfg.database, ChatId(1), 999)
        .await
        .unwrap();
    assert!(
        recent.iter().any(|message| message.role == "assistant"
            && message
                .text
                .contains("[отправил файл по ссылке https://www.youtube.com/playlist]")),
        "the document fallback must be recorded as a delivered file"
    );
    let calls = fixture.calls();
    fixture.api.clear().await;
    Box::pin(fixture.send(1, 1, "Current", LINK)).await;
    assert_eq!(
        fixture.calls(),
        calls,
        "the fallback document file_id must be reusable"
    );
    let cached_requests = fixture.api.snapshot().await;
    let cached_media: Vec<_> = cached_requests
        .iter()
        .filter(|request| request.is_media())
        .collect();
    assert_eq!(cached_media.len(), 1);
    assert_eq!(
        cached_media[0].method, "senddocument",
        "a cached fallback must never be recast as a video"
    );
    assert_eq!(cached_media[0].uploads, Vec::new());
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn features_cached_video_network_error_is_not_retried() {
    let fixture = FeatureFixture::new(&["mp4"], "exit 0").await;
    Box::pin(fixture.send(1, 1, "First", LINK)).await;
    fixture.api.clear().await;
    fixture.api.reject_next(FeatureReply::Disconnect).await;
    Box::pin(fixture.send(1, 1, "Second", LINK)).await;
    let requests = fixture.api.snapshot().await;
    let media: Vec<_> = requests
        .iter()
        .filter(|request| request.is_media())
        .collect();
    assert_eq!(
        media.len(),
        1,
        "a cached file_id network error must not be retried"
    );
    assert_eq!(media[0].method, "sendvideo");
    assert!(media[0].uploads.is_empty(), "a cache hit uploads no bytes");
    feature_retained(&requests);
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn features_preparation_failures_are_excluded_before_album_selection_without_caching_subset()
{
    let fixture = FeatureFixture::new(&["jpg", "webm", "png"], "exit 0").await;
    Box::pin(fixture.send(1, 1, "Owner", LINK)).await;
    let requests = fixture.api.snapshot().await;
    let media: Vec<_> = requests
        .iter()
        .filter(|request| request.is_media())
        .collect();
    assert_eq!(
        media.len(),
        1,
        "failed conversion must be removed before compatible runs are formed"
    );
    assert_eq!(media[0].method, "sendmediagroup");
    let items = media[0].media();
    assert_eq!(items.len(), 2);
    assert_eq!(media[0].upload(&items[0]).unwrap(), b"asset-00");
    assert_eq!(media[0].upload(&items[1]).unwrap(), b"asset-02");
    feature_retained(&requests);
    feature_silent(&requests);
    let calls = fixture.calls();
    fixture.api.clear().await;
    Box::pin(fixture.send(1, 1, "Owner", LINK)).await;
    assert_eq!(
        fixture.calls(),
        calls + 1,
        "prepared subset must not become a complete cached publication"
    );
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn telegram_bot_client_drops_idle_pooled_socket_after_idle_timeout() {
    assert!(
        Duration::from_secs(config().telegram.pool_idle_timeout_secs) <= Duration::from_secs(30),
        "idle timeout must expire pooled Bot API sockets before proxy tunnels drop them"
    );
    assert!(
        Duration::from_secs(config().telegram.tcp_keepalive_secs) <= Duration::from_secs(30),
        "TCP keepalive must probe Bot API sockets before proxy tunnels drop them"
    );
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&accepted);
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _: usize = counter.fetch_add(1, Ordering::SeqCst);
        drop(read_bot_api_request(&mut stream).await);
        let body = r#"{"ok":true,"result":{"id":1,"is_bot":true,"first_name":"Maksut","username":"MyBot","can_join_groups":true,"can_read_all_group_messages":true,"supports_inline_queries":false,"can_connect_to_business":false,"has_main_web_app":false,"has_topics_enabled":false,"allows_users_to_create_topics":false}}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(reply.as_bytes()).await.unwrap();
    });
    let bot = telegram_bot("123:test-token".into())
        .expect("Bot client builds")
        .set_api_url(Url::parse(&format!("http://{addr}/")).unwrap());
    let me = bot.get_me().await.expect("get_me succeeds over Bot client");
    assert_eq!(me.user.username.as_deref(), Some("MyBot"));
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
    server.abort();
    let retry_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let retry_addr = retry_listener.local_addr().unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let retry_counter = Arc::clone(&attempts);
    let retry_server = tokio::spawn(async move {
        for attempt in 0_i32..2_i32 {
            let (mut stream, _) = retry_listener.accept().await.unwrap();
            let _: usize = retry_counter.fetch_add(1, Ordering::SeqCst);
            drop(read_bot_api_request(&mut stream).await);
            if attempt == 0_i32 {
                drop(stream);
                continue;
            }
            let body = r#"{"ok":true,"result":{"message_id":99,"date":1700000000,"chat":{"id":1,"type":"private"},"text":"ok"}}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    let retry_bot = telegram_bot("123:test-token".into())
        .expect("Bot client builds")
        .set_api_url(Url::parse(&format!("http://{retry_addr}/")).unwrap());
    assert!(
        rich_message::send_quiet_message(&retry_bot, ChatId(1), "warning").await,
        "send_quiet_message must retry once after a transient Bot API disconnect"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    retry_server.abort();
}

/// # Panics
///
/// Panics when the test client cannot be built.
#[cfg(unix)]
fn timeout_bot(address: SocketAddr, timeout: Duration) -> Bot {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .expect("test Bot client");
    Bot::with_client("123:timeout-token", client)
        .set_api_url(Url::parse(&format!("http://{address}/")).unwrap())
}

/// Accepts requests, records the method, and never answers, so every call ends
/// in the client timeout.
/// # Panics
///
/// Panics when the listener cannot bind.
#[cfg(unix)]
async fn hanging_telegram_api(timeout: Duration) -> (Bot, Arc<Mutex<Vec<String>>>, JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let methods = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&methods);
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let recorder = Arc::clone(&record);
            drop(tokio::spawn(async move {
                let (head, _) = read_bot_api_request(&mut stream).await;
                let method = head
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                recorder.lock().await.push(method);
                time::sleep(Duration::from_secs(60)).await;
            }));
        }
    });
    (timeout_bot(address, timeout), methods, server)
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn delivery_timeout_is_not_retried() {
    let (bot, methods, server) = hanging_telegram_api(Duration::from_millis(300)).await;
    assert!(!rich_message::send_quiet_message(&bot, ChatId(1), "warning").await);
    assert_eq!(
        methods.lock().await.as_slice(),
        ["sendmessage"],
        "a timed-out send is ambiguous and must not be replayed"
    );
    server.abort();
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn delivery_retry_after_retries_once() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            drop(read_bot_api_request(&mut stream).await);
            let attempt = counter.fetch_add(1, Ordering::SeqCst);
            let body = if attempt == 0 {
                r#"{"ok":false,"error_code":429,"description":"Too Many Requests: retry after 1","parameters":{"retry_after":1}}"#
            } else {
                r#"{"ok":true,"result":{"message_id":99,"date":1700000000,"chat":{"id":1,"type":"private"}}}"#
            };
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(headers.as_bytes()).await.unwrap();
        }
    });
    let bot = timeout_bot(address, Duration::from_secs(5));
    assert!(rich_message::send_quiet_message(&bot, ChatId(1), "warning").await);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "a rate-limited send retries once after the pause"
    );
    server.abort();
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn rich_response_loss_does_not_fall_back_to_plain_text() {
    let (bot, methods, server) = hanging_telegram_api(Duration::from_millis(300)).await;
    let reply = ChatReply {
        text: "а".repeat(5000),
        proposed_feature: true,
        ..Default::default()
    };
    let delivered = rich_message::deliver_reply_text_with_receipt(
        &bot,
        ChatId(1),
        rich_message::ReplyOptions {
            reply_to: Some(MessageId(7)),
            allow_missing: true,
            thread_id: None,
            publish: true,
        },
        "привет",
        false,
        None,
        &reply,
    )
    .await
    .0;
    assert_eq!(delivered.first, None);
    assert!(!delivered.complete);
    assert_eq!(
        methods.lock().await.as_slice(),
        ["sendrichmessage"],
        "a lost rich response must not become a plain send"
    );
    server.abort();
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn video_upload_timeout_does_not_fall_back_to_document() {
    let (bot, methods, server) = hanging_telegram_api(Duration::from_millis(300)).await;
    let result = send_single_media_to(
        DeliveryTarget {
            bot: &bot,
            chat_id: ChatId(1),
            thread_id: None,
            reply_to: None,
            allow_missing: false,
        },
        InputFile::memory(vec![0_u8; 32]),
        MediaKind::Video,
        "caption",
        SendPolicy {
            max_bytes: 1_000_000,
            allow_document_fallback: true,
            allow_retry: true,
            deadline: time::Instant::now() + Duration::from_secs(30),
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(
        methods.lock().await.as_slice(),
        ["sendvideo"],
        "a timed-out upload is ambiguous and must not be resent as a document"
    );
    server.abort();
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn research_attachment_markup_is_rejected_before_upload() {
    assert!(attachment_send::reject_markup("text/html; charset=UTF-8").is_err());
    assert!(attachment_send::reject_markup("application/xhtml+xml").is_err());
    assert!(attachment_send::reject_markup("text/plain").is_err());
    attachment_send::reject_markup("application/x-bittorrent").unwrap();
    attachment_send::reject_markup("application/octet-stream").unwrap();
    attachment_send::reject_markup("").unwrap();
}

fn planned_attachment(url: &str, filename: &str) -> ResearchAttachment {
    ResearchAttachment {
        url: url.to_owned(),
        filename: filename.to_owned(),
        prepared: None,
    }
}

fn fetched_image(body: Vec<u8>, content_type: &str, host: &str, path: &str) -> Fetched {
    Fetched {
        body,
        content_type: content_type.to_owned(),
        host: Some(host.to_owned()),
        path: Some(path.to_owned()),
    }
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn prepared_attachment_resolves_without_the_network() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("attach-1-0-cat.jpg");
    fs::write(&path, [0xFF, 0xD8, 0xFF]).unwrap();
    let attachment = ResearchAttachment {
        url: "https://cdn.example.com/cat.jpg".to_owned(),
        filename: "cat.jpg".to_owned(),
        prepared: Some(PreparedAttachment {
            path: path.clone(),
            kind: MediaKind::Photo,
            filename: "cat.jpg".to_owned(),
            host: Some("cdn.example.com".to_owned()),
            url_path: Some("/cat.jpg".to_owned()),
            bytes: 3,
            origin: AttachmentOrigin::Direct,
        }),
    };
    // An exhausted mock fails every call, so a resolve that succeeds proves the
    // fetcher was never consulted.
    let fetcher = MockAttachmentFetcher::new();
    let resolved =
        match attachment_send::resolve_attachment(root.path(), 0, &attachment, &fetcher).await {
            Ok(resolved) => resolved,
            Err(failure) => panic!("prepared attachment hit the network: {}", failure.category),
        };
    assert_eq!(fetcher.calls(), 0);
    assert_eq!(resolved.path, path);
    assert_eq!(resolved.kind, MediaKind::Photo);
    assert_eq!(resolved.filename, "cat.jpg");
    assert_eq!(resolved.host.as_deref(), Some("cdn.example.com"));
    assert_eq!(resolved.url_path.as_deref(), Some("/cat.jpg"));
    assert_eq!(resolved.bytes, Some(3));
    assert_eq!(resolved.source, "prepared");
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn a_page_preview_resolves_with_the_preview_name() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("attach-1-0.png");
    fs::write(&path, [0x89, b'P', b'N', b'G']).unwrap();
    let attachment = ResearchAttachment {
        url: "https://github.com/labi-le/nixos/blob/main/assets/wallpaper.jpg".to_owned(),
        filename: "wallpaper.jpg".to_owned(),
        prepared: Some(PreparedAttachment {
            path: path.clone(),
            kind: MediaKind::Photo,
            filename: "attach-1-0.png".to_owned(),
            host: Some("github.com".to_owned()),
            url_path: Some("/preview.png".to_owned()),
            bytes: 4,
            origin: AttachmentOrigin::Page,
        }),
    };
    let fetcher = MockAttachmentFetcher::new();
    let resolved =
        match attachment_send::resolve_attachment(root.path(), 0, &attachment, &fetcher).await {
            Ok(resolved) => resolved,
            Err(failure) => panic!("page preview failed to resolve: {}", failure.category),
        };
    assert_eq!(fetcher.calls(), 0);
    assert_eq!(resolved.path, path);
    assert_eq!(resolved.filename, "preview-wallpaper.png");
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn an_oversized_photo_is_delivered_as_a_document() {
    use crate::attachment_send::delivery_kind;
    assert_eq!(
        delivery_kind(MediaKind::Photo, Some(10_000_001)),
        MediaKind::Document
    );
    assert_eq!(
        delivery_kind(MediaKind::Photo, Some(10_000_000)),
        MediaKind::Photo
    );
    assert_eq!(delivery_kind(MediaKind::Photo, None), MediaKind::Photo);
    assert_eq!(
        delivery_kind(MediaKind::Video, Some(20_000_000)),
        MediaKind::Video
    );
}

/// # Panics
///
/// Panics when a permanent attachment rejection is not reported as such.
#[tokio::test]
async fn attachment_send_reports_permanent_chat_failure() {
    let api = FeatureApi::new().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("attach-doc.bin");
    fs::write(&path, b"payload").unwrap();
    let attachments = vec![ResearchAttachment {
        url: "https://cdn.example.com/document.bin".to_owned(),
        filename: "document.bin".to_owned(),
        prepared: Some(PreparedAttachment {
            path,
            kind: MediaKind::Document,
            filename: "attach-doc.bin".to_owned(),
            host: Some("cdn.example.com".to_owned()),
            url_path: Some("/document.bin".to_owned()),
            bytes: 7_u64,
            origin: AttachmentOrigin::Direct,
        }),
    }];
    let fetcher = MockAttachmentFetcher::new();
    api.reject_next(FeatureReply::reject(
        "Bad Request: not enough rights to send messages",
    ))
    .await;

    let report = attachment_send::send(&api.bot, ChatId(1), &attachments, &fetcher).await;

    assert_eq!(report.sent, 0);
    assert_eq!(report.failed, 1);
    assert!(report.permanent_failure);
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn a_large_prepared_photo_is_uploaded_as_a_document() {
    let api = FeatureApi::new().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("attach-photo.png");
    fs::write(&path, ONE_PIXEL_PNG).unwrap();
    let attachments = vec![ResearchAttachment {
        url: "https://cdn.example.com/wallpaper.jpg".to_owned(),
        filename: "wallpaper.jpg".to_owned(),
        prepared: Some(PreparedAttachment {
            path,
            kind: MediaKind::Photo,
            filename: "attach-photo.png".to_owned(),
            host: Some("cdn.example.com".to_owned()),
            url_path: Some("/wallpaper.jpg".to_owned()),
            bytes: 10_000_001,
            origin: AttachmentOrigin::Direct,
        }),
    }];
    let fetcher = MockAttachmentFetcher::new();

    let report = attachment_send::send(&api.bot, ChatId(1), &attachments, &fetcher).await;

    assert_eq!((report.sent, report.failed), (1, 0));
    let requests = api.requests.lock().await;
    assert!(
        !requests.iter().any(|request| request.method == "sendphoto"),
        "a photo over the Bot API cap must not be uploaded as a photo"
    );
    let upload = requests
        .iter()
        .find(|request| request.method == "senddocument")
        .expect("the oversized picture must be sent as a document");
    let media = upload.media();
    let bytes = upload
        .upload(&media[0])
        .expect("document upload bytes")
        .to_vec();
    drop(requests);
    assert_eq!(
        bytes, ONE_PIXEL_PNG,
        "the document must carry the original bytes, not a downscale"
    );
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn unprepared_photo_is_fetched_into_a_temp_file() {
    let root = tempfile::tempdir().unwrap();
    let fetcher = MockAttachmentFetcher::new();
    let image = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    fetcher.push(Ok(fetched_image(
        image.clone(),
        "image/png",
        "cdn.example.com",
        "/cat.png",
    )));
    let attachment = planned_attachment("https://cdn.example.com/cat.png?token=secret", "cat.png");
    let resolved =
        match attachment_send::resolve_attachment(root.path(), 0, &attachment, &fetcher).await {
            Ok(resolved) => resolved,
            Err(failure) => panic!("preparing a photo failed: {}", failure.category),
        };
    assert_eq!(fetcher.calls(), 1);
    assert_eq!(resolved.source, "delivery");
    assert_eq!(resolved.filename, "cat.png");
    assert_eq!(resolved.kind, MediaKind::Photo);
    assert!(resolved.path.starts_with(root.path()));
    assert_eq!(fs::read(&resolved.path).unwrap(), image);
    assert_eq!(resolved.host.as_deref(), Some("cdn.example.com"));
    assert_eq!(resolved.url_path.as_deref(), Some("/cat.png"));
    assert_eq!(
        resolved.bytes,
        Some(u64::try_from(image.len()).unwrap_or(u64::MAX))
    );
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn throttled_photo_fails_without_leaving_a_file() {
    let root = tempfile::tempdir().unwrap();
    let fetcher = MockAttachmentFetcher::new();
    fetcher.push(Err(FetchError {
        category: FetchCategory::Http,
        status: Some(429),
        host: Some("cdn.example.com".to_owned()),
        path: Some("/cat.jpg".to_owned()),
        message: "слишком много запросов".to_owned(),
        retry_after: None,
    }));
    let attachment = planned_attachment("https://cdn.example.com/cat.jpg", "cat.jpg");
    let result = attachment_send::resolve_attachment(root.path(), 0, &attachment, &fetcher).await;
    let Err(failure) = result else {
        panic!("a throttled photo must not resolve to a file");
    };
    assert_eq!(fetcher.calls(), 1, "retry lives in bounded_fetch");
    assert_eq!(failure.stage, "fetch");
    assert_eq!(failure.category, "fetch");
    assert_eq!(failure.status, Some(429));
    assert_ne!(failure.reason, "");
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn a_video_retry_must_fit_the_media_deadline() {
    let fixture = FeatureFixture::new(&["mp4"], "exit 0").await;
    fixture.api.reject_next(FeatureReply::Disconnect).await;
    let result = send_single_media_to(
        DeliveryTarget {
            bot: &fixture.api.bot,
            chat_id: ChatId(1),
            thread_id: None,
            reply_to: None,
            allow_missing: false,
        },
        InputFile::memory(vec![0_u8; 32]),
        MediaKind::Video,
        "caption",
        SendPolicy {
            max_bytes: 1_000_000,
            allow_document_fallback: false,
            allow_retry: true,
            deadline: time::Instant::now() + Duration::from_millis(1),
        },
    )
    .await;
    assert!(result.is_err());
    let requests = fixture.api.snapshot().await;
    let media_count = requests.iter().filter(|request| request.is_media()).count();
    assert_eq!(
        media_count, 1,
        "the 200 ms backoff cannot fit a 1 ms media deadline"
    );
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn media_delivery_records_telegram_parent_trigger_and_topic() {
    let (_dir, pool) = test_pool().await;
    let sent: Message = serde_json::from_value(serde_json::json!({
        "message_id": 501_i64,
        "date": 1_700_000_000_i64,
        "chat": {"id": -100_555_i64, "type": "supergroup"},
        "photo": [{
            "file_id": "photo-file",
            "file_unique_id": "photo-unique",
            "width": 32_i64,
            "height": 32_i64
        }],
        "caption": "описание",
        "reply_to_message": {
            "message_id": 70_i64,
            "date": 1_700_000_000_i64,
            "chat": {"id": -100_555_i64, "type": "supergroup"},
            "from": {"id": 2_i64, "is_bot": false, "first_name": "Member"},
            "text": "исходное"
        }
    }))
    .unwrap();
    let mut report = DeliveryReport::new();
    report.push(ChatId(-100_555), MediaKind::Photo, &sent, Some("описание"));
    let url = Url::parse("https://example.com/post?token=secret#fragment").unwrap();
    record_media_delivery(&pool, ChatId(-100_555), &url, &report, Some(73), Some(55)).await;
    let stored: (
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        i64,
        String,
    ) = sqlx::query_as(
        "SELECT message_id, reply_to_message_id, trigger_message_id, thread_id, flags, text \
             FROM chat_messages WHERE chat_id = ? AND role = 'assistant' ORDER BY id DESC LIMIT 1",
    )
    .bind(-100_555_i64)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored.0, Some(501));
    assert_eq!(stored.1, Some(70), "Telegram-confirmed parent is stored");
    assert_eq!(
        stored.2,
        Some(73),
        "interactive trigger is stored separately"
    );
    assert_eq!(stored.3, Some(55));
    assert_eq!(stored.4, 0);
    assert_eq!(
        stored.5,
        "[отправил фото по ссылке https://example.com/post]"
    );
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn forum_link_delivery_keeps_topic_and_records_interactive_trigger() {
    let fixture = FeatureFixture::new(&["jpg"], "exit 0").await;
    let chat = ChatId(-100_555);
    set_group_enabled(&fixture.cfg.database, chat, true)
        .await
        .unwrap();
    let message: Message = serde_json::from_value(serde_json::json!({
        "message_id": 73_i64,
        "date": 1_700_000_000_i64,
        "chat": {"id": chat.0, "type": "supergroup"},
        "is_topic_message": true,
        "message_thread_id": 77_i64,
        "from": {"id": 1_i64, "is_bot": false, "first_name": "Owner"},
        "text": LINK
    }))
    .unwrap();
    time::timeout(
        Duration::from_secs(15),
        Box::pin(handle_message(
            fixture.api.bot.clone(),
            message,
            Arc::clone(&fixture.cfg),
        )),
    )
    .await
    .expect("media handler stalled")
    .unwrap();
    let requests = fixture.api.snapshot().await;
    let media = requests
        .iter()
        .find(|request| request.is_media())
        .expect("media must be delivered");
    assert_eq!(media.fields["message_thread_id"], serde_json::json!(77));
    let stored: (
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        i64,
        String,
    ) = sqlx::query_as(
        "SELECT message_id, reply_to_message_id, trigger_message_id, thread_id, flags, text \
             FROM chat_messages WHERE chat_id = ? AND role = 'assistant' ORDER BY id DESC LIMIT 1",
    )
    .bind(chat.0)
    .fetch_one(&fixture.cfg.database)
    .await
    .unwrap();
    assert_eq!(stored.0, Some(101_i64));
    assert_eq!(stored.1, None);
    assert_eq!(stored.2, Some(73_i64));
    assert_eq!(stored.3, Some(77_i64));
    assert_eq!(stored.4, 0);
    assert_eq!(
        stored.5,
        "[отправил фото по ссылке https://www.youtube.com/playlist]"
    );
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn forum_album_delivery_keeps_topic_and_first_message_identity() {
    let fixture = FeatureFixture::new(&["jpg", "jpg"], "exit 0").await;
    let chat = ChatId(-100_555);
    set_group_enabled(&fixture.cfg.database, chat, true)
        .await
        .unwrap();
    let message: Message = serde_json::from_value(serde_json::json!({
        "message_id": 73_i64,
        "date": 1_700_000_000_i64,
        "chat": {"id": chat.0, "type": "supergroup"},
        "is_topic_message": true,
        "message_thread_id": 77_i64,
        "from": {"id": 1_i64, "is_bot": false, "first_name": "Owner"},
        "text": LINK
    }))
    .unwrap();
    time::timeout(
        Duration::from_secs(15),
        Box::pin(handle_message(
            fixture.api.bot.clone(),
            message,
            Arc::clone(&fixture.cfg),
        )),
    )
    .await
    .expect("media handler stalled")
    .unwrap();
    let requests = fixture.api.snapshot().await;
    let album = requests
        .iter()
        .find(|request| request.method == "sendmediagroup")
        .expect("multiple photos must be sent as an album");
    assert_eq!(album.fields["message_thread_id"], serde_json::json!(77));
    let stored: (
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        i64,
        String,
    ) = sqlx::query_as(
        "SELECT message_id, reply_to_message_id, trigger_message_id, thread_id, flags, text \
             FROM chat_messages WHERE chat_id = ? AND role = 'assistant' ORDER BY id DESC LIMIT 1",
    )
    .bind(chat.0)
    .fetch_one(&fixture.cfg.database)
    .await
    .unwrap();
    assert_eq!(stored.0, Some(101_i64));
    assert_eq!(stored.1, None);
    assert_eq!(stored.2, Some(73_i64));
    assert_eq!(stored.3, Some(77_i64));
    assert_eq!(stored.4, 0);
    assert_eq!(
        stored.5,
        "[отправил фото (2 шт.) по ссылке https://www.youtube.com/playlist]"
    );
}

async fn insert_anchor_row(
    pool: &SqlitePool,
    chat_id: i64,
    message_id: i32,
    thread_id: Option<i32>,
) -> i64 {
    let result = sqlx::query(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at, thread_id) \
         VALUES (?, 2, 'Участник', 'user', ?, ?, 0, 1_700_000_000, NULL, ?)",
    )
    .bind(chat_id)
    .bind("старая реплика")
    .bind(i64::from(message_id))
    .bind(thread_id)
    .execute(pool)
    .await
    .unwrap();
    result.last_insert_rowid()
}

fn topic_message(chat_id: i64, message_id: i32, topic: Option<i32>) -> Message {
    let mut payload = serde_json::json!({
        "message_id": message_id,
        "date": 1_700_000_000_i64,
        "chat": {"id": chat_id, "type": "supergroup"},
        "from": {"id": 1_i64, "is_bot": false, "first_name": "Owner"},
        "text": "вопрос",
    });
    if let Some(topic) = topic {
        payload["is_topic_message"] = serde_json::json!(true);
        payload["message_thread_id"] = serde_json::json!(topic);
    }
    serde_json::from_value(payload).unwrap()
}

fn prepared_document(dir: &Path, filename: &str) -> (ResearchAttachment, PathBuf) {
    let path = dir.join(filename);
    fs::write(&path, b"payload").unwrap();
    (
        ResearchAttachment {
            url: format!("https://cdn.example.com/{filename}"),
            filename: filename.to_owned(),
            prepared: Some(PreparedAttachment {
                path: path.clone(),
                kind: MediaKind::Document,
                filename: filename.to_owned(),
                host: Some("cdn.example.com".to_owned()),
                url_path: Some(format!("/{filename}")),
                bytes: 7,
                origin: AttachmentOrigin::Direct,
            }),
        },
        path,
    )
}

fn prepared_photo(dir: &Path) -> (ResearchAttachment, PathBuf) {
    let path = dir.join("attach-photo.png");
    fs::write(&path, ONE_PIXEL_PNG).unwrap();
    (
        ResearchAttachment {
            url: "https://cdn.example.com/photo.png".to_owned(),
            filename: "photo.png".to_owned(),
            prepared: Some(PreparedAttachment {
                path: path.clone(),
                kind: MediaKind::Photo,
                filename: "attach-photo.png".to_owned(),
                host: Some("cdn.example.com".to_owned()),
                url_path: Some("/photo.png".to_owned()),
                bytes: u64::try_from(ONE_PIXEL_PNG.len()).unwrap_or(u64::MAX),
                origin: AttachmentOrigin::Direct,
            }),
        },
        path,
    )
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn interactive_attachment_uses_selected_anchor_topic_and_document_fallback() {
    let api = FeatureApi::new().await;
    let (_pool_dir, pool) = test_pool().await;
    let chat = -100_555_i64;
    let row = insert_anchor_row(&pool, chat, 501, Some(55)).await;
    let message = topic_message(chat, 900, Some(55));
    let anchor = ActionAnchor::for_turn(&message, ReplyAnchor::Target(MessageId(501)), Some(row));
    let files = tempfile::tempdir().unwrap();
    let (attachment, path) = prepared_photo(files.path());
    let fetcher = MockAttachmentFetcher::new();
    api.reject_next(FeatureReply::reject("Bad Request: IMAGE_PROCESS_FAILED"))
        .await;

    let report =
        attachment_send::send_interactive(&api.bot, &anchor, &pool, &[attachment], &fetcher).await;

    assert_eq!((report.sent, report.failed), (1, 0));
    assert_eq!(report.first_message_id, Some(101));
    assert!(!path.exists(), "temp file must be removed after delivery");
    let requests = api.snapshot().await;
    let photo = requests
        .iter()
        .find(|request| request.method == "sendphoto")
        .expect("photo attempt");
    let document = requests
        .iter()
        .find(|request| request.method == "senddocument")
        .expect("document fallback");
    for request in [photo, document] {
        assert_eq!(request.fields["message_thread_id"], serde_json::json!(55));
        assert_eq!(
            request
                .fields
                .pointer("/reply_parameters/message_id")
                .and_then(Value::as_i64),
            Some(501)
        );
        assert_ne!(
            request
                .fields
                .pointer("/reply_parameters/allow_sending_without_reply")
                .and_then(Value::as_bool),
            Some(true),
            "a selected anchor stays strict through fallback"
        );
    }
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn interactive_attachment_without_selection_keeps_current_anchor_and_topic() {
    let api = FeatureApi::new().await;
    let (_pool_dir, pool) = test_pool().await;
    let chat = -100_555_i64;
    let message = topic_message(chat, 900, Some(55));
    let anchor = ActionAnchor::for_turn(&message, ReplyAnchor::Current, None);
    let files = tempfile::tempdir().unwrap();
    let (attachment, path) = prepared_document(files.path(), "doc.bin");
    let fetcher = MockAttachmentFetcher::new();

    let report =
        attachment_send::send_interactive(&api.bot, &anchor, &pool, &[attachment], &fetcher).await;

    assert_eq!((report.sent, report.failed), (1, 0));
    assert_eq!(report.first_message_id, Some(101));
    assert!(!path.exists(), "temp file must be removed after delivery");
    let requests = api.snapshot().await;
    let document = requests
        .iter()
        .find(|request| request.method == "senddocument")
        .expect("document upload");
    assert_eq!(document.fields["message_thread_id"], serde_json::json!(55));
    assert_eq!(
        document
            .fields
            .pointer("/reply_parameters/message_id")
            .and_then(Value::as_i64),
        Some(900)
    );
    assert_eq!(
        document
            .fields
            .pointer("/reply_parameters/allow_sending_without_reply")
            .and_then(Value::as_bool),
        Some(true)
    );
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn stale_or_fallback_anchor_fails_closed_and_cleans_temp() {
    for case in [
        "deleted",
        "forgotten",
        "other_topic",
        "changed_id",
        "fallback",
        "fallback_unselected",
    ] {
        let api = FeatureApi::new().await;
        let (_pool_dir, pool) = test_pool().await;
        let chat = -100_555_i64;
        let row = insert_anchor_row(&pool, chat, 501, Some(55)).await;
        let message = topic_message(chat, 900, Some(55));
        let anchor = if case.starts_with("fallback") {
            let selected = (case != "fallback_unselected").then_some(row);
            ActionAnchor::for_turn(&message, ReplyAnchor::Fallback, selected)
        } else {
            ActionAnchor::for_turn(&message, ReplyAnchor::Target(MessageId(501)), Some(row))
        };
        match case {
            "deleted" => {
                let _: sqlx::sqlite::SqliteQueryResult =
                    sqlx::query("DELETE FROM chat_messages WHERE id = ?")
                        .bind(row)
                        .execute(&pool)
                        .await
                        .unwrap();
            }
            "forgotten" => {
                let _: sqlx::sqlite::SqliteQueryResult =
                    sqlx::query("UPDATE chat_messages SET flags = ? WHERE id = ?")
                        .bind(FLAG_FORGOTTEN)
                        .bind(row)
                        .execute(&pool)
                        .await
                        .unwrap();
            }
            "other_topic" => {
                let _: sqlx::sqlite::SqliteQueryResult =
                    sqlx::query("UPDATE chat_messages SET thread_id = 56 WHERE id = ?")
                        .bind(row)
                        .execute(&pool)
                        .await
                        .unwrap();
            }
            "changed_id" => {
                let _: sqlx::sqlite::SqliteQueryResult =
                    sqlx::query("UPDATE chat_messages SET message_id = 777 WHERE id = ?")
                        .bind(row)
                        .execute(&pool)
                        .await
                        .unwrap();
            }
            "fallback" | "fallback_unselected" => {}
            _ => unreachable!(),
        }
        let files = tempfile::tempdir().unwrap();
        let (attachment, path) = prepared_document(files.path(), "doc.bin");
        let fetcher = MockAttachmentFetcher::new();

        let report =
            attachment_send::send_interactive(&api.bot, &anchor, &pool, &[attachment], &fetcher)
                .await;

        assert_eq!(
            (report.sent, report.failed, report.permanent_failure),
            (0, 1, false),
            "{case}"
        );
        assert_eq!(report.first_message_id, None, "{case}");
        assert!(
            !path.exists(),
            "{case}: temp file must be removed on failure"
        );
        assert!(
            api.snapshot().await.is_empty(),
            "{case}: a rejected anchor must not upload or redirect"
        );
    }
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn selection_rejected_attachment_is_not_sent_to_requester() {
    let api = FeatureApi::new().await;
    let (_pool_dir, pool) = test_pool().await;
    let message = topic_message(-100_555, 900, Some(55));
    let anchor =
        ActionAnchor::for_turn(&message, ReplyAnchor::Current, None).with_selection_rejected(true);
    let files = tempfile::tempdir().unwrap();
    let (attachment, path) = prepared_document(files.path(), "doc.bin");
    let fetcher = MockAttachmentFetcher::new();

    let report =
        attachment_send::send_interactive(&api.bot, &anchor, &pool, &[attachment], &fetcher).await;

    assert_eq!(
        (report.sent, report.failed, report.permanent_failure),
        (0, 1, false)
    );
    assert_eq!(report.first_message_id, None);
    assert!(!path.exists(), "temp file must be removed on rejection");
    assert!(
        api.snapshot().await.is_empty(),
        "a rejected selection must not fall back to the requester"
    );
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn attachment_only_success_settles_followup_through_shared_chat() {
    let api = FeatureApi::new().await;
    let root = tempfile::tempdir().unwrap();
    let mut settings = fake_settings(root.path(), "#!/bin/sh\n").await;
    settings.chat = Some(offline_chat());
    let cfg = Arc::new(settings);
    let chat = cfg.chat.as_ref().unwrap();
    let observer = chat.clone();
    let message = topic_message(-100_555, 900, Some(55));
    let files = tempfile::tempdir().unwrap();
    let (attachment, path) = prepared_document(files.path(), "doc.bin");

    deliver_chat_reply(
        &api.bot,
        &message,
        &cfg,
        chat,
        false,
        ChatReply {
            attachments: vec![attachment],
            started_at: Some(time::Instant::now()),
            ..Default::default()
        },
        None,
    )
    .await;

    let scope = chat_attention::BranchScope::from_message(&message);
    time::timeout(Duration::from_secs(5), async {
        loop {
            if chat.followup_active(scope).await {
                break;
            }
            time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("attachment-only delivery must settle the followup");
    assert!(observer.followup_active(scope).await);
    assert!(!path.exists(), "temp file must be removed after delivery");
    let requests = api.snapshot().await;
    let document = requests
        .iter()
        .find(|request| request.method == "senddocument")
        .expect("attachment upload");
    assert_eq!(
        document
            .fields
            .pointer("/reply_parameters/message_id")
            .and_then(Value::as_i64),
        Some(900)
    );
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn attachment_only_failure_does_not_settle_followup() {
    let api = FeatureApi::new().await;
    let root = tempfile::tempdir().unwrap();
    let mut settings = fake_settings(root.path(), "#!/bin/sh\n").await;
    settings.chat = Some(offline_chat());
    let cfg = Arc::new(settings);
    let chat = cfg.chat.as_ref().unwrap();
    let message = topic_message(-100_555, 900, Some(55));
    let files = tempfile::tempdir().unwrap();
    let (attachment, path) = prepared_document(files.path(), "doc.bin");
    api.reject_next(FeatureReply::reject(
        "Bad Request: not enough rights to send messages",
    ))
    .await;

    deliver_chat_reply(
        &api.bot,
        &message,
        &cfg,
        chat,
        false,
        ChatReply {
            attachments: vec![attachment],
            started_at: Some(time::Instant::now()),
            ..Default::default()
        },
        None,
    )
    .await;

    time::timeout(Duration::from_secs(5), async {
        loop {
            if api
                .snapshot()
                .await
                .iter()
                .any(|request| request.method == "sendmessage")
            {
                break;
            }
            time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("failed attachment must report its failure note");
    let scope = chat_attention::BranchScope::from_message(&message);
    assert!(!chat.followup_active(scope).await);
    assert!(!path.exists(), "temp file must be removed after failure");
}
