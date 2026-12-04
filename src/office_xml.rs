//! Minimal bounded XML scanning for the parts of an Office Open XML file.
//!
//! The reader does not build a tree: it walks tags and character data, which is
//! enough for cell, paragraph, and slide text and keeps memory bounded.

/// One token of the bounded XML scan.
pub(crate) enum XmlToken<'xml> {
    /// Character data between tags, still escaped.
    Text(&'xml str),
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
pub(crate) fn next_token(xml: &str, from: usize) -> Option<(XmlToken<'_>, usize)> {
    let rest = xml.get(from..)?;
    if rest.is_empty() {
        return None;
    }
    if let Some(inner) = rest.strip_prefix('<') {
        let end = inner.find('>')?;
        let body = inner.get(..end)?;
        let next = from.checked_add(1)?.checked_add(end)?.checked_add(1)?;
        let token = if body.starts_with('!') || body.starts_with('?') {
            XmlToken::Open {
                tag: body,
                self_closing: true,
            }
        } else if let Some(name) = body.strip_prefix('/') {
            XmlToken::Close { tag: name }
        } else {
            XmlToken::Open {
                tag: body,
                self_closing: body.trim_end().ends_with('/'),
            }
        };
        return Some((token, next));
    }
    let end = rest.find('<').unwrap_or(rest.len());
    Some((XmlToken::Text(rest.get(..end)?), from.checked_add(end)?))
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

/// Appends `raw` to `out`, decoding XML entities.
pub(crate) fn unescape_into(out: &mut String, raw: &str) {
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        let Some(head) = rest.get(..amp) else {
            return;
        };
        out.push_str(head);
        let tail = rest.get(amp..).unwrap_or_default();
        let Some(end) = tail.find(';') else {
            out.push_str(tail);
            return;
        };
        let entity = tail.get(1..end).unwrap_or_default();
        match decode_entity(entity) {
            Some(decoded) => out.push(decoded),
            None => {
                if let Some(original) = tail.get(..=end) {
                    out.push_str(original);
                }
            }
        }
        rest = tail.get(end.saturating_add(1)..).unwrap_or_default();
    }
    out.push_str(rest);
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
pub(crate) fn push_separator(out: &mut String, separator: char) {
    let push = match out.chars().last() {
        None => false,
        Some('\n' | '\t') => separator == '\n',
        Some(_) => true,
    };
    if push {
        out.push(separator);
    }
}
