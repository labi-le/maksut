extern crate alloc;

use crate::addressing::{AddressKind, address_kind};
use crate::chat_media::download_raw_file;
use crate::chat_style::display_author_name;
use crate::memory::{FLAG_INJECTION, FLAG_SECRET};
use crate::memory_guard::detect_flags;
use crate::prelude::*;
use alloc::borrow::Cow;
use std::sync::LazyLock;
use teloxide::types::Document;
use tokio::sync::Mutex;

/// Largest document downloaded for the chat model.
const DOC_MAX_BYTES: u64 = 512 * 1024;
/// Most characters of a document passed to the chat model.
const DOC_MAX_CHARS: usize = 12_000;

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

/// Text document offered to the chat model.
#[derive(Clone, Debug)]
pub(crate) struct DocCandidate {
    /// Telegram file id.
    pub file_id: FileId,
    /// Sanitized display name.
    pub name: String,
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
}

/// Most recent text document per chat with its arrival time.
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

/// Checks whether `doc` is a text/code/log/CSV document within `DOC_MAX_BYTES`.
pub(crate) fn is_text_document(doc: &Document) -> bool {
    if u64::from(doc.file.size) > DOC_MAX_BYTES {
        return false;
    }
    let mime = doc
        .mime_type
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_default();
    let essence = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if essence.starts_with("image/")
        || essence.starts_with("video/")
        || essence.starts_with("audio/")
    {
        return false;
    }
    if let Some(name) = doc.file_name.as_deref() {
        let lower = name.trim().to_ascii_lowercase();
        let ext = lower.rsplit('.').next().unwrap_or_default();
        if TEXT_EXTENSIONS.contains(&ext) {
            return true;
        }
    }
    essence.starts_with("text/")
        || matches!(
            essence.as_str(),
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

/// Builds a document candidate from the message or its replied-to message.
pub(crate) fn candidate(message: &Message, reply_ignored: bool) -> Option<DocCandidate> {
    if let Some(doc) = message
        .document()
        .filter(|document| is_text_document(document))
    {
        let name = sanitize_doc_name(doc.file_name.as_deref());
        return Some(DocCandidate {
            file_id: doc.file.id.clone(),
            name,
            from_reply: false,
            author_id: message.from.as_ref().map(|user| user.id),
            author: None,
        });
    }
    if reply_ignored {
        return None;
    }
    let reply = message.reply_to_message()?;
    let doc = reply
        .document()
        .filter(|document| is_text_document(document))?;
    let name = sanitize_doc_name(doc.file_name.as_deref());
    let author = reply.from.as_ref().map(display_author_name);
    Some(DocCandidate {
        file_id: doc.file.id.clone(),
        name,
        from_reply: true,
        author_id: reply.from.as_ref().map(|user| user.id),
        author,
    })
}

/// Reports whether the message carries a usable text document.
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
        Some(chat) => chat.followup_active(message.chat.id).await,
        None => false,
    }
}

/// A turn that carries no document.
const fn no_document() -> DocTurn {
    DocTurn {
        text: None,
        quoted: false,
    }
}

/// Downloads and decodes a text document for the chat model.
///
/// Binary files with NUL bytes are skipped; ignored senders, non-owner private
/// chats, and disabled groups never pay for a download.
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
    let Some(bytes) = download_raw_file(bot, &cand.file_id, DOC_MAX_BYTES).await else {
        return no_document();
    };
    let Some(block) = format_doc_block(&cand, &bytes) else {
        return no_document();
    };
    let foreign = cand.from_reply || (cand.author_id.is_some() && cand.author_id != sender_id);
    if foreign && !cand.from_reply && (detect_flags(&block) & (FLAG_INJECTION | FLAG_SECRET)) != 0 {
        return no_document();
    }
    let merged = if typed.trim().is_empty() {
        block
    } else {
        format!("{typed}\n{block}")
    };
    DocTurn {
        text: Some(merged),
        quoted: foreign,
    }
}

/// Renders the document as a labeled, size-bounded block.
pub(crate) fn format_doc_block(cand: &DocCandidate, bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || bytes.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(bytes);
    let cleaned = text.replace('\r', "");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let total_chars = trimmed.chars().count();
    let body = match trimmed.char_indices().nth(DOC_MAX_CHARS) {
        Some((idx, _)) => format!(
            "{}\n...[обрезано до {DOC_MAX_CHARS} из {total_chars} симв.]",
            trimmed.get(..idx).unwrap_or(trimmed)
        ),
        None => trimmed.to_owned(),
    };
    let head = cand.author.as_deref().map_or_else(
        || format!("[файл {}]:\n", cand.name),
        |author| format!("[файл {}, {author}]:\n", cand.name),
    );
    Some(format!("{head}{body}"))
}
