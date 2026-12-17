use crate::prelude::*;
use crate::read_url::{ReadUrlError, truncate_chars, validate_url};
use crate::read_url_telegram::extract_telegram_channel;
use crate::research_attachments::source_attachment_url;
use dom_query::Document;
use dom_smoothie::{Config, Readability, TextMode};

/// Extracts the main text and title from an HTML page.
///
/// # Errors
///
/// Returns `TooComplex` when the page exceeds the configured element or depth
/// limits.
pub(crate) fn extract_html_with_links(
    html: &str,
    url: &Url,
    links: &mut Vec<(String, Url)>,
) -> Result<(Option<String>, String), ReadUrlError> {
    if html_is_too_complex(html) {
        tracing::debug!(method = "reject", reason = "too_complex", "html extraction");
        return Err(ReadUrlError::TooComplex);
    }
    // Readability parses synchronously: its tendril-backed article is not Send.
    let document = Document::from(html);
    collect_document_links(&document, url, links);
    if let Some(extracted) = telegram_article(&document, url, links.len()) {
        return Ok(extracted);
    }
    let stripped = strip_chrome(document);
    let title = stripped.select_single("title").text().to_string();
    let trimmed_title = title.trim().to_owned();
    if let Some(extracted) = readability_text(&stripped, url, links.len()) {
        return Ok(extracted);
    }
    // A readability failure must not turn a simple page into an error.
    let fallback = fallback_text(&stripped);
    log_extraction("fallback", fallback.chars().count(), links.len());
    Ok((
        (!trimmed_title.is_empty()).then_some(trimmed_title),
        fallback,
    ))
}

/// Extracts a Telegram channel article, logging the chosen method.
fn telegram_article(
    document: &Document,
    url: &Url,
    link_count: usize,
) -> Option<(Option<String>, String)> {
    let (tg_title, tg_text) = extract_telegram_channel(document, url)?;
    log_extraction("telegram", tg_text.chars().count(), link_count);
    Some((tg_title, tg_text))
}

/// Runs readability and returns its title and text, logging the chosen method.
fn readability_text(
    stripped: &Document,
    url: &Url,
    link_count: usize,
) -> Option<(Option<String>, String)> {
    let (page_title, chosen) = readability_article(stripped, url)?;
    log_extraction("readability", chosen.chars().count(), link_count);
    Some(((!page_title.is_empty()).then_some(page_title), chosen))
}

/// Logs the extraction method and the size of its output.
fn log_extraction(method: &str, chars: usize, links: usize) {
    tracing::debug!(method, chars, links, "html extraction");
}

/// Runs readability on the stripped document and returns title and text.
fn readability_article(stripped: &Document, url: &Url) -> Option<(String, String)> {
    let cleaned = stripped.html().to_string();
    let config = Config {
        text_mode: TextMode::Markdown,
        char_threshold: 0,
        max_elements_to_parse: config().read_url.max_html_elements,
        ..Config::default()
    };
    let mut readability = Readability::new(cleaned, Some(url.as_str()), Some(config)).ok()?;
    let article = readability.parse().ok()?;
    let text = article.text_content.to_string();
    if text.trim().is_empty() {
        return None;
    }
    let article_title = article.title.trim();
    let page_title = if article_title.is_empty() {
        stripped
            .select_single("title")
            .text()
            .to_string()
            .trim()
            .to_owned()
    } else {
        article_title.to_owned()
    };
    let read_chars = text.chars().count();
    let chosen = if read_chars < 600 {
        let fallback = fallback_text(stripped);
        let fallback_chars = fallback.chars().count();
        if fallback_chars >= 600 && fallback_chars > read_chars.saturating_mul(2) {
            format!("{text}\n\n{fallback}")
        } else {
            text
        }
    } else {
        text
    };
    Some((page_title, chosen))
}

/// Removes non-prose elements and returns the cleaned document.
pub(crate) fn strip_chrome(document: Document) -> Document {
    document
        .select(
            "script, style, nav, aside, form, noscript, svg, iframe, template, select, dialog, canvas",
        )
        .remove();
    document
}

/// Body text with inline formatting preserved, used when readability fails.
pub(crate) fn fallback_text(document: &Document) -> String {
    document.select_single("body").formatted_text().to_string()
}

/// Appends discovered links and images from the document, bounded by config.
fn collect_document_links(document: &Document, base: &Url, links: &mut Vec<(String, Url)>) {
    let max_links = config().read_url.max_discovered_links;
    let max_chars = config().read_url.max_link_chars;
    collect_telegram_media_links(document, base, links);
    for (selector, attr, is_img) in [
        ("a[href], link[rel='alternate'][href]", "href", false),
        ("img[src]", "src", true),
    ] {
        for node in &document.select(selector) {
            if links.len() >= max_links {
                break;
            }
            let Some(href) = node.attr(attr) else {
                continue;
            };
            let Ok(mut resolved) = base.join(href.trim()) else {
                continue;
            };
            resolved.set_fragment(None);
            if resolved.as_str().len() <= max_chars
                && matches!(resolved.scheme(), "http" | "https")
                && (!is_img || source_attachment_url(&resolved).is_some())
                && validate_url(&resolved).is_ok()
                && !links.iter().any(|(_, existing)| existing == &resolved)
            {
                let raw_label: String = node
                    .text()
                    .chars()
                    .filter(|ch| !ch.is_control())
                    .take(1_000)
                    .collect();
                let label = truncate_chars(
                    &raw_label.split_whitespace().collect::<Vec<_>>().join(" "),
                    80,
                )
                .0;
                let link_label = if label.is_empty() {
                    node.attr("title")
                        .or_else(|| node.attr("alt"))
                        .map(|title| sanitize_title(&title))
                        .unwrap_or_default()
                } else {
                    label
                };
                links.push((link_label, resolved));
            }
        }
    }
}

/// Appends Telegram post photo and video thumbnail backgrounds as file links.
fn collect_telegram_media_links(document: &Document, base: &Url, links: &mut Vec<(String, Url)>) {
    let max_links = config().read_url.max_discovered_links;
    let max_chars = config().read_url.max_link_chars;
    for selector in [
        "a.tgme_widget_message_photo_wrap[style]",
        "a.tgme_widget_message_video_thumb[style]",
    ] {
        for node in &document.select(selector) {
            if links.len() >= max_links {
                return;
            }
            let Some(style) = node.attr("style") else {
                continue;
            };
            let Some(raw) = css_background_url(&style) else {
                continue;
            };
            let Ok(mut resolved) = base.join(raw) else {
                continue;
            };
            resolved.set_fragment(None);
            if resolved.as_str().len() <= max_chars
                && matches!(resolved.scheme(), "http" | "https")
                && source_attachment_url(&resolved).is_some()
                && validate_url(&resolved).is_ok()
                && !links.iter().any(|(_, existing)| existing == &resolved)
            {
                links.push((String::new(), resolved));
            }
        }
    }
}

/// Returns the first `url(...)` value from an inline style attribute.
fn css_background_url(style: &str) -> Option<&str> {
    let lower = style.to_ascii_lowercase();
    let start = lower.find("url(")?.saturating_add(4);
    let after_open = style.get(start..)?.trim_start();
    let (quote, value_rest) = match after_open.chars().next()? {
        quote @ ('\'' | '"') => (Some(quote), after_open.get(1..)?),
        _ => (None, after_open),
    };
    let end = match quote {
        Some(delimiter) => value_rest.find(delimiter)?,
        None => value_rest.find(')')?,
    };
    let value = value_rest.get(..end)?.trim();
    (!value.is_empty()).then_some(value)
}

/// Collapses whitespace, drops control characters and caps title length.
pub(crate) fn sanitize_title(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|ch| !ch.is_control()).collect();
    truncate_chars(
        &cleaned.split_whitespace().collect::<Vec<_>>().join(" "),
        config().read_url.title_chars,
    )
    .0
}

/// Reports whether the markup exceeds the configured element or depth limits.
pub(crate) fn html_is_too_complex(html: &str) -> bool {
    let bytes = html.as_bytes();
    let mut cursor = 0_usize;
    let mut depth = 0_usize;
    let mut max_depth = 0_usize;
    let mut elements = 0_usize;
    while let Some(&byte) = bytes.get(cursor) {
        if byte != b'<' {
            cursor = cursor.saturating_add(1);
            continue;
        }
        let rest = html.get(cursor..).unwrap_or_default();
        if let Some(next) = skip_special(rest, cursor, bytes.len()) {
            cursor = next;
            continue;
        }
        cursor = cursor.saturating_add(1);
        let closing = bytes.get(cursor) == Some(&b'/');
        if closing {
            cursor = cursor.saturating_add(1);
        }
        let name_start = cursor;
        while let Some(&name_byte) = bytes.get(cursor) {
            if !(name_byte.is_ascii_alphanumeric() || matches!(name_byte, b'-' | b':' | b'_')) {
                break;
            }
            cursor = cursor.saturating_add(1);
        }
        if name_start == cursor {
            continue;
        }
        let name = html
            .get(name_start..cursor)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mut quote = None;
        let mut self_closing = false;
        while let Some(&attr_byte) = bytes.get(cursor) {
            if let Some(active) = quote {
                if attr_byte == active {
                    quote = None;
                }
            } else if matches!(attr_byte, b'"' | b'\'') {
                quote = Some(attr_byte);
            } else if attr_byte == b'>' {
                let mut previous = cursor;
                while previous > 0
                    && bytes
                        .get(previous.saturating_sub(1))
                        .is_some_and(u8::is_ascii_whitespace)
                {
                    previous = previous.saturating_sub(1);
                }
                self_closing = previous > 0 && bytes.get(previous.saturating_sub(1)) == Some(&b'/');
                break;
            } else {
                cursor = cursor.saturating_add(1);
                continue;
            }
            cursor = cursor.saturating_add(1);
        }
        cursor = cursor.saturating_add(1);
        if closing {
            depth = depth.saturating_sub(1);
            continue;
        }
        elements = elements.saturating_add(1);
        if elements > config().read_url.max_html_elements {
            return true;
        }
        if !self_closing && !is_void_element(&name) {
            depth = depth.saturating_add(1);
            max_depth = max_depth.max(depth);
            if max_depth > config().read_url.max_html_depth {
                return true;
            }
        }
    }
    false
}

/// Returns the index after a comment or directive, or `None` for plain text.
fn skip_special(rest: &str, cursor: usize, length: usize) -> Option<usize> {
    let (skip, closer, extra) = if rest.starts_with("<!--") {
        (4, "-->", 3)
    } else if rest.starts_with("<![CDATA[") {
        (9, "]]>", 3)
    } else if rest.starts_with("<!") || rest.starts_with("<?") {
        (2, ">", 1)
    } else {
        return None;
    };
    Some(
        rest.get(skip..)
            .and_then(|tail| tail.find(closer))
            .map_or(length, |end| {
                cursor
                    .saturating_add(skip)
                    .saturating_add(end)
                    .saturating_add(extra)
            }),
    )
}

/// Reports whether an HTML element never has a closing tag.
fn is_void_element(name: &str) -> bool {
    matches!(
        name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}
