//! Assistant text sanitizing: tool-call syntax that some providers emit as
//! ordinary message text, leaked leading dialogue labels, and the inline
//! sticker call the model may print instead of calling the tool.

/// Removes raw tool-call markup and a leaked leading dialogue label.
/// Returns the sticker hint carried by an inline `<tool_call>` block.
pub(crate) fn strip_raw_tool_call_tags(text: &str) -> (String, Option<String>) {
    let (plain, hint) = strip_xml_tool_tags(text);
    let mut cleaned = if plain.contains('<') {
        strip_provider_tool_markup(&plain)
    } else {
        plain
    };
    let prefix_len = cleaned
        .len()
        .saturating_sub(strip_dialogue_prefix(&cleaned).len());
    if prefix_len != 0 {
        drop(cleaned.drain(..prefix_len));
    }
    (cleaned, hint)
}

/// Strips one leading `DialogueView` label and its optional relation group.
///
/// Only exact renderer grammar at the start is removed; links, reference
/// definitions, quotes, code fences, mid-text labels and other brackets stay.
pub(crate) fn strip_dialogue_prefix(text: &str) -> &str {
    let Some(after_alias) = strip_relation_field(text.trim_start(), "[m")
        .and_then(|tail| tail.strip_prefix(']'))
        .filter(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
    else {
        return text;
    };
    let body = after_alias.trim_start();
    strip_relation_prefix(body).unwrap_or(body).trim_start()
}

/// Returns the text after `(reply_to=mN trigger=mN)` or either single field,
/// provided the closing parenthesis ends at whitespace or end of text.
fn strip_relation_prefix(text: &str) -> Option<&str> {
    let inner = text.strip_prefix('(')?;
    let after_fields = if let Some(after_reply) = strip_relation_field(inner, "reply_to=m") {
        strip_relation_field(after_reply, " trigger=m").unwrap_or(after_reply)
    } else {
        strip_relation_field(inner, "trigger=m")?
    };
    after_fields
        .strip_prefix(')')
        .filter(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
}

/// Matches a literal marker followed by a nonempty ASCII message number.
fn strip_relation_field<'text>(text: &'text str, prefix: &str) -> Option<&'text str> {
    let rest = text.strip_prefix(prefix)?;
    let tail = rest.trim_start_matches(|ch: char| ch.is_ascii_digit());
    (tail.len() < rest.len()).then_some(tail)
}

/// Reports whether text is only a bracketed sticker status placeholder.
pub(crate) fn is_sticker_status_marker(text: &str) -> bool {
    let Some(inner) = text
        .trim()
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
    else {
        return false;
    };
    let mut words = inner.split_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    if !lowercase_eq(first, "стикер") {
        return false;
    }
    match words.next() {
        None => true,
        Some(second) if lowercase_eq(second, "отправлен") => words.next().is_none(),
        Some(_) => false,
    }
}

/// Compares one word to a lowercase literal without allocating.
fn lowercase_eq(actual: &str, expected: &str) -> bool {
    actual
        .chars()
        .flat_map(char::to_lowercase)
        .eq(expected.chars())
}

/// Strips `<tool_call>` blocks and keeps the first inline sticker hint.
fn strip_xml_tool_tags(text: &str) -> (String, Option<String>) {
    if !text.contains("<tool_call>") && !text.contains("</tool_call>") {
        return (text.to_owned(), None);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut sticker_hint = None;
    while let Some(open) = rest.find("<tool_call>") {
        out.push_str(rest.get(..open).unwrap_or(""));
        let after_open = rest
            .get(open.saturating_add("<tool_call>".len())..)
            .unwrap_or("");
        let (inner, next_rest) = after_open.find("</tool_call>").map_or_else(
            || (after_open, ""),
            |close| {
                (
                    after_open.get(..close).unwrap_or(""),
                    after_open
                        .get(close.saturating_add("</tool_call>".len())..)
                        .unwrap_or(""),
                )
            },
        );
        if sticker_hint.is_none() {
            sticker_hint = parse_inline_sticker_call(inner);
        }
        rest = next_rest;
    }
    out.push_str(rest);
    let cleaned = out.replace("</tool_call>", "").trim().to_owned();
    let raw_len = text.chars().count();
    tracing::warn!(
        markup = "xml_tool_call",
        raw_len,
        removed_chars = raw_len.saturating_sub(cleaned.chars().count()),
        "stripped xml tool-call markup from message text"
    );
    (cleaned, sticker_hint)
}

/// Reads the sticker argument from an inline tool-call body, if it is one.
fn parse_inline_sticker_call(raw: &str) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(raw.trim()).ok()?;
    let name = val
        .get("name")
        .or_else(|| val.pointer("/function/name"))
        .and_then(serde_json::Value::as_str)?;
    if name != crate::ToolKind::SendSticker.name() {
        return None;
    }
    let args = val
        .get("arguments")
        .or_else(|| val.pointer("/function/arguments"))?;
    let parsed_args = if let Some(raw_arguments) = args.as_str() {
        serde_json::from_str::<serde_json::Value>(raw_arguments).ok()?
    } else {
        args.clone()
    };
    for key in ["sticker_id", "query", "name"] {
        if let Some(value) = parsed_args
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|piece| !piece.is_empty())
        {
            return Some(value.to_owned());
        }
    }
    Some(String::new())
}

/// Drops provider-native tool-call markup emitted as ordinary text.
///
/// Fullwidth bars (U+FF5C) never occur in prose worth delivering: an opening
/// tag is dropped together with everything up to its closing tag, which also
/// hides the `<｜｜DSML｜｜ parameter>URL</…>` pair's URL. An unclosed tag means
/// the markup was truncated, and the rest is its payload, not prose.
pub(crate) fn strip_provider_tool_markup(text: &str) -> String {
    const BAR: char = '\u{FF5C}';
    const CLOSE: &str = "</\u{FF5C}";
    if !text.contains('<') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut removed = false;
    while let Some(pos) = rest.find('<') {
        out.push_str(rest.get(..pos).unwrap_or(""));
        let after = rest.get(pos..).unwrap_or("");
        let candidate = after
            .strip_prefix("</")
            .or_else(|| after.strip_prefix('<'))
            .unwrap_or(after);
        if !candidate.starts_with(BAR) {
            out.push('<');
            rest = after.get(1..).unwrap_or("");
            continue;
        }
        removed = true;
        let closing = after.starts_with("</");
        let cut = if closing {
            Some(after)
        } else {
            after.find(CLOSE).and_then(|close| after.get(close..))
        };
        rest = cut.map_or("", |cut_text| {
            cut_text.find('>').map_or("", |end| {
                cut_text.get(end.saturating_add(1)..).unwrap_or("")
            })
        });
    }
    out.push_str(rest);
    if !removed {
        return out;
    }
    let raw_len = text.chars().count();
    tracing::warn!(
        markup = "provider_dsml",
        raw_len,
        removed_chars = raw_len.saturating_sub(out.chars().count()),
        "stripped provider tool-call markup from message text"
    );
    collapse_blank_lines(out)
}

/// Caps consecutive newlines at two and trims the result.
fn collapse_blank_lines(mut text: String) -> String {
    let mut newlines = 0_usize;
    text.retain(|ch| {
        if ch == '\n' {
            newlines = newlines.saturating_add(1);
            newlines <= 2
        } else {
            newlines = 0;
            true
        }
    });
    let start = text.len().saturating_sub(text.trim_start().len());
    drop(text.drain(..start));
    let end = text.trim_end().len();
    text.truncate(end);
    text
}
