//! Text extraction from Office Open XML attachments (`.xlsx`, `.docx`, `.pptx`).
//!
//! The archive reader (`office_zip`) and the tag scanner (`office_xml`) are
//! bounded; this module dispatches by format: worksheet tables are parsed here,
//! Word and PowerPoint flow text in `office_text`.

use crate::office_text::{docx_text, pptx_text};
use crate::office_xml::{
    XmlToken, attr, local_name, next_token, push_literal_capped, unescape_capped,
};
use crate::office_zip::{ARCHIVE_MAX_INFLATED, Archive};

/// Office Open XML formats the chat can read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OfficeKind {
    /// Spreadsheet workbook (`.xlsx`).
    Xlsx,
    /// Word document (`.docx`).
    Docx,
    /// Presentation (`.pptx`).
    Pptx,
}

/// Most worksheets read from one workbook.
const WORKBOOK_MAX_SHEETS: usize = 16;
/// Most rows taken from one worksheet.
const SHEET_MAX_ROWS: usize = 200;
/// Most cells taken from one worksheet row.
const SHEET_MAX_COLUMNS: usize = 64;
/// Most shared strings kept for cell lookups.
const SHARED_MAX_STRINGS: usize = 50_000;

/// Recognizes an Office Open XML attachment by name or MIME type.
pub(crate) fn detect(name: Option<&str>, mime: Option<&str>) -> Option<OfficeKind> {
    if let Some(kind) = name.and_then(extension_kind) {
        return Some(kind);
    }
    mime.and_then(mime_kind)
}

/// Maps a file extension to its Office kind.
fn extension_kind(name: &str) -> Option<OfficeKind> {
    let lower = name.trim().to_ascii_lowercase();
    let extension = lower.rsplit('.').next().unwrap_or_default();
    match extension {
        "xlsx" | "xlsm" => Some(OfficeKind::Xlsx),
        "docx" | "docm" => Some(OfficeKind::Docx),
        "pptx" | "pptm" => Some(OfficeKind::Pptx),
        _ => None,
    }
}

/// Maps an Office MIME type to its kind.
fn mime_kind(mime: &str) -> Option<OfficeKind> {
    let essence = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match essence.as_str() {
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        | "application/vnd.openxmlformats-officedocument.spreadsheetml.template"
        | "application/vnd.ms-excel.sheet.macroenabled.12" => Some(OfficeKind::Xlsx),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        | "application/vnd.openxmlformats-officedocument.wordprocessingml.template"
        | "application/vnd.ms-word.document.macroenabled.12" => Some(OfficeKind::Docx),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation"
        | "application/vnd.openxmlformats-officedocument.presentationml.template"
        | "application/vnd.ms-powerpoint.presentation.macroenabled.12" => Some(OfficeKind::Pptx),
        _ => None,
    }
}

/// Extracts readable text from an Office Open XML attachment.
///
/// Returns `None` when the archive is unreadable or holds no text.
pub(crate) fn extract(kind: OfficeKind, zip: &[u8], max_chars: usize) -> Option<String> {
    let archive = Archive::open(zip)?;
    let mut budget = ARCHIVE_MAX_INFLATED;
    let (text, truncated) = match kind {
        OfficeKind::Xlsx => xlsx_text(&archive, max_chars, &mut budget),
        OfficeKind::Docx => docx_text(&archive, max_chars, &mut budget),
        OfficeKind::Pptx => pptx_text(&archive, max_chars, &mut budget),
    }?;
    finish_text(&text, truncated, max_chars)
}

/// Trims extracted text, clips it to the prompt budget, and marks the cut.
fn finish_text(raw: &str, truncated: bool, max_chars: usize) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (body, clipped) = match trimmed.char_indices().nth(max_chars) {
        Some((index, _)) => (trimmed.get(..index).unwrap_or_default(), true),
        None => (trimmed, false),
    };
    let mut out = body.to_owned();
    if truncated || clipped {
        out.push_str("\n...[усечено]");
    }
    Some(out)
}

/// Renders the text of every worksheet as tab-separated rows.
fn xlsx_text(
    archive: &Archive<'_>,
    max_chars: usize,
    inflate: &mut usize,
) -> Option<(String, bool)> {
    let (shared, mut truncated) = match archive.part("xl/sharedStrings.xml", inflate) {
        Some((bytes, clipped)) => {
            let (values, capped) = shared_strings(&String::from_utf8_lossy(&bytes), max_chars);
            (values, capped || clipped)
        }
        // A listed but unreadable table blanks every `t="s"` cell.
        None if archive.has("xl/sharedStrings.xml") => (Vec::new(), true),
        None => (Vec::new(), false),
    };
    let mut sheets = archive.matching("xl/worksheets/", ".xml");
    sheets.sort_by_key(|part| trailing_number(part.name.as_str()));
    let mut out = String::new();
    let mut out_chars = 0_usize;
    truncated |= sheets.len() > WORKBOOK_MAX_SHEETS;
    for part in sheets.iter().take(WORKBOOK_MAX_SHEETS) {
        // A non-empty output gains a two-character block separator, so the
        // sheet text must fit the budget without it.
        let separator = if out.is_empty() { 0_usize } else { 2 };
        let remaining = max_chars
            .saturating_sub(out_chars)
            .saturating_sub(separator);
        if remaining == 0 {
            // The remaining sheets stay unread, so their content may be missed.
            truncated = true;
            break;
        }
        let Some((bytes, clipped)) = archive.read(part, inflate) else {
            truncated = true;
            continue;
        };
        truncated |= clipped;
        let xml = String::from_utf8_lossy(&bytes);
        let (rows, cut) = sheet_text(&xml, &shared, remaining);
        truncated |= cut;
        if rows.trim().is_empty() {
            continue;
        }
        if separator > 0 {
            out.push_str("\n\n");
            out_chars = out_chars.saturating_add(separator);
        }
        let body = rows.trim_end();
        out.push_str(body);
        out_chars = out_chars.saturating_add(body.chars().count());
    }
    if out.trim().is_empty() {
        return None;
    }
    Some((out, truncated))
}

/// Extracts the last decimal run of a part path, for stable sheet ordering.
pub(crate) fn trailing_number(name: &str) -> usize {
    let stem = name.trim_end_matches(".xml");
    stem.rsplit(|ch: char| !ch.is_ascii_digit())
        .next()
        .and_then(|digits| digits.parse().ok())
        .unwrap_or(usize::MAX)
}

/// Reads the shared-string table of a workbook, clipping each value.
///
/// Phonetic runs (`<rPh>`) are Excel's furigana annotations, not cell text, so
/// their `<t>` content is skipped. The flag is `true` when the table hit
/// `SHARED_MAX_STRINGS`.
fn shared_strings(xml: &str, max_chars: usize) -> (Vec<String>, bool) {
    let mut values = Vec::new();
    let mut current = String::new();
    let mut captured = 0_usize;
    let mut capture = false;
    let mut phonetic = false;
    let mut capped = false;
    let mut at = 0_usize;
    while let Some((token, next)) = next_token(xml, at) {
        at = next;
        match token {
            XmlToken::Text(raw) => {
                if capture {
                    let room = max_chars.saturating_sub(captured);
                    let (written, full) = unescape_capped(&mut current, raw, room);
                    captured = captured.saturating_add(written);
                    capped |= full;
                }
            }
            XmlToken::Cdata(raw) => {
                if capture {
                    let room = max_chars.saturating_sub(captured);
                    let (written, full) = push_literal_capped(&mut current, raw, room);
                    captured = captured.saturating_add(written);
                    capped |= full;
                }
            }
            XmlToken::Open { tag, self_closing } => match local_name(tag) {
                "si" => {
                    current.clear();
                    captured = 0;
                    phonetic = false;
                    capture = false;
                    if self_closing {
                        let full = push_shared(&mut values, "");
                        capped |= full;
                        if full {
                            break;
                        }
                    }
                }
                "rPh" => phonetic = !self_closing,
                "t" if !self_closing && !phonetic => capture = true,
                _ => {}
            },
            XmlToken::Close { tag } => match local_name(tag) {
                "t" => capture = false,
                "rPh" => phonetic = false,
                "si" => {
                    let full = push_shared(&mut values, current.trim());
                    capped |= full;
                    capture = false;
                    if full {
                        break;
                    }
                }
                _ => {}
            },
        }
    }
    (values, capped)
}

/// Appends one shared string, reporting whether the table is full.
///
/// Values are already clipped to the prompt budget while they are captured.
fn push_shared(values: &mut Vec<String>, value: &str) -> bool {
    if values.len() >= SHARED_MAX_STRINGS {
        return true;
    }
    values.push(value.to_owned());
    false
}

/// Row-level budget of one worksheet scan.
struct SheetScan {
    /// Rows closed so far.
    rows: usize,
    /// Characters already written to the sheet text.
    out_chars: usize,
    /// Whether the row cap is reached; later rows only prove an omission.
    row_capped: bool,
    /// Whether the character budget is spent; later rows only prove an omission.
    exhausted: bool,
    /// Whether content was actually dropped.
    truncated: bool,
}

impl SheetScan {
    /// Closes one row, reporting whether the scan must stop.
    ///
    /// The row cap and the character budget mark truncation only when a later
    /// row still had content, so a sheet that ends exactly at a limit is not
    /// reported as cut.
    fn close_row(&mut self, out: &mut String, cells: &[String], max_chars: usize) -> bool {
        let has_content = cells.iter().any(|cell| !cell.is_empty());
        if self.row_capped || self.exhausted {
            if has_content {
                self.truncated = true;
                return true;
            }
            return false;
        }
        if has_content {
            let remaining = max_chars.saturating_sub(self.out_chars);
            let (clipped, written) = push_row(out, cells, remaining);
            self.out_chars = self.out_chars.saturating_add(written);
            if clipped {
                self.truncated = true;
                return true;
            }
        }
        self.rows = self.rows.saturating_add(1);
        if self.rows >= SHEET_MAX_ROWS {
            self.row_capped = true;
        }
        if self.out_chars >= max_chars {
            self.exhausted = true;
        }
        false
    }
}

/// Appends one text run of a cell, reporting whether it had to be clipped.
fn capture_cell_text(
    cell: &mut String,
    captured: &mut usize,
    max_chars: usize,
    raw: &str,
    literal: bool,
) -> bool {
    let room = max_chars.saturating_sub(*captured);
    let (written, full) = if literal {
        push_literal_capped(cell, raw, room)
    } else {
        unescape_capped(cell, raw, room)
    };
    *captured = captured.saturating_add(written);
    full
}

/// Renders worksheet rows as tab-separated cells.
fn sheet_text(xml: &str, shared: &[String], max_chars: usize) -> (String, bool) {
    let mut out = String::new();
    let mut cells: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut captured = 0_usize;
    let mut cell_type: Option<String> = None;
    let mut cell_column: Option<usize> = None;
    let mut capture = false;
    let mut in_cell = false;
    let mut phonetic = false;
    let mut cell_capped = false;
    let mut scan = SheetScan {
        rows: 0,
        out_chars: 0,
        row_capped: false,
        exhausted: false,
        truncated: false,
    };
    let mut at = 0_usize;
    while let Some((token, next)) = next_token(xml, at) {
        at = next;
        match token {
            XmlToken::Text(raw) => {
                if capture {
                    cell_capped |=
                        capture_cell_text(&mut cell, &mut captured, max_chars, raw, false);
                }
            }
            XmlToken::Cdata(raw) => {
                if capture {
                    cell_capped |=
                        capture_cell_text(&mut cell, &mut captured, max_chars, raw, true);
                }
            }
            XmlToken::Open { tag, self_closing } => match local_name(tag) {
                "row" => {
                    cells.clear();
                    cell.clear();
                    captured = 0;
                    cell_type = None;
                    cell_column = None;
                    capture = false;
                    in_cell = false;
                    phonetic = false;
                    cell_capped = false;
                }
                "c" => {
                    cell.clear();
                    captured = 0;
                    cell_type = attr(tag, "t").map(str::to_owned);
                    cell_column = attr(tag, "r").and_then(column_of);
                    capture = false;
                    in_cell = true;
                    phonetic = false;
                    cell_capped = false;
                    if self_closing {
                        place_cell(&mut cells, cell_column, String::new(), &mut scan.truncated);
                        cell_type = None;
                        in_cell = false;
                    }
                }
                "rPh" => phonetic = !self_closing,
                "v" | "t" if !self_closing && in_cell && !phonetic => capture = true,
                _ => {}
            },
            XmlToken::Close { tag } => match local_name(tag) {
                "v" | "t" => capture = false,
                "rPh" => phonetic = false,
                "c" => {
                    let value = cell_value(cell_type.as_deref(), &cell, shared);
                    if cell_capped && !value.is_empty() {
                        scan.truncated = true;
                    }
                    place_cell(&mut cells, cell_column, value, &mut scan.truncated);
                    cell.clear();
                    cell_type = None;
                    capture = false;
                    in_cell = false;
                    phonetic = false;
                    cell_capped = false;
                }
                "row" => {
                    capture = false;
                    in_cell = false;
                    phonetic = false;
                    let stop = scan.close_row(&mut out, &cells, max_chars);
                    cells.clear();
                    if stop {
                        break;
                    }
                }
                _ => {}
            },
        }
    }
    (out, scan.truncated)
}

/// Resolves one cell, dereferencing shared strings.
fn cell_value(cell_type: Option<&str>, cell: &str, shared: &[String]) -> String {
    match cell_type {
        Some("s") => cell
            .trim()
            .parse::<usize>()
            .ok()
            .and_then(|index| shared.get(index))
            .cloned()
            .unwrap_or_default(),
        _ => cell.trim().to_owned(),
    }
}

/// Places one cell at its worksheet column, padding skipped columns.
fn place_cell(cells: &mut Vec<String>, column: Option<usize>, value: String, truncated: &mut bool) {
    let target = column.unwrap_or(cells.len());
    if target >= SHEET_MAX_COLUMNS {
        if !value.is_empty() {
            *truncated = true;
        }
        return;
    }
    while cells.len() < target {
        cells.push(String::new());
    }
    match cells.get_mut(target) {
        Some(slot) => *slot = value,
        None => cells.push(value),
    }
}

/// Reads the 0-based column index from a cell reference such as `AB12`.
fn column_of(reference: &str) -> Option<usize> {
    let mut index = 0_usize;
    let mut seen = false;
    for ch in reference.trim().chars() {
        let upper = ch.to_ascii_uppercase();
        if !upper.is_ascii_alphabetic() {
            break;
        }
        let digit = usize::try_from(upper.to_digit(36)?.checked_sub(10)?).ok()?;
        index = index.checked_mul(26)?.checked_add(digit.checked_add(1)?)?;
        seen = true;
    }
    if seen { index.checked_sub(1) } else { None }
}

/// Appends one tab-separated row to `out`.
///
/// The leading newline and the tab separators count against `budget` too, so
/// the returned text never exceeds it. Returns whether the row was clipped and
/// how many characters were written.
fn push_row(out: &mut String, cells: &[String], budget: usize) -> (bool, usize) {
    let separator = usize::from(!out.is_empty());
    if separator > budget {
        return (true, 0);
    }
    if separator == 1 {
        out.push('\n');
    }
    let mut written = separator;
    let mut first = true;
    for cell in cells {
        if !first {
            if written.saturating_add(1) > budget {
                return (true, written);
            }
            out.push('\t');
            written = written.saturating_add(1);
        }
        let width = cell.chars().count();
        if written.saturating_add(width) > budget {
            let remaining = budget.saturating_sub(written);
            let clipped = clip_chars(cell, remaining);
            written = written.saturating_add(clipped.chars().count());
            out.push_str(&clipped);
            return (true, written);
        }
        out.push_str(cell.as_str());
        written = written.saturating_add(width);
        first = false;
    }
    (false, written)
}

/// Returns the first `max_chars` characters of `value`.
fn clip_chars(value: &str, max_chars: usize) -> String {
    match value.char_indices().nth(max_chars) {
        Some((index, _)) => value.get(..index).unwrap_or_default().to_owned(),
        None => value.to_owned(),
    }
}
