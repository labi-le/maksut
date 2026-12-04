//! Flow text for Word and PowerPoint attachments (`office_doc` formats).
//!
//! Paragraph and slide parts share one bounded scanner: the same tag rules
//! flatten a document body and a slide deck into prompt lines.

use crate::office_doc::trailing_number;
use crate::office_xml::{
    XmlToken, local_name, next_token, push_literal_capped, push_separator, unescape_capped,
};
use crate::office_zip::Archive;

/// Most slide parts read from one presentation.
const SLIDES_MAX_PARTS: usize = 32;

/// Renders the paragraphs of `word/document.xml`.
pub(crate) fn docx_text(
    archive: &Archive<'_>,
    max_chars: usize,
    inflate: &mut usize,
) -> Option<(String, bool)> {
    let (bytes, clipped) = archive.part("word/document.xml", inflate)?;
    let xml = String::from_utf8_lossy(&bytes);
    let (text, truncated) = flow_text(&xml, max_chars);
    if text.trim().is_empty() {
        return None;
    }
    Some((text, truncated || clipped))
}

/// Renders the text of every slide, in numeric file order.
pub(crate) fn pptx_text(
    archive: &Archive<'_>,
    max_chars: usize,
    inflate: &mut usize,
) -> Option<(String, bool)> {
    let mut slides = archive.matching("ppt/slides/slide", ".xml");
    slides.sort_by_key(|part| trailing_number(part.name.as_str()));
    let mut out = String::new();
    let mut out_chars = 0_usize;
    let mut truncated = slides.len() > SLIDES_MAX_PARTS;
    for part in slides.iter().take(SLIDES_MAX_PARTS) {
        // A non-empty output gains a two-character block separator, so the
        // slide text must fit the budget without it.
        let separator = if out.is_empty() { 0_usize } else { 2 };
        let remaining = max_chars
            .saturating_sub(out_chars)
            .saturating_sub(separator);
        if remaining == 0 {
            // The remaining slides stay unread, so their text may be missed.
            truncated = true;
            break;
        }
        let Some((bytes, clipped)) = archive.read(part, inflate) else {
            truncated = true;
            continue;
        };
        truncated |= clipped;
        let xml = String::from_utf8_lossy(&bytes);
        let (text, cut) = flow_text(&xml, remaining);
        truncated |= cut;
        if text.trim().is_empty() {
            continue;
        }
        if separator > 0 {
            out.push_str("\n\n");
            out_chars = out_chars.saturating_add(separator);
        }
        let body = text.trim_end();
        out.push_str(body);
        out_chars = out_chars.saturating_add(body.chars().count());
    }
    if out.trim().is_empty() {
        return None;
    }
    Some((out, truncated))
}

/// Renders `WordprocessingML` or `PresentationML` paragraphs as plain lines.
fn flow_text(xml: &str, max_chars: usize) -> (String, bool) {
    let mut out = String::new();
    let mut captured = 0_usize;
    let mut clipped = false;
    let mut capture = false;
    let mut cell_depth = 0_usize;
    let mut at = 0_usize;
    while let Some((token, next)) = next_token(xml, at) {
        at = next;
        match token {
            XmlToken::Text(raw) => {
                if capture {
                    let room = max_chars.saturating_sub(captured);
                    let (written, full) = unescape_capped(&mut out, raw, room);
                    captured = captured.saturating_add(written);
                    clipped |= full;
                }
            }
            XmlToken::Cdata(raw) => {
                if capture {
                    let room = max_chars.saturating_sub(captured);
                    let (written, full) = push_literal_capped(&mut out, raw, room);
                    captured = captured.saturating_add(written);
                    clipped |= full;
                }
            }
            XmlToken::Open { tag, self_closing } => match local_name(tag) {
                // A paragraph inside a table cell separates its text, but must
                // not break the tab-separated row the cell belongs to.
                "p" => {
                    let separator = if cell_depth == 0 { '\n' } else { ' ' };
                    add_separator(&mut out, separator, &mut captured, max_chars);
                }
                "tr" | "br" | "cr" => add_separator(&mut out, '\n', &mut captured, max_chars),
                "tc" if self_closing => {
                    add_separator(&mut out, '\t', &mut captured, max_chars);
                }
                "tc" => {
                    cell_depth = cell_depth.saturating_add(1);
                    add_separator(&mut out, '\t', &mut captured, max_chars);
                }
                "tab" => add_separator(&mut out, '\t', &mut captured, max_chars),
                "t" if !self_closing => capture = true,
                _ => {}
            },
            XmlToken::Close { tag } => match local_name(tag) {
                "t" => capture = false,
                "tc" => cell_depth = cell_depth.saturating_sub(1),
                _ => {}
            },
        }
        if clipped {
            return (out, true);
        }
    }
    (out, false)
}

/// Appends one structural separator while the character budget has room.
///
/// Separators that would overflow the budget are formatting only: dropping
/// them is not content loss, so they never raise the truncation flag.
fn add_separator(out: &mut String, separator: char, captured: &mut usize, max_chars: usize) {
    if *captured < max_chars && push_separator(out, separator) {
        *captured = (*captured).saturating_add(1);
    }
}
