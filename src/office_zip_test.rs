use crate::office_zip::Archive;
use crate::test_support::{zip_archive, zip_archive_deflated};

const PAYLOAD: &[u8] = b"0123456789abcdef";

/// Opens the archive and returns its single listed part.
///
/// # Panics
///
/// Panics when the fixture archive or its part cannot be read.
fn archive_with_one_part(zip: &[u8]) -> Archive<'_> {
    let archive = Archive::open(zip).expect("fixture archive");
    assert_eq!(archive.matching("", ".xml").len(), 1, "one fixture part");
    archive
}

/// # Panics
///
/// Panics when a stored part larger than the budget is not reported as clipped.
#[test]
fn stored_part_reports_a_budget_clip() {
    let zip = zip_archive(&[("part.xml", PAYLOAD)]);
    let archive = archive_with_one_part(&zip);
    let parts = archive.matching("", ".xml");
    let part = parts.first().expect("fixture part");
    let mut budget = 4_usize;
    let (bytes, clipped) = archive.read(part, &mut budget).expect("clipped read");
    assert_eq!(bytes.as_slice(), b"0123");
    assert!(clipped, "a part larger than the budget must report a clip");
}

/// # Panics
///
/// Panics when a deflated part larger than the budget is not reported clipped.
#[test]
fn deflated_part_reports_a_budget_clip() {
    let zip = zip_archive_deflated(&[("part.xml", PAYLOAD)]);
    let archive = archive_with_one_part(&zip);
    let parts = archive.matching("", ".xml");
    let part = parts.first().expect("fixture part");
    let mut budget = 4_usize;
    let (bytes, clipped) = archive.read(part, &mut budget).expect("clipped read");
    assert_eq!(bytes.as_slice(), b"0123");
    assert!(clipped, "an inflated part must report the clip too");
}

/// # Panics
///
/// Panics when a part that fits the budget is reported as clipped.
#[test]
fn part_within_budget_is_not_clipped() {
    let zip = zip_archive(&[("part.xml", PAYLOAD)]);
    let archive = archive_with_one_part(&zip);
    let parts = archive.matching("", ".xml");
    let part = parts.first().expect("fixture part");
    let mut budget = 64_usize;
    let (bytes, clipped) = archive.read(part, &mut budget).expect("full read");
    assert_eq!(bytes.as_slice(), PAYLOAD);
    assert!(!clipped, "a part inside the budget is complete");
}

/// # Panics
///
/// Panics when an exhausted budget still yields bytes.
#[test]
fn exhausted_budget_refuses_the_read() {
    let zip = zip_archive(&[("part.xml", PAYLOAD)]);
    let archive = archive_with_one_part(&zip);
    let parts = archive.matching("", ".xml");
    let part = parts.first().expect("fixture part");
    let mut budget = 0_usize;
    assert!(
        archive.read(part, &mut budget).is_none(),
        "a zero budget must refuse instead of probing one byte"
    );
}
