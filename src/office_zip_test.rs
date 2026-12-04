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

/// Rewrites every declared uncompressed size in the archive to `size`.
fn understate_uncompressed_size(mut zip: Vec<u8>, size: u32) -> Vec<u8> {
    let mut targets = Vec::new();
    for (index, window) in zip.windows(4).enumerate() {
        if window == b"PK\x03\x04" {
            targets.push(index.saturating_add(22));
        }
        if window == b"PK\x01\x02" {
            targets.push(index.saturating_add(24));
        }
    }
    for start in targets {
        if let Some(slot) = zip.get_mut(start..start.saturating_add(4)) {
            slot.copy_from_slice(&size.to_le_bytes());
        }
    }
    zip
}

/// # Panics
///
/// Panics when an understated uncompressed size clips a deflated part.
#[test]
fn deflated_part_ignores_an_understated_size_hint() {
    let zip = understate_uncompressed_size(zip_archive_deflated(&[("part.xml", PAYLOAD)]), 1);
    let archive = archive_with_one_part(&zip);
    let parts = archive.matching("", ".xml");
    let part = parts.first().expect("fixture part");
    let mut budget = 64_usize;
    let (bytes, clipped) = archive.read(part, &mut budget).expect("full read");
    assert_eq!(bytes.as_slice(), PAYLOAD);
    assert!(!clipped, "a header size hint must not clip the part");
}

/// Appends a ZIP archive comment and points the EOCD at it.
///
/// # Panics
///
/// Panics when the fixture archive is shorter than its own EOCD.
fn with_comment(mut zip: Vec<u8>, comment: &[u8]) -> Vec<u8> {
    let length = u16::try_from(comment.len()).unwrap();
    let end = zip.len().saturating_sub(22);
    zip[end.saturating_add(20)..end.saturating_add(22)].copy_from_slice(&length.to_le_bytes());
    zip.extend_from_slice(comment);
    zip
}

/// # Panics
///
/// Panics when a signature inside the archive comment hides the real EOCD.
#[test]
fn comment_containing_the_end_signature_still_opens() {
    let mut comment = b"PK\x05\x06".to_vec();
    comment.extend_from_slice(&[0_u8; 10]);
    let zip = with_comment(zip_archive(&[("part.xml", PAYLOAD)]), &comment);
    let archive = archive_with_one_part(&zip);
    let parts = archive.matching("", ".xml");
    let part = parts.first().expect("fixture part");
    let mut budget = 64_usize;
    let (bytes, clipped) = archive.read(part, &mut budget).expect("full read");
    assert_eq!(bytes.as_slice(), PAYLOAD);
    assert!(!clipped, "a commented archive reads the same part");
}

/// Sets the "encrypted" general-purpose flag on every archive record.
fn mark_encrypted(mut zip: Vec<u8>) -> Vec<u8> {
    let mut targets = Vec::new();
    for (index, window) in zip.windows(4).enumerate() {
        if window == b"PK\x03\x04" {
            targets.push(index.saturating_add(6));
        }
        if window == b"PK\x01\x02" {
            targets.push(index.saturating_add(8));
        }
    }
    for start in targets {
        if let Some(slot) = zip.get_mut(start..start.saturating_add(2)) {
            let mut flags = [0_u8; 2];
            flags.copy_from_slice(slot);
            slot.copy_from_slice(&(u16::from_le_bytes(flags) | 1).to_le_bytes());
        }
    }
    zip
}

/// # Panics
///
/// Panics when an encrypted part is returned as if it were plain XML.
#[test]
fn encrypted_part_is_refused() {
    let zip = mark_encrypted(zip_archive(&[("part.xml", PAYLOAD)]));
    let archive = archive_with_one_part(&zip);
    let parts = archive.matching("", ".xml");
    let part = parts.first().expect("fixture part");
    let mut budget = 64_usize;
    assert!(
        archive.read(part, &mut budget).is_none(),
        "encrypted payload must not reach the XML scanner"
    );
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
