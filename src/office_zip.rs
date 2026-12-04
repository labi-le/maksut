//! Bounded reader for the ZIP container of Office Open XML attachments.
//!
//! Only the central directory and the requested parts are touched, every read
//! is capped, and both stored and deflated entries are supported.

use core::cmp::min;
use flate2::read::DeflateDecoder;
use std::io::Read as _;

/// Most central-directory entries inspected in one archive.
const ARCHIVE_MAX_ENTRIES: usize = 4096;
/// Most bytes taken from one archived part.
const PART_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Most bytes inflated across every part of one attachment.
pub(crate) const ARCHIVE_MAX_INFLATED: usize = 32 * 1024 * 1024;

/// End-of-central-directory signature.
const END_OF_DIRECTORY: [u8; 4] = [b'P', b'K', 5, 6];
/// Central-directory file-header signature.
const DIRECTORY_SIGNATURE: u32 = 0x0201_4b50;
/// Smallest central-directory record: the fixed header, no name or extra.
const DIRECTORY_MIN_BYTES: usize = 46;
/// Local file-header signature.
const LOCAL_SIGNATURE: u32 = 0x0403_4b50;

/// One part of a ZIP archive with the bytes needed to read it.
pub(crate) struct Part {
    /// Part path inside the archive.
    pub name: String,
    /// Compression method: `0` stored, `8` deflate.
    pub method: u16,
    /// Compressed bytes recorded in the central directory.
    pub compressed: usize,
    /// Offset of the local file header.
    pub offset: usize,
    /// Whether the entry is encrypted (general-purpose flag bit 0).
    pub encrypted: bool,
}

/// ZIP archive opened over the downloaded attachment bytes.
pub(crate) struct Archive<'zip> {
    /// Whole archive as downloaded.
    bytes: &'zip [u8],
    /// Central-directory parts in archive order.
    parts: Vec<Part>,
}

impl<'zip> Archive<'zip> {
    /// Parses the central directory of `bytes`.
    pub(crate) fn open(bytes: &'zip [u8]) -> Option<Self> {
        Some(Self {
            bytes,
            parts: zip_entries(bytes)?,
        })
    }

    /// Whether the archive lists a part with exactly this path.
    pub(crate) fn has(&self, name: &str) -> bool {
        self.parts.iter().any(|part| part.name == name)
    }

    /// Reads one part by its exact path, charging `budget`.
    ///
    /// The flag is `true` when the byte cap clipped the part.
    pub(crate) fn part(&self, name: &str, budget: &mut usize) -> Option<(Vec<u8>, bool)> {
        let entry = self.parts.iter().find(|part| part.name == name)?;
        read_part(self.bytes, entry, budget)
    }

    /// Every part whose path starts with `prefix` and ends with `suffix`.
    pub(crate) fn matching(&self, prefix: &str, suffix: &str) -> Vec<&Part> {
        self.parts
            .iter()
            .filter(|part| part.name.starts_with(prefix) && part.name.ends_with(suffix))
            .collect()
    }

    /// Reads one already listed part, charging `budget`.
    ///
    /// The flag is `true` when the byte cap clipped the part.
    pub(crate) fn read(&self, part: &Part, budget: &mut usize) -> Option<(Vec<u8>, bool)> {
        read_part(self.bytes, part, budget)
    }
}

/// Parses the central directory into parts.
fn zip_entries(zip: &[u8]) -> Option<Vec<Part>> {
    let directory = end_of_directory(zip)?;
    let count = usize::from(u16_at(zip, directory.checked_add(10)?)?);
    let start = usize::try_from(u32_at(zip, directory.checked_add(16)?)?).ok()?;
    if count == 0 || count > ARCHIVE_MAX_ENTRIES {
        return None;
    }
    // The entry count comes from the archive; require room for the smallest
    // possible records before trusting it with an allocation.
    let declared = count.checked_mul(DIRECTORY_MIN_BYTES)?;
    if start.checked_add(declared)? > zip.len() {
        return None;
    }
    let mut cursor = start;
    let mut parts = Vec::with_capacity(count);
    for _ in 0..count {
        if u32_at(zip, cursor)? != DIRECTORY_SIGNATURE {
            return None;
        }
        let flags = u16_at(zip, cursor.checked_add(8)?)?;
        let method = u16_at(zip, cursor.checked_add(10)?)?;
        let compressed = u32_at(zip, cursor.checked_add(20)?)?;
        let size = u32_at(zip, cursor.checked_add(24)?)?;
        let name_len = usize::from(u16_at(zip, cursor.checked_add(28)?)?);
        let extra_len = usize::from(u16_at(zip, cursor.checked_add(30)?)?);
        let comment_len = usize::from(u16_at(zip, cursor.checked_add(32)?)?);
        let offset = u32_at(zip, cursor.checked_add(42)?)?;
        if compressed == u32::MAX || size == u32::MAX || offset == u32::MAX {
            return None;
        }
        let name_start = cursor.checked_add(46)?;
        let name_end = name_start.checked_add(name_len)?;
        let name = String::from_utf8_lossy(zip.get(name_start..name_end)?).into_owned();
        parts.push(Part {
            name,
            method,
            compressed: usize::try_from(compressed).ok()?,
            offset: usize::try_from(offset).ok()?,
            encrypted: flags & 1 != 0,
        });
        cursor = name_end.checked_add(extra_len)?.checked_add(comment_len)?;
    }
    Some(parts)
}

/// Reads and, when needed, inflates one part of `zip`.
///
/// Returns the bytes and whether the byte cap clipped them. A zero limit (an
/// exhausted per-attachment budget) refuses the read instead of probing.
fn read_part(zip: &[u8], part: &Part, budget: &mut usize) -> Option<(Vec<u8>, bool)> {
    // Encrypted payloads are neither XML nor deflate; refuse them explicitly.
    if part.encrypted {
        return None;
    }
    if u32_at(zip, part.offset)? != LOCAL_SIGNATURE {
        return None;
    }
    let name_len = usize::from(u16_at(zip, part.offset.checked_add(26)?)?);
    let extra_len = usize::from(u16_at(zip, part.offset.checked_add(28)?)?);
    let data_start = part
        .offset
        .checked_add(30)?
        .checked_add(name_len)?
        .checked_add(extra_len)?;
    let raw = zip.get(data_start..data_start.checked_add(part.compressed)?)?;
    // The uncompressed size in the header is attacker-controlled, so it never
    // bounds decompression; only our own caps do.
    let limit = min(PART_MAX_BYTES, *budget);
    if limit == 0 {
        return None;
    }
    let (bytes, clipped) = match part.method {
        0 => {
            let kept = raw.get(..min(raw.len(), limit))?;
            (kept.to_vec(), raw.len() > limit)
        }
        8 => inflate(raw, limit)?,
        _ => return None,
    };
    *budget = budget.saturating_sub(bytes.len());
    Some((bytes, clipped))
}

/// Inflates a raw deflate stream up to `limit`, reporting whether more remained.
fn inflate(raw: &[u8], limit: usize) -> Option<(Vec<u8>, bool)> {
    let cap = u64::try_from(limit).ok()?.checked_add(1)?;
    let mut out = Vec::new();
    let read = DeflateDecoder::new(raw)
        .take(cap)
        .read_to_end(&mut out)
        .ok()?;
    if read == 0 {
        return None;
    }
    if out.len() > limit {
        out.truncate(limit);
        return Some((out, true));
    }
    Some((out, false))
}

/// Finds the end-of-central-directory record whose comment ends the archive.
///
/// The signature may also occur inside the archive comment, so only a record
/// whose declared comment length reaches the end of the buffer is accepted.
fn end_of_directory(zip: &[u8]) -> Option<usize> {
    let size = END_OF_DIRECTORY.len();
    for (index, window) in zip.windows(size).enumerate().rev() {
        if window != END_OF_DIRECTORY.as_slice() {
            continue;
        }
        let Some(comment_at) = index.checked_add(20) else {
            continue;
        };
        let Some(comment_len) = u16_at(zip, comment_at) else {
            continue;
        };
        let Some(end) = index
            .checked_add(22)
            .and_then(|tail| tail.checked_add(usize::from(comment_len)))
        else {
            continue;
        };
        if end == zip.len() {
            return Some(index);
        }
    }
    None
}

/// Reads a little-endian `u16` at `at`.
fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let chunk = bytes.get(at..at.checked_add(2)?)?;
    let fixed: [u8; 2] = chunk.try_into().ok()?;
    Some(u16::from_le_bytes(fixed))
}

/// Reads a little-endian `u32` at `at`.
fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let chunk = bytes.get(at..at.checked_add(4)?)?;
    let fixed: [u8; 4] = chunk.try_into().ok()?;
    Some(u32::from_le_bytes(fixed))
}
