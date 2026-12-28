extern crate alloc;

use crate::addressing::{AddressKind, address_kind};
use crate::chat_attention::BranchScope;
use crate::chat_doc_block::{
    DOC_MAX_BYTES, DocFormat, NoticeReason, attachment_notice, notice_reason, render,
};
use crate::chat_incidents;
use crate::chat_media::download_raw_file;
use crate::chat_style::display_author_name;
use crate::improve_store::truncate_chars;
use crate::memory::{FLAG_INJECTION, FLAG_SECRET};
use crate::memory_guard::detect_flags;
use crate::office_doc;
use crate::prelude::*;
use alloc::borrow::Cow;
use std::sync::LazyLock;
use teloxide::types::Document;
use tokio::sync::Mutex;
use tokio::task::spawn_blocking;

/// Extensions treated as text even without a textual MIME type.
const TEXT_EXTENSIONS: &[&str] = &[
    "txt",
    "csv",
    "tsv",
    "log",
    "json",
    "jsonl",
    "ndjson",
    "md",
    "markdown",
    "rst",
    "toml",
    "yaml",
    "yml",
    "xml",
    "html",
    "htm",
    "css",
    "js",
    "mjs",
    "cjs",
    "ts",
    "tsx",
    "jsx",
    "py",
    "rs",
    "go",
    "c",
    "h",
    "cpp",
    "hpp",
    "cc",
    "java",
    "kt",
    "swift",
    "rb",
    "php",
    "sh",
    "bash",
    "zsh",
    "fish",
    "sql",
    "ini",
    "cfg",
    "conf",
    "env",
    "nix",
    "dockerfile",
    "makefile",
    "patch",
    "diff",
];

/// Document offered to the chat model.
#[derive(Clone, Debug)]
pub(crate) struct DocCandidate {
    /// Telegram file id.
    pub file_id: FileId,
    /// Sanitized display name.
    pub name: String,
    /// MIME type declared by the sender, empty when absent.
    pub mime: String,
    /// Declared file size in bytes.
    pub size: u64,
    /// How the content is read.
    pub format: DocFormat,
    /// Whether the document came from a replied-to message.
    pub from_reply: bool,
    /// Id of the document author.
    pub author_id: Option<UserId>,
    /// Display name of the document author.
    pub author: Option<String>,
}

/// Document text selected for one chat turn.
pub(crate) struct DocTurn {
    /// Merged text to inject, when a document is used.
    pub text: Option<String>,
    /// Whether the text came from another user and must be treated as data.
    pub quoted: bool,
    /// Whether the document contribution is a failure notice rather than extracted content.
    pub failure_notice: bool,
}

/// Most recent document per chat with its arrival time.
static RECENT_DOCS: LazyLock<Mutex<HashMap<ChatId, (time::Instant, DocCandidate)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Remembers `candidate` as the chat's latest document.
async fn note_recent_doc(chat_id: ChatId, cand: &DocCandidate) {
    let mut guard = RECENT_DOCS.lock().await;
    let now = time::Instant::now();
    let ttl = Duration::from_secs(300);
    if guard.len() >= 256 && !guard.contains_key(&chat_id) {
        guard.retain(|_, (at, _)| now.duration_since(*at) < ttl);
        while guard.len() >= 256 {
            let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(chat, _)| *chat)
            else {
                break;
            };
            let _evicted_oldest: Option<(time::Instant, DocCandidate)> = guard.remove(&oldest);
        }
    }
    let _stored: Option<(time::Instant, DocCandidate)> = guard.insert(chat_id, (now, cand.clone()));
}

/// Forgets the chat's remembered document.
pub(crate) async fn clear_recent_doc(chat_id: ChatId) {
    let _cleared: Option<(time::Instant, DocCandidate)> = RECENT_DOCS.lock().await.remove(&chat_id);
}

/// Returns and removes the chat's document when it is fresh and allowed.
async fn take_recent_doc(
    chat_id: ChatId,
    sender_id: Option<UserId>,
    addressed: bool,
) -> Option<DocCandidate> {
    let mut guard = RECENT_DOCS.lock().await;
    let now = time::Instant::now();
    match guard.get(&chat_id) {
        Some((at, _)) if now.duration_since(*at) >= Duration::from_secs(300) => {
            let _expired: Option<(time::Instant, DocCandidate)> = guard.remove(&chat_id);
            return None;
        }
        Some((_, cand))
            if !addressed && cand.author_id.is_some() && cand.author_id != sender_id =>
        {
            return None;
        }
        _ => {}
    }
    guard.remove(&chat_id).map(|(_, cand)| cand)
}

/// MIME essence of a document: lowercase, without parameters, sanitized.
fn mime_essence(doc: &Document) -> String {
    doc.mime_type
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|ch| !ch.is_control() && !matches!(ch, '\n' | '\r' | '[' | ']'))
        .take(80)
        .collect()
}

/// Whether the MIME essence is an image, which the vision path already handles.
fn is_visual_mime(mime: &str) -> bool {
    mime.starts_with("image/")
}

/// Checks whether a MIME essence and file name denote a text document.
fn is_text_mime(mime: &str, name: Option<&str>) -> bool {
    if mime.starts_with("image/") || mime.starts_with("video/") || mime.starts_with("audio/") {
        return false;
    }
    if let Some(file_name) = name {
        let lower = file_name.trim().to_ascii_lowercase();
        let ext = lower.rsplit('.').next().unwrap_or_default();
        if TEXT_EXTENSIONS.contains(&ext) {
            return true;
        }
    }
    mime.starts_with("text/")
        || matches!(
            mime,
            "application/json"
                | "application/ld+json"
                | "application/x-ndjson"
                | "application/xml"
                | "application/toml"
                | "application/x-yaml"
                | "application/yaml"
                | "application/javascript"
                | "application/x-sh"
                | "application/sql"
                | "application/csv"
        )
}

/// How a document with this MIME essence and name is read.
fn format_of(mime: &str, name: Option<&str>) -> DocFormat {
    if is_text_mime(mime, name) {
        return DocFormat::Text;
    }
    office_doc::detect(name, Some(mime)).map_or(DocFormat::Unsupported, DocFormat::Office)
}

/// Builds one candidate from a document and its author.
///
/// Returns `None` for image documents, whose bytes the vision path reads.
fn candidate_from(
    doc: &Document,
    from_reply: bool,
    author_id: Option<UserId>,
    author: Option<String>,
) -> Option<DocCandidate> {
    let mime = mime_essence(doc);
    if is_visual_mime(&mime) {
        return None;
    }
    let name = doc.file_name.as_deref();
    let format = format_of(&mime, name);
    Some(DocCandidate {
        file_id: doc.file.id.clone(),
        name: sanitize_doc_name(name),
        mime,
        size: u64::from(doc.file.size),
        format,
        from_reply,
        author_id,
        author,
    })
}

/// Builds a document candidate from the message or its replied-to message.
///
/// Every non-image document qualifies, including formats whose content cannot
/// be extracted: the model must learn that a file exists either way.
pub(crate) fn candidate(message: &Message, reply_ignored: bool) -> Option<DocCandidate> {
    let direct = message.document().and_then(|doc| {
        candidate_from(doc, false, message.from.as_ref().map(|user| user.id), None)
    });
    if let Some(cand) = direct {
        return Some(cand);
    }
    if reply_ignored {
        return None;
    }
    let reply = message.reply_to_message()?;
    candidate_from(
        reply.document()?,
        true,
        reply.from.as_ref().map(|user| user.id),
        reply.from.as_ref().map(display_author_name),
    )
}

/// Returns the MIME type and size of a document this build cannot read.
fn unsupported_document(message: &Message, reply_ignored: bool) -> Option<(String, u64)> {
    let candidate = candidate(message, reply_ignored)?;
    match notice_reason(&candidate) {
        Some(NoticeReason::Unsupported | NoticeReason::TooLarge) => {
            Some((candidate.mime, candidate.size))
        }
        Some(NoticeReason::Unreadable) | None => None,
    }
}

/// Reports whether the message carries a document attachment.
pub(crate) fn pending(message: &Message) -> bool {
    candidate(message, false).is_some()
}

/// Renders the short file label used in replies.
pub(crate) fn reply_label(doc: &Document) -> String {
    format!("[файл {}]", sanitize_doc_name(doc.file_name.as_deref()))
}

/// Chooses the text injected for a turn whose voice and document quotes disagree.
pub(crate) fn select_injection_text<'text>(
    typed: &'text str,
    voice_text: Option<&'text str>,
    voice_quoted: bool,
    doc_text: Option<&'text str>,
    doc_quoted: bool,
    merged: &'text str,
) -> Cow<'text, str> {
    match (voice_quoted, doc_quoted) {
        (false, false) => Cow::Borrowed(merged),
        (false, true) => Cow::Borrowed(voice_text.unwrap_or(typed)),
        (true, false) => match (voice_text, doc_text) {
            (Some(voice_part), Some(document_part)) => {
                let doc_only = document_part
                    .strip_prefix(voice_part)
                    .and_then(|rest| rest.strip_prefix('\n'))
                    .unwrap_or("");
                if typed.trim().is_empty() {
                    Cow::Borrowed(doc_only)
                } else if doc_only.is_empty() {
                    Cow::Borrowed(typed)
                } else {
                    Cow::Owned(format!("{typed}\n{doc_only}"))
                }
            }
            (None, Some(document_part)) => Cow::Borrowed(document_part),
            _ => Cow::Borrowed(typed),
        },
        (true, true) => Cow::Borrowed(typed),
    }
}

/// Strips control characters and separators from a document name.
fn sanitize_doc_name(raw: Option<&str>) -> String {
    let cleaned: String = raw
        .unwrap_or("document.txt")
        .chars()
        .filter(|ch| !ch.is_control() && !matches!(ch, '\n' | '\r' | ']' | '['))
        .take(80)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "document.txt".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Reports whether the message is addressed to the bot or continues its follow-up.
async fn doc_addressed(message: &Message, cfg: &crate::Settings, typed: &str) -> bool {
    if message.chat.is_private()
        || address_kind(message, typed.trim(), &cfg.bot_username) != AddressKind::None
    {
        return true;
    }
    match cfg.chat.as_ref() {
        Some(chat) => {
            chat.followup_active(BranchScope::from_message(message))
                .await
        }
        None => false,
    }
}

/// A turn that carries no document.
const fn no_document() -> DocTurn {
    DocTurn {
        text: None,
        quoted: false,
        failure_notice: false,
    }
}

/// Resolves the document of one chat turn for the model.
///
/// Text parts are decoded as UTF-8 and Office archives go through the bounded
/// extractor; when the content cannot be produced the turn still carries one
/// attachment line, so the model never concludes that no file was sent.
/// Ignored senders, non-owner private chats, and disabled groups never pay for
/// a download.
pub(crate) async fn turn(
    bot: &Bot,
    message: &Message,
    cfg: &crate::Settings,
    typed: &str,
    owner: bool,
    sender_ignored: bool,
    reply_ignored: bool,
) -> DocTurn {
    if sender_ignored || (!owner && message.chat.is_private()) || cfg.chat.is_none() {
        return no_document();
    }
    let direct_cand = candidate(message, reply_ignored);
    if let Some(mut cand) = direct_cand.clone()
        && !cand.from_reply
        && !message.chat.is_private()
    {
        if crate::group_enabled(&cfg.database, message.chat.id)
            .await
            .is_ok_and(|enabled| enabled)
        {
            cand.author = message.from.as_ref().map(display_author_name);
            note_recent_doc(message.chat.id, &cand).await;
            if typed.trim().is_empty() {
                return no_document();
            }
        } else {
            return no_document();
        }
    }
    if !message.chat.is_private()
        && !crate::group_enabled(&cfg.database, message.chat.id)
            .await
            .is_ok_and(|enabled| enabled)
    {
        return no_document();
    }
    let addressed = doc_addressed(message, cfg, typed).await;
    if !addressed {
        return no_document();
    }
    if let Some((mime, size)) = unsupported_document(message, reply_ignored) {
        let mime_detail = truncate_chars(&crate::sanitize_text(&mime), 60);
        let mime_label = if mime_detail.is_empty() {
            "unknown".to_owned()
        } else {
            mime_detail
        };
        chat_incidents::record(
            &cfg.database,
            chat_incidents::Incident {
                chat_id: message.chat.id.0,
                message_id: message.id.0,
                kind: "doc_unsupported",
                detail: &mime_label,
                value: i64::try_from(size).unwrap_or(i64::MAX),
            },
        )
        .await;
    }
    let sender_id = message.from.as_ref().map(|user| user.id);
    let cand = match direct_cand {
        Some(cand) => {
            if !cand.from_reply && !message.chat.is_private() {
                drop(take_recent_doc(message.chat.id, sender_id, true).await);
            }
            cand
        }
        None if !reply_ignored && !typed.trim().is_empty() => {
            let Some(cand) = take_recent_doc(message.chat.id, sender_id, addressed).await else {
                return no_document();
            };
            cand
        }
        None => {
            return no_document();
        }
    };
    let from_reply = cand.from_reply;
    let foreign = from_reply || (cand.author_id.is_some() && cand.author_id != sender_id);
    let (body, failure_notice) = match notice_reason(&cand) {
        Some(reason) => (attachment_notice(&cand, reason), true),
        None => render_downloaded(bot, cand).await,
    };
    if foreign && !from_reply && (detect_flags(&body) & (FLAG_INJECTION | FLAG_SECRET)) != 0 {
        return no_document();
    }
    let merged = if typed.trim().is_empty() {
        body
    } else {
        format!("{typed}\n{body}")
    };
    DocTurn {
        text: Some(merged),
        quoted: foreign,
        failure_notice,
    }
}

/// Downloads one readable document and renders it, or reports why it failed.
///
/// The candidate moves into the blocking task; only the small fallback notice
/// is cloned, because the rendered block replaces it on success.
async fn render_downloaded(bot: &Bot, cand: DocCandidate) -> (String, bool) {
    let Some(bytes) = download_raw_file(bot, &cand.file_id, DOC_MAX_BYTES).await else {
        return (attachment_notice(&cand, NoticeReason::Unreadable), true);
    };
    let notice = attachment_notice(&cand, NoticeReason::Unreadable);
    let backup = notice.clone();
    match spawn_blocking(move || render(&cand, &bytes)).await {
        Ok(Some(rendered)) => (rendered, false),
        Ok(None) => (backup, true),
        Err(error) => {
            tracing::debug!(%error, "document render task failed");
            (backup, true)
        }
    }
}
