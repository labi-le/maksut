//! Minimal bounded XML scanning for the parts of an Office Open XML file.
//!
//! The reader does not build a tree: it walks tags and character data, which is
//! enough for cell, paragraph, and slide text and keeps memory bounded.

/// One token of the bounded XML scan.
pub(crate) enum XmlToken<'xml> {
    /// Character data between tags, still escaped.
    Text(&'xml str),
    /// Literal character data from `<![CDATA[…]]>`, never escaped.
    Cdata(&'xml str),
    /// Opening tag with its attributes.
    Open {
        /// Tag body between `<` and `>`.
        tag: &'xml str,
        /// Whether the tag closes itself.
        self_closing: bool,
    },
    /// Closing tag body without the leading `/`.
    Close {
        /// Tag name and any trailing whitespace.
        tag: &'xml str,
    },
}

/// Reads the token starting at or after `from`.
///
/// Comments, processing instructions, and declarations are skipped, CDATA is
/// returned verbatim, and a `>` inside a quoted attribute does not end a tag.
pub(crate) fn next_token(xml: &str, from: usize) -> Option<(XmlToken<'_>, usize)> {
    let mut index = from;
    loop {
        let rest = xml.get(index..)?;
        if rest.is_empty() {
            return None;
        }
        if let Some(inner) = rest.strip_prefix("<!--") {
            let close = inner.find("-->")?;
            index = index.checked_add(4)?.checked_add(close)?.checked_add(3)?;
            continue;
        }
        if let Some(inner) = rest.strip_prefix("<![CDATA[") {
            let close = inner.find("]]>")?;
            let text = inner.get(..close)?;
            let next = index.checked_add(9)?.checked_add(close)?.checked_add(3)?;
            return Some((XmlToken::Cdata(text), next));
        }
        if let Some(inner) = rest.strip_prefix("<?") {
            let close = inner.find("?>")?;
            index = index.checked_add(2)?.checked_add(close)?.checked_add(2)?;
            continue;
        }
        if let Some(inner) = rest.strip_prefix("<!") {
            let close = inner.find('>')?;
            index = index.checked_add(2)?.checked_add(close)?.checked_add(1)?;
            continue;
        }
        if let Some(inner) = rest.strip_prefix('<') {
            let end = tag_end(inner)?;
            let body = inner.get(..end)?;
            let next = index.checked_add(1)?.checked_add(end)?.checked_add(1)?;
            let token = body.strip_prefix('/').map_or_else(
                || XmlToken::Open {
                    tag: body,
                    self_closing: body.trim_end().ends_with('/'),
                },
                |name| XmlToken::Close { tag: name },
            );
            return Some((token, next));
        }
        let end = rest.find('<').unwrap_or(rest.len());
        return Some((XmlToken::Text(rest.get(..end)?), index.checked_add(end)?));
    }
}

/// Returns the offset of the `>` ending a tag body, ignoring quoted `>`.
fn tag_end(inner: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (index, ch) in inner.char_indices() {
        match quote {
            Some(current) if ch == current => quote = None,
            Some(_) => {}
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                '>' => return Some(index),
                _ => {}
            },
        }
    }
    None
}

/// Returns the local part of a tag name, without namespace or attributes.
pub(crate) fn local_name(tag: &str) -> &str {
    let head = tag.split_whitespace().next().unwrap_or_default();
    head.trim_end_matches('/')
        .rsplit(':')
        .next()
        .unwrap_or_default()
}

/// Reads one attribute value from a tag body.
///
/// Both quote styles are accepted, as is any XML whitespace before the name,
/// around `=`, and between attributes.
pub(crate) fn attr<'tag>(tag: &'tag str, key: &str) -> Option<&'tag str> {
    let mut index = scan_until(tag, 0, |ch| ch.is_whitespace() || ch == '/');
    loop {
        index = skip_whitespace(tag, index);
        let name_start = index;
        let name_end = scan_until(tag, name_start, |ch| {
            ch.is_whitespace() || matches!(ch, '=' | '/')
        });
        if name_end == name_start {
            return None;
        }
        let name = tag.get(name_start..name_end)?;
        index = skip_whitespace(tag, name_end);
        if !tag.get(index..)?.starts_with('=') {
            return None;
        }
        index = skip_whitespace(tag, index.checked_add(1)?);
        let quote = tag.get(index..)?.chars().next()?;
        if quote != '"' && quote != '\'' {
            return None;
        }
        let value_start = index.checked_add(quote.len_utf8())?;
        let value_end = tag
            .get(value_start..)?
            .find(quote)?
            .checked_add(value_start)?;
        if name == key {
            return tag.get(value_start..value_end);
        }
        index = value_end.checked_add(quote.len_utf8())?;
    }
}

/// Advances `from` past XML whitespace.
fn skip_whitespace(text: &str, from: usize) -> usize {
    scan_until(text, from, |ch| !ch.is_whitespace())
}

/// Advances `from` to the first character satisfying `stop`, or to the end.
fn scan_until<Stop>(text: &str, from: usize, stop: Stop) -> usize
where
    Stop: Fn(char) -> bool,
{
    let mut index = from;
    while let Some(ch) = text.get(index..).and_then(|rest| rest.chars().next()) {
        if stop(ch) {
            break;
        }
        index = index.saturating_add(ch.len_utf8());
    }
    index
}

/// Appends decoded `raw` to `out`, keeping at most `room` characters.
///
/// Returns how many characters were added and whether `raw` held more, so
/// callers can track a budget without rescanning the buffer.
pub(crate) fn unescape_capped(out: &mut String, raw: &str, room: usize) -> (usize, bool) {
    let mut added = 0_usize;
    let mut rest = raw;
    while !rest.is_empty() {
        if added >= room {
            return (added, true);
        }
        let Some(amp) = rest.find('&') else {
            let (written, clipped) = push_literal_capped(out, rest, room.saturating_sub(added));
            return (added.saturating_add(written), clipped);
        };
        let Some(head) = rest.get(..amp) else {
            return (added, true);
        };
        if !head.is_empty() {
            let (written, clipped) = push_literal_capped(out, head, room.saturating_sub(added));
            added = added.saturating_add(written);
            if clipped {
                return (added, true);
            }
        }
        let tail = rest.get(amp..).unwrap_or_default();
        let Some(end) = tail.find(';') else {
            let (written, clipped) = push_literal_capped(out, tail, room.saturating_sub(added));
            return (added.saturating_add(written), clipped);
        };
        if let Some(decoded) = decode_entity(tail.get(1..end).unwrap_or_default()) {
            if added >= room {
                return (added, true);
            }
            out.push(decoded);
            added = added.saturating_add(1);
        } else {
            let original = tail.get(..=end).unwrap_or_default();
            let (written, clipped) = push_literal_capped(out, original, room.saturating_sub(added));
            added = added.saturating_add(written);
            if clipped {
                return (added, true);
            }
        }
        rest = tail.get(end.saturating_add(1)..).unwrap_or_default();
    }
    (added, false)
}

/// Appends at most `room` literal characters of `text`.
///
/// Returns the count and whether `text` held more characters than `room`.
pub(crate) fn push_literal_capped(out: &mut String, text: &str, room: usize) -> (usize, bool) {
    if let Some((index, _)) = text.char_indices().nth(room) {
        out.push_str(text.get(..index).unwrap_or_default());
        return (room, true);
    }
    out.push_str(text);
    (text.chars().count(), false)
}

/// Decodes one XML entity name or numeric reference.
fn decode_entity(entity: &str) -> Option<char> {
    match entity {
        "lt" => Some('<'),
        "gt" => Some('>'),
        "amp" => Some('&'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        digits => {
            let code = digits
                .strip_prefix("#x")
                .or_else(|| digits.strip_prefix("#X"))
                .map_or_else(
                    || {
                        let decimal = digits.strip_prefix('#')?;
                        decimal.parse::<u32>().ok()
                    },
                    |hex| u32::from_str_radix(hex, 16).ok(),
                );
            code.and_then(char::from_u32)
        }
    }
}

/// Appends a line separator without leading or doubled tabs.
pub(crate) fn push_separator(out: &mut String, separator: char) -> bool {
    let push = match out.chars().last() {
        None => false,
        Some(' ' | '\n' | '\t') if separator == ' ' => false,
        Some('\n' | '\t') => separator == '\n',
        Some(_) => true,
    };
    if push {
        out.push(separator);
    }
    push
}
