//! Files exported from the Python sandbox and queued for Telegram delivery.

use crate::attachment_image::{AttachmentOrigin, PreparedAttachment, sniff_image};
use crate::chat_urls::is_bidi_or_control;
use crate::media::MediaKind;
use crate::prelude::*;
use crate::python_sandbox::SandboxArtifact;
use crate::research_attachments::ResearchAttachment;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicU64, Ordering};
use tokio::fs;

/// Extensions a sandbox run may export.
const ALLOWED_EXTENSIONS: [&str; 13] = [
    "png", "jpg", "jpeg", "webp", "gif", "pdf", "csv", "txt", "json", "svg", "xlsx", "docx", "zip",
];
/// Extensions that must carry recognised image magic bytes.
const PHOTO_EXTENSIONS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];
/// Maximum characters in one display filename.
const MAX_FILENAME_CHARS: usize = 80;
/// Per-file raw byte ceiling.
const MAX_ARTIFACT_BYTES: u64 = 4 * 1024 * 1024;
/// Total raw byte ceiling for one sandbox call.
const TOTAL_ARTIFACT_BYTES: u64 = 6 * 1024 * 1024;
/// Bytes in one KiB for display formatting.
const KIB: u64 = 1024;
/// Bytes in one MiB for display formatting.
const MIB: u64 = 1024 * 1024;
/// Separates temp files written within the same millisecond.
static ARTIFACT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Outcome of validating and storing one call's artifacts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PreparedArtifactsOutcome {
    /// Attachments ready for the reply queue.
    pub attachments: Vec<ResearchAttachment>,
    /// Artifacts refused for invalid metadata, encoding, size or image bytes.
    pub rejected: usize,
    /// Valid artifacts dropped because the attachment or total byte budget was full.
    pub skipped: usize,
}

/// Validates artifacts, stores accepted bytes, and queues them as attachments.
pub(crate) async fn prepare_artifacts(
    artifacts: &[SandboxArtifact],
    download_dir: &Path,
    existing_count: usize,
    max_attachments: usize,
    max_file_bytes: u64,
) -> PreparedArtifactsOutcome {
    let per_file_cap = max_file_bytes.min(MAX_ARTIFACT_BYTES);
    let encoded_cap = usize::try_from(per_file_cap)
        .unwrap_or(usize::MAX)
        .div_ceil(3)
        .saturating_mul(4);
    let remaining_slots = max_attachments.saturating_sub(existing_count);
    let mut outcome = PreparedArtifactsOutcome::default();
    let mut total_bytes: u64 = 0;
    let mut dir_ready = false;
    for artifact in artifacts {
        let Some((filename, extension)) = sanitize_filename(&artifact.name) else {
            outcome.rejected = outcome.rejected.saturating_add(1);
            continue;
        };
        if outcome.attachments.len() >= remaining_slots {
            outcome.skipped = outcome.skipped.saturating_add(1);
            continue;
        }
        if artifact.data_b64.len() > encoded_cap {
            outcome.rejected = outcome.rejected.saturating_add(1);
            continue;
        }
        let remaining_total = TOTAL_ARTIFACT_BYTES.saturating_sub(total_bytes);
        let estimated_min = u64::try_from(artifact.data_b64.len().checked_div(4).unwrap_or(0))
            .unwrap_or(u64::MAX)
            .saturating_mul(3)
            .saturating_sub(2);
        if estimated_min > remaining_total {
            outcome.skipped = outcome.skipped.saturating_add(1);
            continue;
        }
        let Some(bytes) = decode_base64(&artifact.data_b64) else {
            outcome.rejected = outcome.rejected.saturating_add(1);
            continue;
        };
        let byte_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if byte_len > per_file_cap {
            outcome.rejected = outcome.rejected.saturating_add(1);
            continue;
        }
        let is_photo = PHOTO_EXTENSIONS.contains(&extension.as_str());
        if is_photo && sniff_image(&bytes).is_none() {
            outcome.rejected = outcome.rejected.saturating_add(1);
            continue;
        }
        let total_after = total_bytes.saturating_add(byte_len);
        if total_after > TOTAL_ARTIFACT_BYTES {
            outcome.skipped = outcome.skipped.saturating_add(1);
            continue;
        }
        if !dir_ready && fs::create_dir_all(download_dir).await.is_err() {
            outcome.rejected = outcome.rejected.saturating_add(1);
            continue;
        }
        dir_ready = true;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis());
        let sequence = ARTIFACT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = download_dir.join(format!("attach-py-{stamp}-{sequence}.{extension}"));
        if fs::write(&path, &bytes).await.is_err() {
            drop(fs::remove_file(&path).await);
            outcome.rejected = outcome.rejected.saturating_add(1);
            continue;
        }
        let kind = if is_photo {
            MediaKind::Photo
        } else {
            MediaKind::Document
        };
        let url = format!("python://artifact/{sequence}/{filename}");
        outcome.attachments.push(ResearchAttachment {
            url,
            filename: filename.clone(),
            prepared: Some(PreparedAttachment {
                path,
                kind,
                filename,
                host: None,
                url_path: None,
                bytes: byte_len,
                origin: AttachmentOrigin::Direct,
            }),
        });
        total_bytes = total_after;
    }
    outcome
}

/// Renders the queued files and unconfirmed-delivery notice for the model.
pub(crate) fn format_summary(outcome: &PreparedArtifactsOutcome) -> Option<String> {
    if outcome.attachments.is_empty() && outcome.rejected == 0 && outcome.skipped == 0 {
        return None;
    }
    let mut text = String::new();
    if !outcome.attachments.is_empty() {
        text.push_str("вложения в очереди: ");
        let mut first = true;
        for attachment in &outcome.attachments {
            if !first {
                text.push_str(", ");
            }
            first = false;
            let (filename, bytes) = attachment
                .prepared
                .as_ref()
                .map_or((attachment.filename.as_str(), 0_u64), |prepared| {
                    (prepared.filename.as_str(), prepared.bytes)
                });
            text.push_str(filename);
            text.push_str(" (");
            text.push_str(&format_size(bytes));
            text.push(')');
        }
        text.push_str("; доставка в Telegram ещё не подтверждена");
    }
    let mut notes = String::new();
    if outcome.rejected > 0 {
        let _written = write!(notes, "отклонено вложений: {}", outcome.rejected);
    }
    if outcome.skipped > 0 {
        if !notes.is_empty() {
            notes.push_str(", ");
        }
        let _written = write!(
            notes,
            "пропущено из-за лимита вложений: {}",
            outcome.skipped
        );
    }
    if !notes.is_empty() {
        if text.is_empty() {
            text.push_str("вложения не добавлены: ");
        } else {
            text.push_str("; ");
        }
        text.push_str(&notes);
    }
    Some(text)
}

/// Returns the sanitized filename and lowercase extension, or refuses unsafe names.
fn sanitize_filename(raw: &str) -> Option<(String, String)> {
    if raw.is_empty() || raw.chars().count() > MAX_FILENAME_CHARS {
        return None;
    }
    if raw.contains('/') || raw.contains('\\') || raw.contains("..") {
        return None;
    }
    if raw.chars().any(is_bidi_or_control) {
        return None;
    }
    let (stem, extension) = raw.rsplit_once('.')?;
    if stem.is_empty() || stem.chars().all(|ch| matches!(ch, '.' | ' ' | '_')) {
        return None;
    }
    let lowered = extension.to_ascii_lowercase();
    if !ALLOWED_EXTENSIONS.contains(&lowered.as_str()) {
        return None;
    }
    Some((raw.to_owned(), lowered))
}

/// Decodes strict standard base64 with padding, rejecting malformed input.
fn decode_base64(encoded: &str) -> Option<Vec<u8>> {
    let bytes = encoded.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let groups = bytes.len().checked_div(4)?;
    let mut decoded = Vec::with_capacity(groups.saturating_mul(3));
    for (index, &[first, second, third, fourth]) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let last = index.saturating_add(1) == groups;
        let v0 = base64_value(first)?;
        let v1 = base64_value(second)?;
        if third == b'=' {
            if !last || fourth != b'=' || (v1 & 0x0f) != 0 {
                return None;
            }
            decoded.push((v0 << 2_u8) | (v1 >> 4_u8));
            continue;
        }
        let v2 = base64_value(third)?;
        if fourth == b'=' {
            if !last || (v2 & 0x03) != 0 {
                return None;
            }
            decoded.push((v0 << 2_u8) | (v1 >> 4_u8));
            decoded.push((v1 << 4_u8) | (v2 >> 2_u8));
            continue;
        }
        let v3 = base64_value(fourth)?;
        decoded.push((v0 << 2_u8) | (v1 >> 4_u8));
        decoded.push((v1 << 4_u8) | (v2 >> 2_u8));
        decoded.push((v2 << 6_u8) | v3);
    }
    Some(decoded)
}

/// Maps one base64 alphabet byte to its six-bit value.
const fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte.saturating_sub(b'A')),
        b'a'..=b'z' => Some(byte.saturating_sub(b'a').saturating_add(26)),
        b'0'..=b'9' => Some(byte.saturating_sub(b'0').saturating_add(52)),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Formats a byte count with Russian units and integer rounding.
fn format_size(bytes: u64) -> String {
    if bytes < KIB {
        return format!("{bytes} Б");
    }
    let (divisor, unit) = if bytes < MIB {
        (KIB, "КБ")
    } else {
        (MIB, "МБ")
    };
    let whole = bytes.checked_div(divisor).unwrap_or(0);
    let remainder = bytes.checked_rem(divisor).unwrap_or(0);
    let rounded = if remainder >= (divisor >> 1_u32) {
        whole.saturating_add(1)
    } else {
        whole
    };
    format!("{rounded} {unit}")
}
