//! Text primitives, fence-aware chunking, prose/code flattening, and HTML rendering.
use crate::chat_sanitize::strip_raw_tool_call_tags;
use crate::chat_urls::{resolve_repo_target, strip_prose_at_mentions};
use crate::code_inspect::GITHUB_BLOB_BASE;
use crate::config::config;
use core::iter::repeat_n;
use core::mem::take;

/// Allocator-backed `Cow` used without the `std` re-export.
extern crate alloc;

use self::alloc::borrow::Cow;

/// Moves the pending chunk into `sink`, re-closing any fence left open.
fn flush_chunk(
    sink: &mut Vec<String>,
    cur: &mut String,
    inside_code: bool,
    ticks: usize,
    hdr: &str,
) {
    if cur.trim().is_empty() {
        return;
    }
    let mut chunk = take(cur);
    if inside_code {
        chunk.push('\n');
        chunk.extend(repeat_n('`', ticks));
        cur.push_str(hdr);
    }
    sink.push(chunk);
}

/// Splits text into chunks that fit the configured reply limit, re-opening any
/// fence left open across a boundary.
pub(crate) fn split_message(text: &str) -> Vec<String> {
    let max_chars = config().chat.reply_max_chars;
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut in_code = false;
    let mut fence_ticks: usize = 0;
    let mut fence_header = String::new();
    for line in text.lines() {
        let reserve = if in_code {
            fence_ticks.saturating_add(1_usize)
        } else {
            0
        };
        let budget = max_chars.saturating_sub(reserve).max(1);
        if line.chars().count() > budget {
            flush_chunk(
                &mut chunks,
                &mut current,
                in_code,
                fence_ticks,
                &fence_header,
            );
            let mut rest = line;
            while rest.chars().count() > budget {
                let prefix = if current.is_empty() {
                    0
                } else {
                    current.chars().count().saturating_add(1)
                };
                let step = budget.saturating_sub(prefix).max(1);
                let split = rest.char_indices().nth(step).map_or(rest.len(), |(i, _)| i);
                let Some((head, tail)) = rest.split_at_checked(split) else {
                    break;
                };
                push_line(&mut current, head);
                flush_chunk(
                    &mut chunks,
                    &mut current,
                    in_code,
                    fence_ticks,
                    &fence_header,
                );
                rest = tail;
            }
            push_line(&mut current, rest);
            continue;
        }
        if current
            .chars()
            .count()
            .saturating_add(usize::from(!current.is_empty()))
            .saturating_add(line.chars().count())
            > budget
        {
            flush_chunk(
                &mut chunks,
                &mut current,
                in_code,
                fence_ticks,
                &fence_header,
            );
        }
        push_line(&mut current, line);
        if in_code {
            if is_fence_close(line, fence_ticks) {
                in_code = false;
                fence_ticks = 0;
                fence_header.clear();
            }
            continue;
        }
        if let Some(ticks) = fence_open_ticks(line) {
            in_code = true;
            fence_ticks = ticks;
            let lang = fence_language(line, ticks);
            fence_header = format!("{}{lang}", "`".repeat(ticks));
        }
    }
    if !current.trim().is_empty() {
        chunks.push(current);
    }
    tracing::debug!(
        chunks = chunks.len(),
        chars = text.chars().count(),
        "message split"
    );
    chunks
}

/// Flattens reply text while preserving fenced code blocks and normalizing
/// wide dashes.
pub(crate) fn flatten_reply_text(text: &str) -> String {
    let (cleaned_input, _) = strip_raw_tool_call_tags(text);
    let mut out = String::with_capacity(cleaned_input.len());
    let mut in_code = false;
    let mut fence_ticks = 0;
    let mut pending_blank = false;
    for line in cleaned_input.lines() {
        let trimmed_line = line.trim_end_matches('\r');
        if in_code {
            push_line(&mut out, trimmed_line.trim_end());
            in_code = !is_fence_close(trimmed_line, fence_ticks);
        } else if let Some(ticks) = fence_open_ticks(trimmed_line) {
            if pending_blank && !out.is_empty() {
                out.push('\n');
                pending_blank = false;
            }
            push_line(&mut out, trimmed_line.trim_end());
            in_code = true;
            fence_ticks = ticks;
        } else {
            let trimmed = trimmed_line.trim_end();
            if trimmed.trim().is_empty() {
                if !out.is_empty() {
                    pending_blank = true;
                }
            } else {
                if pending_blank && !out.is_empty() {
                    out.push('\n');
                    pending_blank = false;
                }
                let row = if is_markdown_table_row(trimmed) {
                    trimmed
                } else {
                    trimmed.trim_start()
                };
                let prose = if row.contains(['—', '–']) {
                    Cow::Owned(row.replace(['—', '–'], "-"))
                } else {
                    Cow::Borrowed(row)
                };
                let expanded = expand_repo_blob_links(&prose);
                push_line(&mut out, &strip_prose_at_mentions(&expanded));
            }
        }
    }
    out
}

/// Renders supported markdown constructs as Telegram HTML, or `None` when the
/// text needs no formatting.
pub(crate) fn render_telegram_html(text: &str) -> Option<String> {
    let has_table = has_markdown_table(text);
    if !text.contains('`')
        && !text.contains("](")
        && !text.contains("**")
        && !has_table
        && !text
            .lines()
            .any(|line| markdown_heading_body(line).is_some())
    {
        return None;
    }
    let mut out = String::with_capacity(text.len().saturating_add(32));
    let mut code = String::new();
    let mut table: Vec<String> = Vec::new();
    let mut lang = String::new();
    let mut in_code = false;
    let mut fence_ticks = 0;
    let mut formatted = false;
    let flush_table = |html_out: &mut String, rows: &mut Vec<String>, did_format: &mut bool| {
        if rows.len() >= 2 {
            let mut block =
                String::with_capacity(rows.iter().map(|row| row.len().saturating_add(1)).sum());
            for (idx, row) in rows.iter().enumerate() {
                if idx > 0 {
                    block.push('\n');
                }
                push_escaped_html(&mut block, row);
            }
            push_html_pre(html_out, "", &block);
            *did_format = true;
            rows.clear();
            return;
        }
        if let Some(single) = rows.pop() {
            let (rendered, line_has_code) = render_inline_code_html(&single);
            *did_format |= line_has_code;
            push_line(html_out, &rendered);
        }
    };
    for line in text.lines() {
        let trimmed_line = line.trim_end_matches('\r');
        if in_code {
            if is_fence_close(trimmed_line, fence_ticks) {
                push_html_pre(&mut out, &lang, &code);
                code.clear();
                lang.clear();
                in_code = false;
                formatted = true;
            } else {
                if !code.is_empty() {
                    code.push('\n');
                }
                code.push_str(&escape_html(trimmed_line));
            }
        } else if let Some(ticks) = fence_open_ticks(trimmed_line) {
            flush_table(&mut out, &mut table, &mut formatted);
            in_code = true;
            fence_ticks = ticks;
            lang = fence_language(trimmed_line, ticks);
        } else if has_table && is_markdown_table_row(trimmed_line) {
            table.push(trimmed_line.trim_end().to_owned());
        } else {
            flush_table(&mut out, &mut table, &mut formatted);
            if let Some(heading) = markdown_heading_body(trimmed_line) {
                let (rendered, _) = render_inline_code_html(heading);
                push_line(&mut out, &format!("<b>{rendered}</b>"));
                formatted = true;
            } else {
                let (rendered, line_has_code) = render_inline_code_html(trimmed_line);
                formatted |= line_has_code;
                push_line(&mut out, &rendered);
            }
        }
    }
    flush_table(&mut out, &mut table, &mut formatted);
    if in_code {
        push_html_pre(&mut out, &lang, &code);
        formatted = true;
    }
    formatted.then_some(out)
}

/// Extracts a short, safe language token from a fence opener.
fn fence_language(line: &str, ticks: usize) -> String {
    let trimmed = line.trim_start();
    let rest = trimmed.get(ticks..).unwrap_or("").trim();
    let token = rest.split_whitespace().next().unwrap_or("");
    token
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '+'))
        .take(32)
        .collect()
}

/// Appends a preformatted code block, using `lang` as the CSS class when present.
fn push_html_pre(out: &mut String, lang: &str, escaped_code: &str) {
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str("<pre><code");
    if !lang.is_empty() {
        out.push_str(" class=\"language-");
        out.push_str(lang);
        out.push('"');
    }
    out.push('>');
    out.push_str(escaped_code);
    out.push_str("</code></pre>");
}

/// Renders inline code and links in one line, reporting whether any markup was produced.
fn render_inline_code_html(line: &str) -> (String, bool) {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    let mut formatted = false;
    while let Some(open) = rest.find('`') {
        formatted |= push_prose_with_links_html(&mut out, rest.get(..open).unwrap_or(""));
        let after_prefix = rest.get(open..).unwrap_or("");
        let ticks = after_prefix
            .len()
            .saturating_sub(after_prefix.trim_start_matches('`').len());
        let after_open = after_prefix.get(ticks..).unwrap_or("");
        if let Some(close) = find_closing_ticks(after_open, ticks) {
            let span = after_open.get(..close).unwrap_or("");
            let inner =
                if ticks > 1 && span.starts_with(' ') && span.ends_with(' ') && span.len() > 2 {
                    span.get(1..span.len().saturating_sub(1)).unwrap_or(span)
                } else {
                    span
                };
            if inner.trim().is_empty() {
                out.extend(repeat_n('`', ticks.saturating_mul(2)));
            } else {
                out.push_str("<code>");
                push_escaped_html(&mut out, inner);
                out.push_str("</code>");
                formatted = true;
            }
            rest = after_open.get(close.saturating_add(ticks)..).unwrap_or("");
        } else {
            rest = after_open;
        }
    }
    formatted |= push_prose_with_links_html(&mut out, rest);
    (out, formatted)
}

/// Returns the text of an ATX heading one to four hashes deep.
fn markdown_heading_body(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let hashes = trimmed
        .len()
        .saturating_sub(trimmed.trim_start_matches('#').len());
    if !(1..=4).contains(&hashes) {
        return None;
    }
    let rest = trimmed.get(hashes..)?.strip_prefix(' ')?.trim();
    (!rest.is_empty()).then_some(rest)
}

/// Reports whether a line looks like part of a markdown or box-drawing table.
fn is_markdown_table_row(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.matches('|').count() >= 3 {
        return true;
    }
    if trimmed
        .chars()
        .any(|ch| matches!(ch, '█' | '▓' | '▒' | '░'))
    {
        return true;
    }
    trimmed.chars().count() <= 96
        && !trimmed.contains("http://")
        && !trimmed.contains("https://")
        && trimmed
            .split("  ")
            .filter(|col| !col.trim().is_empty())
            .count()
            >= 3
}

/// Reports whether the text contains at least two consecutive table rows.
fn has_markdown_table(text: &str) -> bool {
    text.lines()
        .scan(0_usize, |run, line| {
            *run = if is_markdown_table_row(line) {
                run.saturating_add(1)
            } else {
                0
            };
            Some(*run >= 2)
        })
        .any(|ok| ok)
}

/// Renders `**bold**` spans in prose, reporting whether any span was closed.
fn push_prose_with_bold_html(out: &mut String, text: &str) -> bool {
    let mut rest = text;
    let mut formatted = false;
    while let Some(open) = rest.find("**") {
        push_escaped_html(out, rest.get(..open).unwrap_or(""));
        let after_open = rest.get(open.saturating_add(2)..).unwrap_or("");
        if let Some(close) = after_open.find("**") {
            let span = after_open.get(..close).unwrap_or("").trim();
            if !span.is_empty() && !span.contains('\n') {
                out.push_str("<b>");
                push_escaped_html(out, span);
                out.push_str("</b>");
                formatted = true;
                rest = after_open.get(close.saturating_add(2)..).unwrap_or("");
                continue;
            }
        }
        out.push_str("**");
        rest = after_open;
    }
    push_escaped_html(out, rest);
    formatted
}

/// Renders `[label](url)` links after bold spans, reporting whether any link was closed.
fn push_prose_with_links_html(out: &mut String, text: &str) -> bool {
    let mut rest = text;
    let mut formatted = false;
    while let Some(open) = rest.find('[') {
        formatted |= push_prose_with_bold_html(out, rest.get(..open).unwrap_or(""));
        let after_open = rest.get(open.saturating_add(1)..).unwrap_or("");
        let Some(mid) = after_open.find("](") else {
            out.push('[');
            formatted |= push_prose_with_bold_html(out, after_open);
            return formatted;
        };
        let label = after_open.get(..mid).unwrap_or("").trim();
        let after_mid = after_open.get(mid.saturating_add(2)..).unwrap_or("");
        if let Some(close) = after_mid.find(')') {
            let raw_url = after_mid.get(..close).unwrap_or("").trim();
            let resolved = resolve_repo_target(raw_url).map_or(Cow::Borrowed(raw_url), |rel| {
                Cow::Owned(format!("{GITHUB_BLOB_BASE}/{rel}"))
            });
            if !label.is_empty()
                && !label.contains('\n')
                && (resolved.starts_with("https://") || resolved.starts_with("http://"))
                && !resolved.chars().any(char::is_whitespace)
            {
                out.push_str("<a href=\"");
                push_escaped_html_attr(out, &resolved);
                out.push_str("\">");
                push_escaped_html(out, label);
                out.push_str("</a>");
                formatted = true;
                rest = after_mid.get(close.saturating_add(1)..).unwrap_or("");
                continue;
            }
        }
        out.push('[');
        rest = after_open;
    }
    formatted |= push_prose_with_bold_html(out, rest);
    formatted
}

/// Appends text escaped for a double-quoted HTML attribute.
fn push_escaped_html_attr(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

/// Finds the first backtick run of exactly `ticks` length.
pub(crate) fn find_closing_ticks(text: &str, ticks: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes.get(i) == Some(&b'`') {
            let mut run = 1;
            while bytes.get(i.saturating_add(run)) == Some(&b'`') {
                run = run.saturating_add(1);
            }
            if run == ticks {
                return Some(i);
            }
            i = i.saturating_add(run);
        } else {
            i = i.saturating_add(1);
        }
    }
    None
}

/// Escapes text for HTML body content.
pub(crate) fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    push_escaped_html(&mut out, text);
    out
}

/// Appends text with HTML body characters escaped.
fn push_escaped_html(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

/// Reports whether the text ends with an unclosed code fence.
pub(crate) fn ends_inside_fence(text: &str) -> bool {
    text.lines()
        .fold((false, 0), |(in_code, ticks), line| {
            if in_code {
                (!is_fence_close(line, ticks), ticks)
            } else {
                fence_open_ticks(line).map_or((false, 0), |open_ticks| (true, open_ticks))
            }
        })
        .0
}

/// Returns the backtick count of an opening fence of three to eight backticks.
pub(crate) fn fence_open_ticks(line: &str) -> Option<usize> {
    let trimmed = line.trim_start();
    let ticks = trimmed
        .len()
        .saturating_sub(trimmed.trim_start_matches('`').len());
    (3..=8).contains(&ticks).then_some(ticks)
}

/// Reports whether a line closes a fence opened with `open_ticks` backticks.
pub(crate) fn is_fence_close(line: &str, open_ticks: usize) -> bool {
    let trimmed = line.trim();
    trimmed.len() >= open_ticks && trimmed.bytes().all(|byte| byte == b'`')
}

/// Appends a line, inserting a newline unless the buffer is empty.
fn push_line(out: &mut String, line: &str) {
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(line);
}

pub(crate) use crate::chat_urls::expand_repo_blob_links;
/// Truncates text to at most `max_chars` characters at a word boundary.
pub(crate) fn shorten(text: &str, max_chars: usize) -> &str {
    let Some(head) = text
        .char_indices()
        .nth(max_chars)
        .and_then(|(i, _)| text.get(..i))
    else {
        return text;
    };
    head.rfind(char::is_whitespace)
        .and_then(|i| head.get(..i))
        .map(str::trim_end)
        .filter(|trimmed| !trimmed.is_empty())
        .unwrap_or_else(|| head.trim_end())
}

/// Returns an owned copy of the prefix selected by [`shorten`].
pub(crate) fn truncate_text(text: &str, max_chars: usize) -> String {
    shorten(text, max_chars).to_owned()
}

pub(crate) use crate::chat_urls::{is_bidi_or_control, strip_url_schemes};
pub(crate) use crate::time_fmt::format_weekday_time;
