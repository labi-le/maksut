use crate::chat_doc::{candidate, pending, turn};
use crate::chat_doc_block::{DocFormat, NoticeReason, attachment_notice, notice_reason, render};
use crate::office_doc::OfficeKind;
use crate::test_support::zip_archive;
#[cfg(unix)]
use crate::test_support::{fake_settings, offline_chat};
use teloxide::types::Message;

const XLSX_MIME: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";

const SHEET: &str = r#"<worksheet><sheetData>
<row r="1"><c r="A1" t="inlineStr"><is><t>Gemini</t></is></c><c r="B1" t="inlineStr"><is><t>Цена</t></is></c></row>
<row r="2"><c r="A2" t="inlineStr"><is><t>gemini-2.5-flash</t></is></c><c r="B2"><v>4.12</v></c></row>
</sheetData></worksheet>"#;

/// Builds an in-memory xlsx archive with one worksheet.
fn xlsx_bytes() -> Vec<u8> {
    zip_archive(&[("xl/worksheets/sheet1.xml", SHEET.as_bytes())])
}

/// # Panics
///
/// Panics when the message fixture does not parse.
fn document_message(text: &str, name: &str, mime: &str, size: i64) -> Message {
    serde_json::from_value(serde_json::json!({
        "message_id": 227_542_i64,
        "date": 1_764_800_271_i64,
        "chat": {"id": -1_002_045_081_420_i64, "type": "supergroup"},
        "from": {"id": 1_i64, "is_bot": false, "first_name": "Денис"},
        "text": text,
        "document": {
            "file_id": "doc-1",
            "file_unique_id": "u-doc-1",
            "file_name": name,
            "mime_type": mime,
            "file_size": size
        }
    }))
    .unwrap()
}

/// # Panics
///
/// Panics when a text block keeps carriage returns or miscounts the cap.
#[test]
fn text_blocks_drop_carriage_returns_and_cap_the_copy() {
    let message = document_message("", "notes.txt", "text/plain", 64);
    let cand = candidate(&message, false).expect("text candidate");
    let block = render(&cand, b"first\r\nsecond\r\n").expect("text block");
    assert_eq!(block, "[файл notes.txt]:\nfirst\nsecond");

    let long = format!("a{}b", " ".repeat(12_010));
    let capped = render(&cand, long.as_bytes()).expect("long text block");
    assert!(
        capped.contains("...[обрезано до 12000 из 12012 симв.]"),
        "{capped}"
    );
    assert!(
        capped.contains(&format!("a{}", " ".repeat(100))),
        "interior spaces must survive the cap: {capped}"
    );
}

/// # Panics
///
/// Panics when the xlsx message fixture does not parse.
fn xlsx_message() -> Message {
    document_message(
        "максут глянь файл и скажи скок за гемини цены",
        "gemini-prices.xlsx",
        XLSX_MIME,
        3_688_978,
    )
}

/// # Panics
///
/// Panics when the xlsx attachment yields no candidate or no cell text.
#[test]
fn xlsx_attachment_reaches_the_model() {
    let message = xlsx_message();
    assert!(pending(&message), "an xlsx message must not look empty");
    let candidate = candidate(&message, false).expect("xlsx candidate");
    assert_eq!(candidate.format, DocFormat::Office(OfficeKind::Xlsx));
    assert_eq!(candidate.name, "gemini-prices.xlsx");
    assert_eq!(candidate.size, 3_688_978);
    assert_eq!(notice_reason(&candidate), None, "xlsx is readable");
    let rendered = render(&candidate, &xlsx_bytes()).expect("xlsx content");
    assert!(rendered.contains("[файл gemini-prices.xlsx]"), "{rendered}");
    assert!(rendered.contains("gemini-2.5-flash\t4.12"), "{rendered}");
}

/// # Panics
///
/// Panics when the unsupported attachment produces no notice.
#[test]
fn unsupported_binary_gets_a_notice_instead_of_silence() {
    let message = document_message(
        "разбери архив",
        "dump.7z",
        "application/x-7z-compressed",
        900_000,
    );
    assert!(pending(&message), "any attachment keeps the message alive");
    let candidate = candidate(&message, false).expect("unsupported candidate");
    assert_eq!(candidate.format, DocFormat::Unsupported);
    assert_eq!(notice_reason(&candidate), Some(NoticeReason::Unsupported));
    assert_eq!(render(&candidate, b"7z\xbc\xaf\x27\x1c"), None);
    let notice = attachment_notice(&candidate, NoticeReason::Unsupported);
    assert!(notice.contains("[файл dump.7z,"), "{notice}");
    assert!(notice.contains("application/x-7z-compressed"), "{notice}");
    assert!(
        notice.contains("содержимое не извлечено: формат не поддерживается"),
        "{notice}"
    );
}

/// # Panics
///
/// Panics when the oversized attachment is not reported with its size.
#[test]
fn oversized_document_keeps_the_attachment_notice_without_downloading() {
    let message = document_message(
        "посчитай суммы",
        "gemini-prices.xlsx",
        XLSX_MIME,
        20_971_520,
    );
    let candidate = candidate(&message, false).expect("oversized candidate");
    assert_eq!(notice_reason(&candidate), Some(NoticeReason::TooLarge));
    let notice = attachment_notice(&candidate, NoticeReason::TooLarge);
    assert!(notice.contains("файл больше 10 МБ"), "{notice}");
    assert!(notice.contains("содержимое не извлечено"), "{notice}");
}

/// # Panics
///
/// Panics when the replied-to document fixture does not parse or render.
#[test]
fn document_from_a_replied_message_is_read_too() {
    let message: Message = serde_json::from_value(serde_json::json!({
        "message_id": 227_545_i64,
        "date": 1_764_800_300_i64,
        "chat": {"id": -1_002_045_081_420_i64, "type": "supergroup"},
        "from": {"id": 2_i64, "is_bot": false, "first_name": "Вася"},
        "text": "максут, а что в этой таблице",
        "reply_to_message": {
            "message_id": 227_542_i64,
            "date": 1_764_800_271_i64,
            "chat": {"id": -1_002_045_081_420_i64, "type": "supergroup"},
            "from": {"id": 1_i64, "is_bot": false, "first_name": "Денис"},
            "document": {
                "file_id": "doc-1",
                "file_unique_id": "u-doc-1",
                "file_name": "gemini-prices.xlsx",
                "mime_type": XLSX_MIME,
                "file_size": 3_688_978_i64
            }
        }
    }))
    .unwrap();
    let candidate = candidate(&message, false).expect("reply candidate");
    assert!(
        candidate.from_reply,
        "document comes from the replied message"
    );
    assert_eq!(candidate.author.as_deref(), Some("Денис"));
    let rendered = render(&candidate, &xlsx_bytes()).expect("reply content");
    assert!(
        rendered.contains("[файл gemini-prices.xlsx, Денис]"),
        "{rendered}"
    );
}

/// # Panics
///
/// Panics when an image document leaves the vision attachment path.
#[test]
fn image_documents_stay_on_the_vision_path() {
    let message = document_message("что на картинке", "scan.png", "image/png", 4096);
    assert!(
        candidate(&message, false).is_none(),
        "image documents are handled by the vision attachment path"
    );
}

/// # Panics
///
/// Panics when the private-chat fixture or the database cannot be built.
#[cfg(unix)]
#[tokio::test]
async fn turn_reports_an_unreadable_document_instead_of_silence() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = fake_settings(dir.path(), "#!/bin/sh\nexit 0\n").await;
    cfg.chat = Some(offline_chat());
    let bot = teloxide::Bot::new("123:dummy");
    let message: Message = serde_json::from_value(serde_json::json!({
        "message_id": 10_i64,
        "date": 1_764_800_271_i64,
        "chat": {"id": 1_i64, "type": "private"},
        "from": {"id": 1_i64, "is_bot": false, "first_name": "Денис"},
        "text": "что в файле",
        "document": {
            "file_id": "pdf-1",
            "file_unique_id": "u-pdf-1",
            "file_name": "report.pdf",
            "mime_type": "application/pdf",
            "file_size": 2048_i64
        }
    }))
    .unwrap();
    let doc_turn = turn(&bot, &message, &cfg, "что в файле", true, false, false).await;
    assert!(
        doc_turn.failure_notice,
        "an unsupported document must be marked as a failure notice"
    );
    let text = doc_turn.text.expect("attachment notice reaches the prompt");
    assert!(text.contains("что в файле"), "{text}");
    assert!(text.contains("[файл report.pdf,"), "{text}");
    assert!(
        text.contains("содержимое не извлечено: формат не поддерживается"),
        "{text}"
    );
}
/// An unsupported document in a disabled group is not an incident.
///
/// # Panics
///
/// Panics when the fixture or the assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn unsupported_doc_in_disabled_group_is_not_an_incident() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = fake_settings(dir.path(), "#!/bin/sh\nexit 1\n").await;
    cfg.chat = Some(offline_chat());
    let bot = teloxide::Bot::new("123:dummy");
    let message = document_message("смотри", "report.pdf", "application/pdf", 2048);
    let doc_turn = turn(&bot, &message, &cfg, "смотри", true, false, false).await;
    assert!(doc_turn.text.is_none());
    let recorded: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_incidents")
        .fetch_one(&cfg.database)
        .await
        .unwrap();
    assert_eq!(recorded, 0);
}
