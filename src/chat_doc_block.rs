//! Prompt blocks for chat document attachments.
//!
//! Every non-image document the turn processes produces either extracted
//! content or one bounded attachment line, so the model never concludes that a
//! file is absent.

use crate::chat_doc::DocCandidate;
use crate::office_doc;
use crate::user_errors::format_mib;

/// Largest document downloaded for the chat model.
///
/// Kept under the Bot API `getFile` ceiling (20 MiB) so an xlsx or docx of a
/// few megabytes still reaches the extractor.
pub(crate) const DOC_MAX_BYTES: u64 = 10 * 1024 * 1024;
/// Most characters of a document passed to the chat model.
pub(crate) const DOC_MAX_CHARS: usize = 12_000;

/// How an attached document is handled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DocFormat {
    /// Plain text, code, CSV, or JSON read as UTF-8.
    Text,
    /// ZIP-based Office Open XML document with extractable text.
    Office(office_doc::OfficeKind),
    /// A format the bot cannot read; only the attachment line is injected.
    Unsupported,
}

/// Why a document's content could not be injected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NoticeReason {
    /// The format is not one the bot can read.
    Unsupported,
    /// The file exceeds the download cap.
    TooLarge,
    /// The download or decode produced no text.
    Unreadable,
}

/// Returns why the content of `candidate` is not downloaded, when it is not.
pub(crate) const fn notice_reason(candidate: &DocCandidate) -> Option<NoticeReason> {
    match candidate.format {
        DocFormat::Unsupported => Some(NoticeReason::Unsupported),
        DocFormat::Text | DocFormat::Office(_) => {
            if candidate.size > DOC_MAX_BYTES {
                return Some(NoticeReason::TooLarge);
            }
            None
        }
    }
}

/// Renders the attachment line injected when the content stays unread.
///
/// The model must answer that it sees the file and cannot read the format,
/// never that the message carried no file.
pub(crate) fn attachment_notice(candidate: &DocCandidate, reason: NoticeReason) -> String {
    let mime = if candidate.mime.is_empty() {
        "тип неизвестен".to_owned()
    } else {
        candidate.mime.clone()
    };
    let detail = match reason {
        NoticeReason::Unsupported => "формат не поддерживается".to_owned(),
        NoticeReason::TooLarge => format!("файл больше {}", size_label(DOC_MAX_BYTES)),
        NoticeReason::Unreadable => "не удалось прочитать файл".to_owned(),
    };
    let author = candidate
        .author
        .as_deref()
        .map_or_else(String::new, |author| format!(", {author}"));
    format!(
        "[файл {}{author}, {mime}, {}, содержимое не извлечено: {detail}]",
        candidate.name,
        size_label(candidate.size)
    )
}

/// Formats a byte count for the attachment line.
fn size_label(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    if bytes >= MIB {
        format_mib(bytes)
    } else {
        format!("{bytes} Б")
    }
}

/// Renders the downloaded document as a labeled, size-bounded prompt block.
pub(crate) fn render(candidate: &DocCandidate, bytes: &[u8]) -> Option<String> {
    match candidate.format {
        DocFormat::Text => format_doc_block(candidate, bytes),
        DocFormat::Office(kind) => {
            let text = office_doc::extract(kind, bytes, DOC_MAX_CHARS)?;
            Some(labeled_block(candidate, &text))
        }
        DocFormat::Unsupported => None,
    }
}

/// Prefixes document text with the file label.
fn labeled_block(candidate: &DocCandidate, body: &str) -> String {
    let head = candidate.author.as_deref().map_or_else(
        || format!("[файл {}]:\n", candidate.name),
        |author| format!("[файл {}, {author}]:\n", candidate.name),
    );
    format!("{head}{body}")
}

/// Renders a plain-text document as a labeled, size-bounded block.
pub(crate) fn format_doc_block(cand: &DocCandidate, bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || bytes.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(bytes);
    // One pass counts the characters and copies only the first `DOC_MAX_CHARS`,
    // so a multi-megabyte text file costs no full-size copy.
    let mut body = String::new();
    let mut kept = 0_usize;
    let mut total = 0_usize;
    let mut leading = 0_usize;
    let mut trailing = 0_usize;
    let mut started = false;
    for ch in text.chars() {
        if ch == '\r' {
            continue;
        }
        total = total.saturating_add(1);
        if ch.is_whitespace() {
            if !started {
                leading = leading.saturating_add(1);
                continue;
            }
            trailing = trailing.saturating_add(1);
        } else {
            started = true;
            trailing = 0;
        }
        if kept < DOC_MAX_CHARS {
            body.push(ch);
            kept = kept.saturating_add(1);
        }
    }
    if !started {
        return None;
    }
    let trimmed_chars = total.saturating_sub(leading).saturating_sub(trailing);
    let rendered = if trimmed_chars > DOC_MAX_CHARS {
        format!("{body}\n...[обрезано до {DOC_MAX_CHARS} из {trimmed_chars} симв.]")
    } else {
        let end = body.trim_end().len();
        body.truncate(end);
        body
    };
    Some(labeled_block(cand, &rendered))
}
