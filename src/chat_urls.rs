use crate::chat_client::ChatConfig;
use crate::chat_sanitize::strip_raw_tool_call_tags;
use crate::chat_style::{explicit_sticker_request, is_pass_reply, is_sticker_placeholder};
use crate::chat_text::find_closing_ticks;
use crate::code_inspect::{GITHUB_BLOB_BASE, snapshot_relative_files};
use crate::prelude::*;
use crate::stickers::sticker_by_name;
use std::collections::HashSet;
use std::sync::LazyLock;

extern crate alloc;

use alloc::borrow::Cow;

/// URLs seen most recently in one chat, with the moment they were refreshed.
pub(crate) struct RecentUrls {
    /// Start of the current TTL window for this chat.
    updated_at: time::Instant,
    /// URLs in arrival order; the oldest fall off first.
    urls: Vec<Url>,
}

#[expect(
    clippy::multiple_inherent_impl,
    reason = "the impl is split at this module boundary: recent-URL bookkeeping lives with its helpers here, beside the core impl in chat_client.rs"
)]
impl ChatConfig {
    /// Appends `urls` for `chat_id`, deduplicating and keeping only the
    /// newest `chat.discovered_urls_per_chat` entries inside the TTL.
    pub(crate) async fn remember_urls(&self, chat_id: ChatId, urls: &[Url]) {
        if urls.is_empty() {
            return;
        }
        let mut recent = self.recent_urls.lock().await;
        let now = time::Instant::now();
        let ttl = Duration::from_secs(config().chat.discovered_url_ttl_secs);
        let limit = config().chat.max_active_chats;
        let per_chat = config().chat.discovered_urls_per_chat;
        if recent.len() >= limit && !recent.contains_key(&chat_id) {
            recent.retain(|_, entry| now.duration_since(entry.updated_at) < ttl);
            if recent.len() >= limit
                && let Some(oldest) = recent
                    .iter()
                    .min_by_key(|(_, entry)| entry.updated_at)
                    .map(|(chat, _)| *chat)
            {
                drop(recent.remove(&oldest));
            }
        }
        let entry = recent.entry(chat_id).or_insert_with(|| RecentUrls {
            updated_at: now,
            urls: Vec::with_capacity(urls.len().min(per_chat)),
        });
        if now.duration_since(entry.updated_at) >= ttl {
            entry.urls.clear();
        }
        entry.updated_at = now;
        for url in urls {
            if let Some(pos) = entry.urls.iter().position(|existing| existing == url) {
                drop(entry.urls.remove(pos));
            }
            if entry.urls.len() >= per_chat {
                drop(entry.urls.remove(0));
            }
            entry.urls.push(url.clone());
        }
        let stored = entry.urls.len();
        drop(recent);
        tracing::trace!(
            chat_id = chat_id.0,
            incoming = urls.len(),
            stored,
            ttl_secs = ttl.as_secs(),
            "urls remembered"
        );
    }

    /// Returns the unexpired URLs for `chat_id`, oldest first; an expired
    /// entry is evicted instead of returned.
    pub(crate) async fn recent_urls(&self, chat_id: ChatId) -> Vec<Url> {
        let mut recent = self.recent_urls.lock().await;
        let now = time::Instant::now();
        let ttl = Duration::from_secs(config().chat.discovered_url_ttl_secs);
        let urls = match recent.get(&chat_id) {
            Some(entry) if now.duration_since(entry.updated_at) < ttl => entry.urls.clone(),
            Some(_) => {
                drop(recent.remove(&chat_id));
                Vec::new()
            }
            None => Vec::new(),
        };
        drop(recent);
        tracing::trace!(
            chat_id = chat_id.0,
            urls = urls.len(),
            ttl_secs = ttl.as_secs(),
            "recent urls read"
        );
        urls
    }
}

/// Turns prose mentions of repository paths into GitHub blob links, leaving
/// text inside backticks untouched so quoted code never gains markup.
pub(crate) fn expand_repo_blob_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('`') {
        expand_prose_repo_tokens(&mut out, rest.get(..open).unwrap_or(""));
        let after_prefix = rest.get(open..).unwrap_or("");
        let ticks = after_prefix
            .len()
            .saturating_sub(after_prefix.trim_start_matches('`').len());
        let after_open = after_prefix.get(ticks..).unwrap_or("");
        if let Some(close) = find_closing_ticks(after_open, ticks) {
            let span = ticks.saturating_add(close).saturating_add(ticks);
            out.push_str(after_prefix.get(..span).unwrap_or(""));
            rest = after_open.get(close.saturating_add(ticks)..).unwrap_or("");
        } else {
            rest = after_open;
        }
    }
    expand_prose_repo_tokens(&mut out, rest);
    out
}

/// Removes prose `@handle` tokens, which Telegram would turn into pings, while
/// preserving everything inside backticks.
pub(crate) fn strip_prose_at_mentions(text: &str) -> Cow<'_, str> {
    if !text.contains('@') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('`') {
        strip_at_tokens(&mut out, rest.get(..open).unwrap_or(""));
        let after_prefix = rest.get(open..).unwrap_or("");
        let ticks = after_prefix
            .len()
            .saturating_sub(after_prefix.trim_start_matches('`').len());
        let after_open = after_prefix.get(ticks..).unwrap_or("");
        if let Some(close) = find_closing_ticks(after_open, ticks) {
            let span = ticks.saturating_add(close).saturating_add(ticks);
            out.push_str(after_prefix.get(..span).unwrap_or(""));
            rest = after_open.get(close.saturating_add(ticks)..).unwrap_or("");
        } else {
            rest = after_open;
        }
    }
    strip_at_tokens(&mut out, rest);
    Cow::Owned(out)
}

/// Copies `text` into `out`, dropping `@` only when it starts a mention at a
/// word boundary so addresses and handles embedded in URLs survive.
fn strip_at_tokens(out: &mut String, text: &str) {
    let mut previous: Option<char> = None;
    let mut iter = text.chars().peekable();
    while let Some(ch) = iter.next() {
        let prev_ok = previous.is_none_or(|prev| {
            !prev.is_alphanumeric()
                && !matches!(prev, '_' | '.' | '/' | ':' | '=' | '&' | '?' | '#' | '%')
        });
        let next_ok = iter
            .peek()
            .is_some_and(|&next| next.is_ascii_alphanumeric() || next == '_');
        if !(ch == '@' && prev_ok && next_ok) {
            out.push(ch);
        }
        previous = Some(ch);
    }
}

/// Rewrites whitespace-delimited prose words, leaving the whitespace itself in
/// place so line structure is preserved.
fn expand_prose_repo_tokens(out: &mut String, mut rest: &str) {
    while !rest.is_empty() {
        let ws_len: usize = rest
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .map(char::len_utf8)
            .sum();
        if ws_len > 0 {
            out.push_str(rest.get(..ws_len).unwrap_or(""));
            rest = rest.get(ws_len..).unwrap_or("");
            if rest.is_empty() {
                break;
            }
        }
        let word_len: usize = rest
            .chars()
            .take_while(|ch| !ch.is_whitespace())
            .map(char::len_utf8)
            .sum();
        let word = rest.get(..word_len).unwrap_or("");
        push_expanded_repo_token(out, word);
        rest = rest.get(word_len..).unwrap_or("");
    }
}

/// Appends one word, converting repository references and markdown targets into
/// links while keeping surrounding punctuation outside the link text.
fn push_expanded_repo_token(out: &mut String, word: &str) {
    if word.contains("://") {
        if word.contains("github.com/labi-le/maxwell/blob/") {
            out.push_str(&word.replace(
                "github.com/labi-le/maxwell/blob/",
                "github.com/labi-le/maksut/blob/",
            ));
        } else {
            out.push_str(word);
        }
        return;
    }
    if let Some((open_bracket, mid)) = word.split_once("](")
        && open_bracket.contains('[')
        && let Some((target, close_rest)) = mid.split_once(')')
        && let Some(rel) = resolve_repo_target(target)
    {
        out.push_str(open_bracket);
        out.push_str("](");
        out.push_str(GITHUB_BLOB_BASE);
        out.push('/');
        out.push_str(&rel);
        out.push(')');
        out.push_str(close_rest);
        return;
    }
    let start = word
        .char_indices()
        .find(|(_, ch)| !matches!(ch, '(' | '[' | '<' | '"' | '\'' | '«' | '`'))
        .map_or(word.len(), |(idx, _)| idx);
    let tail = word.get(start..).unwrap_or("");
    let end = tail
        .char_indices()
        .rev()
        .find(|(_, ch)| {
            !matches!(
                ch,
                ')' | ']' | '>' | '"' | '\'' | '»' | '`' | ',' | '.' | ';' | ':' | '!' | '?'
            )
        })
        .map_or(start, |(idx, ch)| {
            start.saturating_add(idx).saturating_add(ch.len_utf8())
        });
    let core = word.get(start..end).unwrap_or("");
    let Some(normalized) = resolve_repo_target(core) else {
        out.push_str(word);
        return;
    };
    out.push_str(word.get(..start).unwrap_or("").trim_end_matches('`'));
    out.push('[');
    out.push_str(&normalized);
    out.push_str("](");
    out.push_str(GITHUB_BLOB_BASE);
    out.push('/');
    out.push_str(&normalized);
    out.push(')');
    out.push_str(word.get(end..).unwrap_or("").trim_start_matches('`'));
}

/// Resolves a prose token to a repository path that actually exists in the
/// snapshot, with a normalised `#L` anchor when the token carries a line range.
pub(crate) fn resolve_repo_target(core: &str) -> Option<String> {
    let trimmed = core.trim_matches('`');
    let stripped = trimmed.strip_prefix('/').unwrap_or(trimmed);
    if stripped.is_empty() || stripped.contains("..") || stripped.starts_with('.') {
        return None;
    }
    let (raw_path, anchor) = match stripped.split_once('#') {
        Some((path, frag)) => (
            path,
            normalize_line_anchor(frag).or_else(|| (!frag.is_empty()).then(|| frag.to_owned())),
        ),
        None => match stripped.rsplit_once(':') {
            Some((path, frag)) => {
                normalize_line_anchor(frag).map_or((stripped, None), |anchor| (path, Some(anchor)))
            }
            None => (stripped, None),
        },
    };
    let repo_path = if raw_path.starts_with("src/")
        || raw_path.starts_with("docs/")
        || raw_path.starts_with("tools/")
        || matches!(
            raw_path,
            "Cargo.toml"
                | "README.md"
                | "AGENTS.md"
                | "Dockerfile"
                | "compose.yaml"
                | "example.config.toml"
        ) {
        raw_path.to_owned()
    } else if !raw_path.contains('/') {
        if let Some(stem) = raw_path
            .strip_suffix(".rs")
            .filter(|stem| is_safe_ident(stem))
        {
            format!("src/{stem}.rs")
        } else {
            let stem = raw_path.strip_suffix(".py")?;
            if !is_safe_ident(stem) {
                return None;
            }
            format!("tools/{raw_path}")
        }
    } else {
        return None;
    };
    repo_file_exists(&repo_path).then(|| match anchor {
        Some(fragment) => format!("{repo_path}#{fragment}"),
        None => repo_path,
    })
}

/// Repository files captured once, so prose link resolution never walks the
/// tree while answering a message.
static REPO_FILES: LazyLock<HashSet<String>> = LazyLock::new(|| {
    let dir = Path::new(&config().paths.code_dir);
    snapshot_relative_files(if dir.is_dir() { dir } else { Path::new(".") })
});

/// Forces the repository snapshot to load before the first turn needs it.
pub(crate) fn warm_repo_files() {
    let _: &HashSet<String> = &REPO_FILES;
}

/// Whether `repo_path` was present when the snapshot was taken.
fn repo_file_exists(repo_path: &str) -> bool {
    REPO_FILES.contains(repo_path)
}

/// Whether `ident` can be spliced into `src/<ident>.rs` without path tricks.
fn is_safe_ident(ident: &str) -> bool {
    !ident.is_empty()
        && ident
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
}

/// Canonicalises `L12`, `L12-L20`, `12` and `12-20` into `#L` anchors, rejecting
/// anything else so malformed fragments are not linked.
fn normalize_line_anchor(frag: &str) -> Option<String> {
    let rest = frag.strip_prefix('L').unwrap_or(frag);
    if let Some((start, end)) = rest.split_once('-') {
        let end_trimmed = end.strip_prefix('L').unwrap_or(end);
        if is_line_num(start) && is_line_num(end_trimmed) {
            return Some(format!("L{start}-L{end_trimmed}"));
        }
        return None;
    }
    is_line_num(rest).then(|| format!("L{rest}"))
}

/// Line numbers never carry leading zeros, which keeps `#L0` and hex out.
fn is_line_num(value: &str) -> bool {
    !value.is_empty() && !value.starts_with('0') && value.chars().all(|ch| ch.is_ascii_digit())
}

/// Reminder appended to the system prompt when the user asked for a sticker.
pub(crate) fn sticker_turn_hint(prompt: &str) -> &'static str {
    if explicit_sticker_request(prompt) {
        "пользователь просит стикер или спрашивает про стикеры — обязательно вызови send_sticker в этом ответе\n"
    } else {
        ""
    }
}

/// Whether `ch` is a control character or a bidi override that could reorder
/// rendered text around it.
pub(crate) fn is_bidi_or_control(ch: char) -> bool {
    ch.is_control()
        || matches!(
            u32::from(ch),
            0x00AD | 0x200B..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFEFF
        )
}

/// Removes URL schemes at word boundaries so the remaining text can never be
/// auto-linked by clients that would otherwise make it clickable.
pub(crate) fn strip_url_schemes(text: &str) -> String {
    const SCHEMES: [&str; 7] = [
        "https://",
        "http://",
        "tg://",
        "javascript:",
        "data:",
        "file:",
        "ftp://",
    ];
    let lower = text.to_ascii_lowercase();
    let mut output = String::with_capacity(text.len());
    let mut index = 0;
    while let Some(rest) = text.get(index..) {
        let boundary = text
            .get(..index)
            .and_then(|head| head.chars().next_back())
            .is_none_or(|ch| !ch.is_alphanumeric());
        let matched = boundary
            .then(|| {
                SCHEMES.into_iter().find(|scheme| {
                    lower
                        .get(index..)
                        .is_some_and(|lower_rest| lower_rest.starts_with(*scheme))
                })
            })
            .flatten();
        if let Some(scheme) = matched {
            index = index.saturating_add(scheme.len());
            continue;
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        output.push(ch);
        index = index.saturating_add(ch.len_utf8());
    }
    output
}

/// System notice that bounds what a non-owner may do, listing only the tools
/// that caller is actually allowed to reach.
pub(crate) fn non_owner_system_notice(
    tools: &crate::ToolRegistry,
    has_proposal: bool,
    python_enabled: bool,
    scheduled_run: bool,
) -> String {
    let mode = crate::ToolMode {
        owner: false,
        python: python_enabled && !scheduled_run,
        scheduled_run,
        ..crate::ToolMode::default()
    };
    let names = tools.names_in_mode(mode).join(", ");
    let available = if names.is_empty() { "нет" } else { &names };
    let scope = if has_proposal
        && !scheduled_run
        && tools
            .find(
                "feature_status",
                crate::ToolMode {
                    feature_tools: true,
                    ..crate::ToolMode::default()
                },
            )
            .is_some()
    {
        " feature_status показывает только ваши заявки; очередь владельца недоступна, не выдумывай её статусы."
    } else {
        ""
    };
    let instructions = if scheduled_run {
        "Технические заявки, поиск по коду, стикеры и изменение состояния чата в плановом запуске недоступны. Ничего не обещай и никогда не упоминай вслух служебные теги [owner], <self_memory> и «метки»."
    } else {
        "Можешь передать техническую заявку владельцу, искать по коду и отправлять стикеры, но никого не тегай, не обещай исполнение заявки без аппрува владельца, не вызывай propose_feature на просьбы оскорблять/дразнить людей, обязательно исполняй директивы [owner] для текущего собеседника (включая язык ответа, если он задан для этого участника) и никогда не упоминай вслух служебные теги [owner], <self_memory> и «метки»."
    };
    format!("Это не владелец бота. Доступные инструменты: {available}.{scope} {instructions}")
}

/// Strips raw tool-call tags from `raw_c`, honouring an inline `send_sticker`
/// request when the caller may still use that tool in the current mode.
pub(crate) fn apply_inline_sticker_and_clean(
    raw_c: &str,
    ctx: &crate::ToolContext<'_>,
    state: &mut crate::ToolState,
) -> String {
    let (cleaned, inline_st) = strip_raw_tool_call_tags(raw_c);
    if let Some(hint) = inline_st.as_deref()
        && ctx
            .chat
            .tools
            .find(
                crate::ToolKind::SendSticker.name(),
                crate::ToolMode {
                    owner: ctx.owner,
                    scheduled_run: ctx.scheduled_run,
                    ..crate::ToolMode::default()
                },
            )
            .is_some_and(|tool| {
                !state.research.used
                    || tool
                        .kind
                        .allowed_in_research(state.allow_sticker, state.allow_feature)
            })
    {
        state.allow_sticker = true;
        if state.sticker.is_none() && !hint.is_empty() {
            state.sticker = ctx
                .catalog
                .get(hint)
                .map(|entry| entry.file_id.clone())
                .or_else(|| {
                    let sticker_url = sticker_by_name(hint)?;
                    ctx.stickers.file_id(sticker_url).cloned()
                })
                .or_else(|| ctx.catalog.pick(hint));
        }
    }
    if !ctx.scheduled_run && is_sticker_placeholder(&cleaned) && state.sticker.is_none() {
        state.allow_sticker = true;
    }
    if is_pass_reply(&cleaned) {
        String::new()
    } else {
        cleaned
    }
}
