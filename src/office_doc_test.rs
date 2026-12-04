use crate::office_doc::{OfficeKind, detect, extract};
use crate::test_support::{zip_archive, zip_archive_deflated};
use core::fmt::Write as _;

const SHEET: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
<row r="1"><c r="A1" t="inlineStr"><is><t>Gemini</t></is></c><c r="B1" t="inlineStr"><is><t>Цена</t></is></c></row>
<row r="2"><c r="A2" t="s"><v>0</v></c><c r="B2"><v>4.12</v></c></row>
</sheetData></worksheet>"#;

const SHARED: &str = r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>gemini-2.5-flash</t></si></sst>"#;

/// # Panics
///
/// Panics when the detection fixture violates the expected kind.
#[test]
fn office_kinds_are_recognized_by_name_and_mime() {
    assert_eq!(
        detect(Some("prices.XLSX"), None),
        Some(OfficeKind::Xlsx),
        "extension is matched case-insensitively"
    );
    assert_eq!(
        detect(
            None,
            Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document")
        ),
        Some(OfficeKind::Docx)
    );
    assert_eq!(
        detect(
            None,
            Some("application/vnd.openxmlformats-officedocument.presentationml.presentation")
        ),
        Some(OfficeKind::Pptx)
    );
    assert_eq!(detect(Some("report.pdf"), Some("application/pdf")), None);
    assert_eq!(
        detect(Some("xlsx"), None),
        None,
        "a name without a dot has no extension"
    );
}

/// # Panics
///
/// Panics when the generated presentation fixture cannot be built or read.
#[test]
fn pptx_slide_parts_are_capped_with_a_marker() {
    let mut owned: Vec<(String, Vec<u8>)> = Vec::new();
    for index in 0_usize..40 {
        let xml = format!(
            "<p:sld><p:cSld><a:p><a:r><a:t>слайд {index}</a:t></a:r></a:p></p:cSld></p:sld>"
        );
        owned.push((format!("ppt/slides/slide{index}.xml"), xml.into_bytes()));
    }
    let entries: Vec<(&str, &[u8])> = owned
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
        .collect();
    let zip = zip_archive(&entries);
    let text = extract(OfficeKind::Pptx, &zip, 12_000).expect("pptx text");
    assert!(text.contains("слайд 0"), "{text}");
    assert!(
        !text.contains("слайд 39"),
        "slide cap must cut the tail: {text}"
    );
    assert!(text.contains("...[усечено]"), "{text}");
}

/// # Panics
///
/// Panics when the stored xlsx fixture yields no expected text.
#[test]
fn xlsx_inline_and_shared_strings_become_rows() {
    let zip = zip_archive(&[
        ("xl/sharedStrings.xml", SHARED.as_bytes()),
        ("xl/worksheets/sheet1.xml", SHEET.as_bytes()),
    ]);
    let text = extract(OfficeKind::Xlsx, &zip, 12_000).expect("xlsx text");
    assert!(text.contains("Gemini\tЦена"), "{text}");
    assert!(text.contains("gemini-2.5-flash\t4.12"), "{text}");
}

/// # Panics
///
/// Panics when the deflated xlsx fixture yields no expected text.
#[test]
fn xlsx_deflated_parts_are_inflated() {
    let zip = zip_archive_deflated(&[
        ("xl/sharedStrings.xml", SHARED.as_bytes()),
        ("xl/worksheets/sheet1.xml", SHEET.as_bytes()),
    ]);
    let text = extract(OfficeKind::Xlsx, &zip, 12_000).expect("deflated xlsx text");
    assert!(text.contains("gemini-2.5-flash\t4.12"), "{text}");
}

/// # Panics
///
/// Panics when the generated sheet fixture cannot be built or read.
#[test]
fn xlsx_large_sheet_is_truncated_with_a_marker() {
    let mut rows = String::from("<worksheet><sheetData>");
    for index in 0_usize..400 {
        write!(
            rows,
            r#"<row r="{index}"><c r="A{index}" t="inlineStr"><is><t>row {index}</t></is></c></row>"#
        )
        .expect("infallible write to a String");
    }
    rows.push_str("</sheetData></worksheet>");
    let zip = zip_archive(&[("xl/worksheets/sheet1.xml", rows.as_bytes())]);
    let text = extract(OfficeKind::Xlsx, &zip, 12_000).expect("xlsx text");
    assert!(text.contains("row 0"), "{text}");
    assert!(
        !text.contains("row 399"),
        "row cap must cut the tail: {text}"
    );
    assert!(text.contains("...[усечено]"), "{text}");
}

/// # Panics
///
/// Panics when a sheet that ends exactly at the budget is marked as cut.
#[test]
fn xlsx_exact_budget_is_not_marked_truncated() {
    let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>0123456789</t></is></c></row></sheetData></worksheet>"#;
    let zip = zip_archive(&[("xl/worksheets/sheet1.xml", sheet.as_bytes())]);
    let text = extract(OfficeKind::Xlsx, &zip, 10).expect("xlsx text");
    assert_eq!(text, "0123456789");
}

/// # Panics
///
/// Panics when an empty row past the row cap is reported as dropped content.
#[test]
fn xlsx_empty_row_after_the_row_cap_is_not_marked_truncated() {
    let mut sheet = String::from("<worksheet><sheetData>");
    for index in 0_usize..200 {
        write!(
            sheet,
            r#"<row r="{index}"><c r="A{index}" t="inlineStr"><is><t>row {index}</t></is></c></row>"#
        )
        .expect("infallible write to a String");
    }
    sheet.push_str("<row r=\"201\"></row></sheetData></worksheet>");
    let zip = zip_archive(&[("xl/worksheets/sheet1.xml", sheet.as_bytes())]);
    let text = extract(OfficeKind::Xlsx, &zip, 12_000).expect("xlsx text");
    assert!(text.contains("row 199"), "{text}");
    assert!(!text.contains("усечено"), "nothing was dropped: {text}");
}

/// # Panics
///
/// Panics when formula or phonetic text past the row cap raises the marker.
#[test]
fn xlsx_formula_and_phonetic_text_past_the_row_cap_do_not_mark() {
    let mut sheet = String::from("<worksheet><sheetData>");
    for index in 0_usize..200 {
        write!(
            sheet,
            r#"<row r="{index}"><c r="A{index}" t="inlineStr"><is><t>row {index}</t></is></c></row>"#
        )
        .expect("infallible write to a String");
    }
    sheet.push_str(
        r#"<row r="201"><c r="A201" t="inlineStr"><is><rPh sb="0" eb="1"><t>ふりがな</t></rPh></is></c><c r="B201"><f>SUM(A1:A2)</f></c></row>"#,
    );
    sheet.push_str("</sheetData></worksheet>");
    let zip = zip_archive(&[("xl/worksheets/sheet1.xml", sheet.as_bytes())]);
    let text = extract(OfficeKind::Xlsx, &zip, 12_000).expect("xlsx text");
    assert!(text.contains("row 199"), "{text}");
    assert!(
        !text.contains("усечено"),
        "formula and phonetic text are not cell values: {text}"
    );
}

/// # Panics
///
/// Panics when a document that ends exactly at the budget is marked as cut.
#[test]
fn docx_exact_budget_with_a_trailing_paragraph_is_not_marked_truncated() {
    let document = "<w:document><w:body><w:p><w:r><w:t>0123456789</w:t></w:r></w:p><w:p/></w:body></w:document>";
    let zip = zip_archive(&[("word/document.xml", document.as_bytes())]);
    let text = extract(OfficeKind::Docx, &zip, 10).expect("docx text");
    assert_eq!(text, "0123456789");
}

/// # Panics
///
/// Panics when a part clipped by the per-part cap loses its truncation marker.
#[test]
fn docx_part_clipped_by_the_per_part_cap_keeps_the_marker() {
    let mut document = String::from("<w:document><w:body><w:p><w:r><w:t>short</w:t></w:r></w:p>");
    for _ in 0_usize..2_200_000 {
        document.push_str("<!--c-->");
    }
    document.push_str("</w:body></w:document>");
    let zip = zip_archive_deflated(&[("word/document.xml", document.as_bytes())]);
    let text = extract(OfficeKind::Docx, &zip, 12_000).expect("docx text");
    assert!(text.contains("short"), "{text}");
    assert!(
        text.contains("...[усечено]"),
        "a clipped part must be marked: {text}"
    );
}

/// # Panics
///
/// Panics when CDATA text is dropped or entity-decoded.
#[test]
fn xlsx_inline_cdata_text_is_kept() {
    let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t><![CDATA[a & b]]></t></is></c></row></sheetData></worksheet>"#;
    let zip = zip_archive(&[("xl/worksheets/sheet1.xml", sheet.as_bytes())]);
    let text = extract(OfficeKind::Xlsx, &zip, 12_000).expect("xlsx text");
    assert_eq!(text, "a & b", "CDATA must arrive verbatim: {text}");
}

/// # Panics
///
/// Panics when text after an unclosed value leaks into the next cell.
#[test]
fn xlsx_unclosed_value_does_not_leak_into_the_next_cell() {
    let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1"><v>1</c><c r="B1">7</c><c r="C1"><v>3</v></c></row></sheetData></worksheet>"#;
    let zip = zip_archive(&[("xl/worksheets/sheet1.xml", sheet.as_bytes())]);
    let text = extract(OfficeKind::Xlsx, &zip, 12_000).expect("xlsx text");
    assert_eq!(text, "1\t\t3", "stray text must not fill B1: {text}");
}

/// # Panics
///
/// Panics when text after an unclosed shared string leaks into the next one.
#[test]
fn xlsx_unclosed_shared_string_does_not_leak_into_the_next_one() {
    let shared = "<sst><si><t>first</si><si>junk<t>second</t></si></sst>";
    let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row></sheetData></worksheet>"#;
    let zip = zip_archive(&[
        ("xl/sharedStrings.xml", shared.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
    ]);
    let text = extract(OfficeKind::Xlsx, &zip, 12_000).expect("xlsx text");
    assert_eq!(text, "first\tsecond", "stray text must not join: {text}");
}

/// # Panics
///
/// Panics when inline phonetic runs leak into the cell value.
#[test]
fn xlsx_inline_phonetic_runs_are_not_part_of_the_cell_value() {
    let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><r><t>main</t></r><rPh sb="0" eb="2"><t>ph</t></rPh></is></c></row></sheetData></worksheet>"#;
    let zip = zip_archive(&[("xl/worksheets/sheet1.xml", sheet.as_bytes())]);
    let text = extract(OfficeKind::Xlsx, &zip, 12_000).expect("xlsx text");
    assert_eq!(text, "main", "inline furigana must stay out: {text}");
}

/// # Panics
///
/// Panics when phonetic runs leak into the cell value.
#[test]
fn xlsx_phonetic_runs_are_not_part_of_the_cell_value() {
    let shared = r#"<sst><si><r><t>main</t></r><rPh sb="0" eb="2"><t>ph</t></rPh></si></sst>"#;
    let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c></row></sheetData></worksheet>"#;
    let zip = zip_archive(&[
        ("xl/sharedStrings.xml", shared.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
    ]);
    let text = extract(OfficeKind::Xlsx, &zip, 12_000).expect("xlsx text");
    assert_eq!(text.trim(), "main", "phonetic runs must stay out: {text}");
}

/// # Panics
///
/// Panics when single-quoted or tab-separated attributes lose their meaning.
#[test]
fn xlsx_single_quoted_attributes_keep_columns_and_shared_strings() {
    let shared = "<sst><si><t>xlsx-string</t></si></sst>";
    let sheet = "<worksheet><sheetData><row r='1'><c r='A1' t='inlineStr'><is><t>left</t></is></c><c r='C1'\tt='s'><v>0</v></c></row></sheetData></worksheet>";
    let zip = zip_archive(&[
        ("xl/sharedStrings.xml", shared.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
    ]);
    let text = extract(OfficeKind::Xlsx, &zip, 12_000).expect("xlsx text");
    assert!(text.contains("left\t\txlsx-string"), "{text}");
}

/// # Panics
///
/// Panics when the sparse fixture loses its column positions.
#[test]
fn xlsx_sparse_cells_keep_their_columns() {
    let sheet = r#"<worksheet><sheetData>
<row r="1"><c r="A1" t="inlineStr"><is><t>left</t></is></c><c r="C1" t="inlineStr"><is><t>right</t></is></c></row>
<row r="2"><c r="A2"><v>1</v></c><c r="B2"/><c r="C2"><v>3</v></c></row>
</sheetData></worksheet>"#;
    let zip = zip_archive(&[("xl/worksheets/sheet1.xml", sheet.as_bytes())]);
    let text = extract(OfficeKind::Xlsx, &zip, 12_000).expect("xlsx text");
    assert!(text.contains("left\t\tright"), "{text}");
    assert!(text.contains("1\t\t3"), "{text}");
}

/// # Panics
///
/// Panics when an empty shared string shifts later cell indexes.
#[test]
fn xlsx_empty_shared_string_keeps_later_indexes() {
    let shared = "<sst><si><t>first</t></si><si/><si><t>third</t></si></sst>";
    let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c><c r="C1" t="s"><v>2</v></c></row></sheetData></worksheet>"#;
    let zip = zip_archive(&[
        ("xl/sharedStrings.xml", shared.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
    ]);
    let text = extract(OfficeKind::Xlsx, &zip, 12_000).expect("xlsx text");
    assert!(text.contains("first\t\tthird"), "{text}");
}

/// # Panics
///
/// Panics when Word table cells are split onto separate lines.
#[test]
fn docx_table_rows_stay_on_one_line() {
    let document = "<w:document><w:body><w:p><w:r><w:t>before</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p><w:p><w:r><w:t>a2</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>b</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:body></w:document>";
    let zip = zip_archive(&[("word/document.xml", document.as_bytes())]);
    let text = extract(OfficeKind::Docx, &zip, 12_000).expect("docx text");
    assert_eq!(
        text.trim(),
        "before\na a2\tb",
        "cells stay on the row: {text}"
    );
}

/// # Panics
///
/// Panics when an unreadable shared-string table blanks cells silently.
#[test]
fn xlsx_unreadable_shared_strings_keeps_the_marker() {
    let shared = "<sst><si><t>alpha</t></si></sst>";
    let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1"><v>7</v></c></row></sheetData></worksheet>"#;
    let mut zip = zip_archive(&[
        ("xl/sharedStrings.xml", shared.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
    ]);
    zip[0..4].copy_from_slice(b"XXXX");
    let text = extract(OfficeKind::Xlsx, &zip, 100).expect("xlsx text");
    assert!(text.contains("...[усечено]"), "{text}");
}

/// # Panics
///
/// Panics when a row longer than the budget keeps cells past the cap.
#[test]
fn xlsx_row_budget_caps_cells_in_aggregate() {
    let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>0123456789</t></is></c><c r="B1" t="inlineStr"><is><t>abcdefghij</t></is></c></row></sheetData></worksheet>"#;
    let zip = zip_archive(&[("xl/worksheets/sheet1.xml", sheet.as_bytes())]);
    let text = extract(OfficeKind::Xlsx, &zip, 15).expect("xlsx text");
    assert!(text.starts_with("0123456789\tabcd"), "{text}");
    assert!(text.contains("...[усечено]"), "{text}");
}

/// # Panics
///
/// Panics when a shared-string index is clipped by the row budget.
#[test]
fn xlsx_shared_index_is_not_clipped_by_the_row_budget() {
    let mut shared = String::from("<sst>");
    for index in 0_usize..=100 {
        let text = match index {
            10 => "X",
            100 => "Y",
            _ => ".",
        };
        write!(shared, "<si><t>{text}</t></si>").expect("infallible write to a String");
    }
    shared.push_str("</sst>");
    let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>01234567</t></is></c><c r="B1" t="s"><v>100</v></c></row></sheetData></worksheet>"#;
    let zip = zip_archive(&[
        ("xl/sharedStrings.xml", shared.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
    ]);
    let text = extract(OfficeKind::Xlsx, &zip, 10).expect("xlsx text");
    assert!(text.contains('Y'), "{text}");
    assert!(
        !text.contains('X'),
        "the index must not resolve entry 10: {text}"
    );
}

/// # Panics
///
/// Panics when shared strings bypass the row budget.
#[test]
fn xlsx_shared_cells_respect_the_row_budget() {
    let shared = "<sst><si><t>0123456789</t></si><si><t>abcdefghij</t></si></sst>";
    let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row></sheetData></worksheet>"#;
    let zip = zip_archive(&[
        ("xl/sharedStrings.xml", shared.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
    ]);
    let text = extract(OfficeKind::Xlsx, &zip, 15).expect("xlsx text");
    assert!(text.starts_with("0123456789\tabcd"), "{text}");
    assert!(text.contains("...[усечено]"), "{text}");
}

/// # Panics
///
/// Panics when a whitespace-only cell clipped by the budget sets the marker.
#[test]
fn xlsx_whitespace_only_over_budget_has_no_marker() {
    let padded = " ".repeat(20);
    let sheet = format!(
        r#"<worksheet><sheetData><row r="1"><c r="A1"><v>{padded}</v></c><c r="B1"><v>7</v></c></row></sheetData></worksheet>"#
    );
    let zip = zip_archive(&[("xl/worksheets/sheet1.xml", sheet.as_bytes())]);
    let text = extract(OfficeKind::Xlsx, &zip, 10).expect("xlsx text");
    assert!(text.contains('7'), "{text}");
    assert!(!text.contains("...[усечено]"), "{text}");
}

/// # Panics
///
/// Panics when an unreferenced clipped string still raises the marker.
#[test]
fn xlsx_unreferenced_clipped_shared_string_has_no_marker() {
    let shared = "<sst><si><t>0123456789abcdef</t></si><si><t>used</t></si></sst>";
    let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>1</v></c></row></sheetData></worksheet>"#;
    let zip = zip_archive(&[
        ("xl/sharedStrings.xml", shared.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
    ]);
    let text = extract(OfficeKind::Xlsx, &zip, 10).expect("xlsx text");
    assert_eq!(text, "used");
}

/// # Panics
///
/// Panics when a clipped shared string loses its truncation marker.
#[test]
fn xlsx_shared_string_over_the_budget_keeps_the_marker() {
    let shared = "<sst><si><t>0123456789abcdef</t></si></sst>";
    let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c></row></sheetData></worksheet>"#;
    let zip = zip_archive(&[
        ("xl/sharedStrings.xml", shared.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
    ]);
    let text = extract(OfficeKind::Xlsx, &zip, 10).expect("xlsx text");
    assert!(text.starts_with("0123456789"), "{text}");
    assert!(text.contains("...[усечено]"), "{text}");
}

/// # Panics
///
/// Panics when a single oversized cell loses its truncation marker.
#[test]
fn xlsx_single_cell_over_the_budget_keeps_the_marker() {
    let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>0123456789abcdef</t></is></c></row></sheetData></worksheet>"#;
    let zip = zip_archive(&[("xl/worksheets/sheet1.xml", sheet.as_bytes())]);
    let text = extract(OfficeKind::Xlsx, &zip, 10).expect("xlsx text");
    assert!(text.starts_with("0123456789"), "{text}");
    assert!(text.contains("...[усечено]"), "{text}");
}

/// # Panics
///
/// Panics when clipped Word text loses its truncation marker.
#[test]
fn docx_text_over_the_budget_keeps_the_marker() {
    let document = "<w:document><w:body><w:p><w:r><w:t>0123456789abcdef</w:t></w:r></w:p></w:body></w:document>";
    let zip = zip_archive(&[("word/document.xml", document.as_bytes())]);
    let text = extract(OfficeKind::Docx, &zip, 10).expect("docx text");
    assert!(text.starts_with("0123456789"), "{text}");
    assert!(text.contains("...[усечено]"), "{text}");
}

/// # Panics
///
/// Panics when the docx fixture yields no expected text.
#[test]
fn docx_paragraphs_and_entities_extract() {
    let document = r#"<w:document><w:body><w:p><w:r><w:t>Первый</w:t></w:r><w:r><w:t xml:space="preserve"> абзац</w:t></w:r></w:p><w:p><w:r><w:t>Второй &amp; последний</w:t></w:r></w:p></w:body></w:document>"#;
    let zip = zip_archive(&[("word/document.xml", document.as_bytes())]);
    let text = extract(OfficeKind::Docx, &zip, 12_000).expect("docx text");
    assert!(text.contains("Первый абзац"), "{text}");
    assert!(text.contains("Второй & последний"), "{text}");
}

/// # Panics
///
/// Panics when the pptx fixture yields no expected text order.
#[test]
fn pptx_slides_extract_in_numeric_order() {
    let slide_two = "<p:sld><p:cSld><a:p><a:r><a:t>Второй слайд</a:t></a:r></a:p></p:cSld></p:sld>";
    let slide_ten =
        "<p:sld><p:cSld><a:p><a:r><a:t>Десятый слайд</a:t></a:r></a:p></p:cSld></p:sld>";
    let zip = zip_archive(&[
        ("ppt/slides/slide10.xml", slide_ten.as_bytes()),
        ("ppt/slides/slide2.xml", slide_two.as_bytes()),
    ]);
    let text = extract(OfficeKind::Pptx, &zip, 12_000).expect("pptx text");
    let second = text.find("Второй слайд").expect("second slide");
    let tenth = text.find("Десятый слайд").expect("tenth slide");
    assert!(second < tenth, "slides follow their number: {text}");
}

/// # Panics
///
/// Panics when an unreadable archive yields text.
#[test]
fn broken_archives_and_empty_text_return_none() {
    let zipped = zip_archive(&[("xl/worksheets/sheet1.xml", SHARED.as_bytes())]);
    assert_eq!(extract(OfficeKind::Xlsx, &zipped, 12_000), None);
    assert_eq!(extract(OfficeKind::Docx, b"not a zip at all", 12_000), None);
}
