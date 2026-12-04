use teloxide::types::User;

use crate::*;

/// Escapes text for a double-quoted HTML attribute.
pub(crate) fn escape_html_attribute(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

/// Reports whether the title is an extractor placeholder rather than a real one.
pub(crate) fn placeholder_title(title: &str) -> bool {
    if title.starts_with("Video by ") || title.starts_with("Photo by ") {
        return true;
    }
    // yt-dlp's default when a post has no real title: "<Extractor> video #<id>".
    let Some((prefix, id)) = title.rsplit_once(" #") else {
        return false;
    };
    matches!(
        prefix.rsplit_once(' ').map(|(_, kind)| kind),
        Some("video" | "photo")
    ) && !id.is_empty()
        && id.bytes().all(|byte| byte.is_ascii_digit())
}

/// Reports whether the title only repeats or truncates the description.
fn title_is_description_prefix(title: &str, description: &str) -> bool {
    if title == description || description.starts_with(title) {
        return true;
    }
    let stem = title
        .strip_suffix("...")
        .or_else(|| title.strip_suffix('…'))
        .map(str::trim_end);
    stem.is_some_and(|trimmed_stem| {
        !trimmed_stem.is_empty() && description.starts_with(trimmed_stem)
    })
}

/// Combines title and description into a caption, dropping duplicates and
/// placeholders.
pub(crate) fn caption_text(title: Option<&str>, description: Option<&str>) -> Option<String> {
    let trimmed_title = title.map(str::trim).filter(|text| !text.is_empty());
    let trimmed_description = description.map(str::trim).filter(|text| !text.is_empty());
    let final_title = trimmed_title.filter(|candidate| !placeholder_title(candidate));
    match (final_title, trimmed_description) {
        (Some(full_title), Some(full_description))
            if title_is_description_prefix(full_title, full_description) =>
        {
            Some(full_description.to_owned())
        }
        (Some(full_title), Some(full_description)) => {
            Some(format!("{full_title}\n\n{full_description}"))
        }
        (Some(text), None) | (None, Some(text)) => Some(text.to_owned()),
        (None, None) => None,
    }
}

/// Returns the sender's message text with the chosen link removed.
pub(crate) fn source_comment(text: &str, url: &Url) -> Option<String> {
    let mut removed = None;
    let mut offset = 0_usize;
    for word in text.split_whitespace() {
        let start = offset.saturating_add(
            text.get(offset..)
                .map_or(0, |rest| rest.find(word).unwrap_or(0)),
        );
        let end = start.saturating_add(word.len());
        offset = end;
        let trimmed = word
            .trim_start_matches(['(', '[', '<', '"', '\''])
            .trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '>', '"', '\'']);
        if removed.is_none() && allowed_url(trimmed).as_ref() == Some(url) {
            removed = Some((start, end));
        }
    }
    let mut comment = match removed {
        Some((start, end)) => match (text.get(..start), text.get(end..)) {
            (Some(head), Some(tail)) => format!("{head}{tail}"),
            _ => text.to_owned(),
        },
        None => text.to_owned(),
    };
    // Removing the link can leave a doubled separator; keep line breaks but tidy spaces.
    comment = comment
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n");
    let trimmed_comment = comment.trim().to_owned();
    comment = trimmed_comment;
    (!comment.is_empty()).then_some(comment)
}

/// Builds the outgoing caption: body text plus the sender and link footer.
///
/// # Errors
///
/// Returns an error message when the footer alone exceeds Telegram's caption
/// limit.
pub(crate) fn media_caption(
    sender: &User,
    url: &Url,
    body: Option<&str>,
) -> Result<String, &'static str> {
    let display = escape_html_attribute(&sender.first_name);
    let footer = format!(
        "<code>От {display}</code>\n<a href=\"{}\">Ссылка</a>",
        escape_html_attribute(url.as_str())
    );
    let mut budget = 1024_usize
        .checked_sub(footer.encode_utf16().count())
        .and_then(|budget| budget.checked_sub(1))
        .ok_or("Подпись слишком длинная для Telegram")?;
    let mut caption = String::new();
    let mut truncated = false;
    // The caption carries only the publication's own text; the sender's message
    // stays untouched in the chat.
    for text in body.into_iter().filter(|text| !text.is_empty()) {
        let separator = usize::from(!caption.is_empty());
        let mut chunk = String::new();
        let mut used = 0_usize;
        for ch in text.chars() {
            let entity = match ch {
                '&' => Some("&amp;"),
                '<' => Some("&lt;"),
                '>' => Some("&gt;"),
                '"' => Some("&quot;"),
                '\'' => Some("&#39;"),
                _ => None,
            };
            let size = entity.map_or_else(|| ch.len_utf16(), str::len);
            if size > budget.saturating_sub(used.saturating_add(separator)) {
                truncated = true;
                break;
            }
            used = used.saturating_add(size);
            if let Some(entity_text) = entity {
                chunk.push_str(entity_text);
            } else {
                chunk.push(ch);
            }
        }
        if chunk.is_empty() {
            continue;
        }
        if separator == 1 {
            caption.push('\n');
        }
        caption.push_str(&chunk);
        budget = budget.saturating_sub(used.saturating_add(separator));
    }
    if !caption.is_empty() {
        caption.push('\n');
    }
    caption.push_str(&footer);
    tracing::trace!(caption_len = caption.len(), truncated, "caption built");
    Ok(caption)
}
