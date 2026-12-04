//! Worksheet table scanning for xlsx attachments.
//!
//! Rows are read with a bounded scanner: the character budget caps what each
//! row may keep, and rows past the row cap only prove whether content was
//! dropped.

use crate::office_xml::{
    XmlToken, attr, local_name, next_token, push_literal_capped, unescape_capped,
};

/// Most shared strings kept for cell lookups.
const SHARED_MAX_STRINGS: usize = 50_000;
/// Longest shared-string index kept from a `<v>` element.
const SHARED_INDEX_MAX_CHARS: usize = 20;
/// Most rows taken from one worksheet.
const SHEET_MAX_ROWS: usize = 200;
/// Most cells taken from one worksheet row.
const SHEET_MAX_COLUMNS: usize = 64;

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
    fn close_row(
        &mut self,
        out: &mut String,
        has_content: bool,
        cells: &[String],
        max_chars: usize,
    ) -> bool {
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

/// Where the scanner is inside one worksheet cell.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum CellState {
    /// Between rows and cells.
    #[default]
    Idle,
    /// Inside `<c>`, before its text run.
    InCell,
    /// Inside `<v>` or `<t>`, collecting cell text.
    Capturing,
    /// Inside `<rPh>`, whose text is not the cell value.
    Phonetic,
}

/// Per-sheet scan state shared by the worksheet tag handlers.
#[derive(Default)]
struct SheetReader {
    /// Cells of the row being built.
    cells: Vec<String>,
    /// Raw text of the current cell.
    cell: String,
    /// Characters captured for the current cell.
    captured: usize,
    /// `t` attribute of the current cell.
    cell_type: Option<String>,
    /// Zero-based column of the current cell.
    cell_column: Option<usize>,
    /// Where the scanner is inside the current cell.
    state: CellState,
    /// Whether the current cell text hit its capture limit.
    cell_capped: bool,
    /// Whether the current row cannot be emitted, so only content matters.
    skip_row: bool,
    /// Characters the current row can still show.
    row_room: usize,
    /// Characters already captured for the current row.
    row_used: usize,
    /// Whether a skipped row held any non-whitespace text.
    row_has_text: bool,
}

impl SheetReader {
    /// Captures one cell text run, bounded by what the row can still show.
    fn note_text(&mut self, raw: &str, literal: bool) {
        if self.state != CellState::Capturing {
            return;
        }
        self.row_has_text |= self.skip_row && !raw.trim().is_empty();
        if self.skip_row {
            return;
        }
        let before = self.captured;
        // A shared-string cell holds an index, not display text: clipping it to
        // the remaining row room would resolve a different entry.
        let limit = if self.cell_type.as_deref() == Some("s") {
            SHARED_INDEX_MAX_CHARS
        } else {
            self.row_room.saturating_sub(self.row_used)
        };
        self.cell_capped |=
            capture_cell_text(&mut self.cell, &mut self.captured, limit, raw, literal);
        self.row_used = self
            .row_used
            .saturating_add(self.captured.saturating_sub(before));
    }

    /// Applies one open tag to the reader state.
    fn open(&mut self, tag: &str, self_closing: bool, scan: &mut SheetScan, max_chars: usize) {
        match local_name(tag) {
            "row" => self.start_row(scan, max_chars),
            "c" => self.open_cell(tag, self_closing, scan),
            "rPh" if self.state == CellState::InCell => {
                self.state = if self_closing {
                    CellState::InCell
                } else {
                    CellState::Phonetic
                };
            }
            "v" | "t" if !self_closing && self.state == CellState::InCell => {
                self.state = CellState::Capturing;
            }
            _ => {}
        }
    }

    /// Starts a row, reserving what the sheet can still show.
    fn start_row(&mut self, scan: &SheetScan, max_chars: usize) {
        self.cells.clear();
        self.cell.clear();
        self.captured = 0;
        self.cell_type = None;
        self.cell_column = None;
        self.state = CellState::Idle;
        self.cell_capped = false;
        self.skip_row = scan.row_capped || scan.exhausted;
        self.row_room = max_chars.saturating_sub(scan.out_chars);
        self.row_used = 0;
        self.row_has_text = false;
    }

    /// Starts a cell and reads its `t` and `r` attributes.
    fn open_cell(&mut self, tag: &str, self_closing: bool, scan: &mut SheetScan) {
        self.cell.clear();
        self.captured = 0;
        self.cell_type = attr(tag, "t").map(str::to_owned);
        self.cell_column = attr(tag, "r").and_then(column_of);
        self.state = CellState::InCell;
        self.cell_capped = false;
        if !self_closing {
            return;
        }
        if !self.skip_row {
            place_cell(
                &mut self.cells,
                self.cell_column,
                String::new(),
                &mut scan.truncated,
            );
        }
        self.cell_type = None;
        self.state = CellState::Idle;
    }

    /// Applies one close tag, reporting whether the scan must stop.
    fn close(
        &mut self,
        tag: &str,
        out: &mut String,
        shared: &[SharedValue],
        scan: &mut SheetScan,
        max_chars: usize,
    ) -> bool {
        match local_name(tag) {
            "v" | "t" if self.state == CellState::Capturing => self.state = CellState::InCell,
            "rPh" if self.state == CellState::Phonetic => self.state = CellState::InCell,
            "c" => self.close_cell(shared, scan),
            "row" => return self.close_row(out, scan, max_chars),
            _ => {}
        }
        false
    }

    /// Places the finished cell value into the current row.
    fn close_cell(&mut self, shared: &[SharedValue], scan: &mut SheetScan) {
        if !self.skip_row {
            let (value, shared_clipped) = cell_value(self.cell_type.as_deref(), &self.cell, shared);
            // A shared string is longer than the index that captured it, so the
            // row budget is charged with the resolved length, not `captured`.
            let base = self.row_used.saturating_sub(self.captured);
            let room = self.row_room.saturating_sub(base);
            let too_long = value.chars().count() > room;
            let clipped = (self.cell_capped || too_long) && !value.is_empty();
            let fitted = if too_long {
                clip_chars(&value, room)
            } else {
                value
            };
            self.row_used = base.saturating_add(fitted.chars().count());
            scan.truncated |= shared_clipped || (clipped && !fitted.is_empty());
            place_cell(
                &mut self.cells,
                self.cell_column,
                fitted,
                &mut scan.truncated,
            );
        }
        self.cell.clear();
        self.cell_type = None;
        self.state = CellState::Idle;
        self.cell_capped = false;
    }

    /// Finishes the row, reporting whether the scan must stop.
    fn close_row(&mut self, out: &mut String, scan: &mut SheetScan, max_chars: usize) -> bool {
        self.state = CellState::Idle;
        let has_content = if self.skip_row {
            self.row_has_text
        } else {
            self.cells.iter().any(|value| !value.is_empty())
        };
        let stop = scan.close_row(out, has_content, &self.cells, max_chars);
        self.cells.clear();
        stop
    }
}

/// Renders worksheet rows as tab-separated cells.
pub(crate) fn sheet_text(xml: &str, shared: &[SharedValue], max_chars: usize) -> (String, bool) {
    let mut out = String::new();
    let mut reader = SheetReader::default();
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
        let stop = match token {
            XmlToken::Text(raw) => {
                reader.note_text(raw, false);
                false
            }
            XmlToken::Cdata(raw) => {
                reader.note_text(raw, true);
                false
            }
            XmlToken::Open { tag, self_closing } => {
                reader.open(tag, self_closing, &mut scan, max_chars);
                false
            }
            XmlToken::Close { tag } => reader.close(tag, &mut out, shared, &mut scan, max_chars),
        };
        if stop {
            break;
        }
    }
    (out, scan.truncated)
}

/// Resolves one cell, dereferencing shared strings.
fn cell_value(cell_type: Option<&str>, cell: &str, shared: &[SharedValue]) -> (String, bool) {
    match cell_type {
        Some("s") => cell
            .trim()
            .parse::<usize>()
            .ok()
            .and_then(|index| shared.get(index))
            .map_or_else(
                || (String::new(), true),
                |value| (value.text.clone(), value.clipped),
            ),
        _ => (cell.trim().to_owned(), false),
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

/// One shared string and whether the budget clipped it.
pub(crate) struct SharedValue {
    /// Text kept for cells that reference it.
    text: String,
    /// Whether the source string was longer than the budget.
    clipped: bool,
}

/// Reads the shared-string table of a workbook, clipping each value.
///
/// Phonetic runs (`<rPh>`) are Excel's furigana annotations, not cell text, so
/// their `<t>` content is skipped. The clipped flag stays per entry: it is only
/// reported when a shown cell references that entry.
pub(crate) fn shared_strings(xml: &str, max_chars: usize) -> Vec<SharedValue> {
    let mut values = Vec::new();
    let mut current = String::new();
    let mut captured = 0_usize;
    let mut capture = false;
    let mut phonetic = false;
    let mut clipped_value = false;
    let mut at = 0_usize;
    while let Some((token, next)) = next_token(xml, at) {
        at = next;
        match token {
            XmlToken::Text(raw) => {
                if capture {
                    let room = max_chars.saturating_sub(captured);
                    let (written, full) = unescape_capped(&mut current, raw, room);
                    captured = captured.saturating_add(written);
                    clipped_value |= full;
                }
            }
            XmlToken::Cdata(raw) => {
                if capture {
                    let room = max_chars.saturating_sub(captured);
                    let (written, full) = push_literal_capped(&mut current, raw, room);
                    captured = captured.saturating_add(written);
                    clipped_value |= full;
                }
            }
            XmlToken::Open { tag, self_closing } => match local_name(tag) {
                "si" => {
                    current.clear();
                    captured = 0;
                    phonetic = false;
                    capture = false;
                    clipped_value = false;
                    if self_closing && push_shared(&mut values, "", false) {
                        break;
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
                    let full = push_shared(&mut values, current.trim(), clipped_value);
                    capture = false;
                    if full {
                        break;
                    }
                }
                _ => {}
            },
        }
    }
    values
}

/// Appends one shared string, reporting whether the table is full.
///
/// Values are already clipped to the prompt budget while they are captured.
fn push_shared(values: &mut Vec<SharedValue>, value: &str, clipped: bool) -> bool {
    if values.len() >= SHARED_MAX_STRINGS {
        return true;
    }
    values.push(SharedValue {
        text: value.to_owned(),
        clipped,
    });
    false
}
