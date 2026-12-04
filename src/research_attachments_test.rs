use crate::prelude::*;

use crate::attachment_image::{AttachmentOrigin, PreparedAttachment};
use crate::media::MediaKind;
use crate::research::ResearchSource;
use crate::research_attachments::{
    ResearchAttachment, attachment_kind, select, source_attachment, source_attachment_url,
};
use crate::torrent::TorrentHit;

fn source(url: &str) -> ResearchSource {
    ResearchSource {
        id: 1,
        title: "source".into(),
        url: url.into(),
        domain: "example.com".into(),
        snippet: String::new(),
        queries: vec![1],
        best_position: 0,
    }
}

fn hit(page: &str, download: Option<&str>, title: &str) -> TorrentHit {
    TorrentHit {
        title: title.into(),
        size: "1.4 GB".into(),
        seeds: 10,
        leechers: 2,
        page_url: page.into(),
        download_url: download.map(str::to_owned),
        provider: "rutracker",
    }
}

/// # Panics
///
/// Panics when the selection order or an assertion fails.
#[test]
fn torrent_files_come_first_then_direct_links() {
    let hits = vec![hit(
        "https://rutracker.org/forum/viewtopic.php?t=1",
        Some("https://rutracker.org/forum/dl.php?t=1"),
        "Дюна 2024",
    )];
    let sources = vec![
        source("https://example.com/page.html"),
        source("https://example.com/book.pdf"),
    ];
    let attachments = select(&sources, &hits, 3);
    assert_eq!(attachments.len(), 2);
    assert_eq!(attachments[0].filename, "Дюна 2024.torrent");
    assert_eq!(attachments[1].filename, "book.pdf");
}

/// # Panics
///
/// Panics when the limit or deduplication assertion fails.
#[test]
fn limit_and_deduplication_hold() {
    let hits = vec![
        hit(
            "https://rutracker.org/forum/viewtopic.php?t=1",
            Some("https://rutracker.org/forum/dl.php?t=1"),
            "one",
        ),
        hit(
            "https://rutracker.org/forum/viewtopic.php?t=1",
            Some("https://rutracker.org/forum/dl.php?t=1"),
            "one again",
        ),
    ];
    assert_eq!(select(&[], &hits, 5).len(), 1);
    assert_eq!(select(&[], &hits, 0).len(), 0);
}

/// # Panics
///
/// Panics when the sanitized name or an assertion fails.
#[test]
fn torrent_filename_is_display_safe() {
    let hits = vec![hit(
        "https://rutracker.org/forum/viewtopic.php?t=7",
        Some("https://rutracker.org/forum/dl.php?t=7"),
        "a/b\\c:d*e?f\"g<h>i|j",
    )];
    let attachments = select(&[], &hits, 1);
    assert_eq!(attachments[0].filename, "a_b_c_d_e_f_g_h_i_j.torrent");
    assert!(!attachments[0].filename.contains('/'));
}

/// # Panics
///
/// Panics when the fallback name or an assertion fails.
#[test]
fn empty_title_falls_back_to_a_plain_name() {
    let hits = vec![hit(
        "https://rutracker.org/forum/viewtopic.php?t=8",
        Some("https://rutracker.org/forum/dl.php?t=8"),
        "///",
    )];
    let attachments = select(&[], &hits, 1);
    assert_eq!(attachments[0].filename, "release.torrent");
}

/// # Panics
///
/// Panics when the page filtering or an assertion fails.
#[test]
fn page_urls_are_not_files() {
    let sources = vec![
        source("https://example.com/article"),
        source("https://example.com/download?file=doc.pdf"),
        source("https://example.com/archive.zip"),
    ];
    let attachments = select(&sources, &[], 3);
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].filename, "archive.zip");
}

/// # Panics
///
/// Panics when an extension assertion fails.
#[test]
fn extension_selects_the_telegram_kind() {
    assert_eq!(attachment_kind("x.torrent"), Some(MediaKind::Document));
    assert_eq!(attachment_kind("x.PDF"), Some(MediaKind::Document));
    assert_eq!(attachment_kind("x.jpg"), Some(MediaKind::Photo));
    assert_eq!(attachment_kind("x.mp4"), Some(MediaKind::Document));
    assert_eq!(attachment_kind("x.mp3"), Some(MediaKind::Document));
    assert_eq!(attachment_kind("x.html"), None);
    assert_eq!(attachment_kind("noext"), None);
}

/// # Panics
///
/// Panics when a spoofed name survives or an assertion fails.
#[test]
fn bidi_and_zero_width_characters_cannot_spoof_a_filename() {
    let hits = vec![hit(
        "https://rutracker.org/forum/viewtopic.php?t=9",
        Some("https://rutracker.org/forum/dl.php?t=9"),
        "film\u{202e}gpj.exe\u{200b}",
    )];
    let attachments = select(&[], &hits, 1);
    let name = &attachments[0].filename;
    assert!(!name.contains('\u{202e}'), "{name}");
    assert!(!name.contains('\u{200b}'), "{name}");
    assert!(name.ends_with(".torrent"), "{name}");
}

fn prepared_fixture() -> PreparedAttachment {
    PreparedAttachment {
        path: PathBuf::from("/tmp/maksut/book.pdf"),
        kind: MediaKind::Document,
        filename: "book.pdf".into(),
        host: Some("example.com".into()),
        url_path: Some("/book.pdf".into()),
        bytes: 4096,
        origin: AttachmentOrigin::Direct,
    }
}

/// # Panics
///
/// Panics when a plan is unexpectedly prepared or an assertion fails.
#[test]
fn selection_only_plans_downloads() {
    let hits = vec![hit(
        "https://rutracker.org/forum/viewtopic.php?t=11",
        Some("https://rutracker.org/forum/dl.php?t=11"),
        "planned",
    )];
    let sources = vec![source("https://example.com/book.pdf")];
    let attachments = select(&sources, &hits, 3);
    assert_eq!(attachments.len(), 2);
    assert!(
        attachments
            .iter()
            .all(|attachment| attachment.prepared.is_none())
    );

    let direct = source_attachment("https://example.com/book.pdf").expect("direct link");
    assert!(direct.prepared.is_none());
    let url = Url::parse("https://example.com/book.pdf").expect("url");
    assert!(source_attachment_url(&url).expect("url").prepared.is_none());
}

/// # Panics
///
/// Panics when a comparison or clone assertion fails.
#[test]
fn a_prepared_attachment_still_compares_and_clones() {
    let unprepared = ResearchAttachment {
        url: "https://example.com/book.pdf".into(),
        filename: "book.pdf".into(),
        prepared: None,
    };
    let mut prepared = unprepared.clone();
    prepared.prepared = Some(prepared_fixture());

    assert_ne!(prepared, unprepared);
    assert_eq!(prepared, prepared.clone());
    assert_eq!(
        prepared.prepared.as_ref().map(|plan| plan.bytes),
        Some(4096),
        "a clone keeps the same prepared descriptor"
    );
}
