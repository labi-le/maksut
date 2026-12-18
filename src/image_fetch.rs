use crate::user_errors::internal_reason;
use crate::*;
use core::iter::once;
use reqwest::header::{CONTENT_TYPE, USER_AGENT};
use std::io::{Error as IoError, Result as IoResult};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;
use tokio::fs::remove_file;
use tokio::task::spawn_blocking;

/// A reqwest client pinned to one host's public addresses, with its age.
pub(crate) struct CachedPinnedClient {
    /// Addresses the client was pinned to.
    pub addresses: Vec<SocketAddr>,
    /// Client configured with those pinned addresses.
    pub client: reqwest::Client,
    /// Creation time used by the TTL and eviction rules.
    pub cached_at: Instant,
}

// A shared anycast address cannot identify a host, so the cache is keyed by both.
/// Process-wide pinned-client cache keyed by host and first address.
pub(crate) static PINNED_CLIENTS: LazyLock<Mutex<HashMap<(String, IpAddr), CachedPinnedClient>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

// Pin resolved addresses and disable redirects for both photos and short links.
/// Pinned client for a plain photo or short-link fetch.
///
/// # Errors
///
/// Returns the message describing why the host cannot be pinned or the client
/// cannot be built.
pub(crate) async fn pinned_client(url: &Url) -> Result<reqwest::Client, String> {
    pinned_client_with(url, false).await
}

/// The retry of a failed hop must not redial the address that just ate its
/// connect budget: a DNS answer can list a blackholed address first.
///
/// # Errors
///
/// Returns the message describing why the host cannot be pinned or the client
/// cannot be built.
pub(crate) async fn pinned_client_rotated(url: &Url) -> Result<reqwest::Client, String> {
    pinned_client_with(url, true).await
}

/// Move the first address to the back so a retry tries another one.
pub(crate) const fn rotate_addresses(addresses: &mut [SocketAddr]) {
    if addresses.len() > 1 {
        addresses.rotate_left(1);
    }
}

/// Build (or reuse) a client pinned to the host's public addresses.
///
/// # Errors
///
/// Returns the message describing a missing or unresolvable host, an empty
/// address set, or a client build failure.
async fn pinned_client_with(url: &Url, rotate: bool) -> Result<reqwest::Client, String> {
    let host = url.host_str().ok_or("Отсутствует имя HTTPS-хоста")?;
    let mut addresses: Vec<SocketAddr> = lookup_host((host, 443))
        .await
        .map_err(|error| {
            internal_reason(
                error,
                "dns lookup failed",
                "Не удалось разрешить имя HTTPS-хоста",
            )
        })?
        .filter(|address| permitted_ipv4(address.ip()))
        .collect();
    if rotate {
        rotate_addresses(&mut addresses);
    }
    let Some(first) = addresses.first() else {
        return Err("HTTPS-хост не имеет пригодного IPv4-адреса".into());
    };
    let key = (host.to_owned(), first.ip());
    let ttl = Duration::from_secs(config().image_fetch.pinned_client_ttl_secs);
    let mut cache = PINNED_CLIENTS.lock().ok();
    if let Some(cached) = cache.as_ref().and_then(|entries| entries.get(&key)) {
        // A host-specific DNS override cannot be reused after DNS removes one of
        // its previously pinned addresses.
        if cached.cached_at.elapsed() < ttl && cached.addresses == addresses {
            return Ok(cached.client.clone());
        }
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .https_only(true)
        // TikTok's short-link host answers with one blackholed and one working
        // Akamai address pair; without a bound the dead address holds a connect
        // until the OS timeout and the whole media deadline is gone.
        .connect_timeout(Duration::from_secs(5))
        .resolve_to_addrs(host, &addresses)
        .build()
        .map_err(|error| {
            internal_reason(
                error,
                "pinned client build failed",
                "Не удалось настроить безопасное HTTPS-подключение",
            )
        })?;
    if let Some(entries) = cache.as_mut() {
        entries.retain(|_, entry| entry.cached_at.elapsed() < ttl);
        if entries.len() >= config().image_fetch.max_pinned_clients && !entries.contains_key(&key) {
            let oldest = entries
                .iter()
                .min_by_key(|(_, entry)| entry.cached_at)
                .map(|(entry_key, _)| entry_key.clone());
            if let Some(evicted_key) = oldest {
                drop(entries.remove(&evicted_key));
            }
        }
        drop(entries.insert(
            key,
            CachedPinnedClient {
                addresses,
                client: client.clone(),
                cached_at: Instant::now(),
            },
        ));
    }
    Ok(client)
}

/// Save an image response, enforcing the format, size and storage caps.
///
/// # Errors
///
/// Returns a [`FailureDiagnostic`] for a non-success status, a mismatched
/// format, a size or storage overflow, an empty body, or a write failure.
pub(crate) async fn save_image_response(
    mut response: reqwest::Response,
    dir: &Path,
    name: &str,
    max_bytes: u64,
    total_remaining: u64,
    expected_ext: Option<&str>,
) -> Result<(), FailureDiagnostic> {
    let started = time::Instant::now();
    if !response.status().is_success() {
        return Err(http_failure(response.status()));
    }
    if let Some(expected) = expected_ext {
        check_content_ext(&response, expected)?;
    }
    check_declared_size(response.content_length(), max_bytes, total_remaining)?;
    let (body, size) = read_image_body(&mut response, max_bytes, total_remaining).await?;
    tracing::debug!(
        bytes = size,
        elapsed_ms = elapsed_ms(started),
        "image fetch finished"
    );
    persist_image(dir, name, body).await
}

/// HTTP failure diagnostic for a rejected image response.
const fn http_failure(status: reqwest::StatusCode) -> FailureDiagnostic {
    FailureDiagnostic::new("photo-cdn", user_errors::http_detail(status.as_u16()))
}

/// Reject a response whose declared content type is not `expected`.
///
/// # Errors
///
/// Returns a `photo-cdn` diagnostic when the declared type does not match
/// `expected`.
fn check_content_ext(
    response: &reqwest::Response,
    expected: &str,
) -> Result<(), FailureDiagnostic> {
    let actual = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|header| header.to_str().ok())
        .and_then(content_extension);
    if actual == Some(expected) {
        Ok(())
    } else {
        Err(FailureDiagnostic::new("photo-cdn", "Unsupported format"))
    }
}

/// Map an image content type to its file extension.
fn content_extension(value: &str) -> Option<&'static str> {
    match value
        .split(';')
        .next()?
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

/// Reject a body whose declared length exceeds either cap.
///
/// # Errors
///
/// Returns a size or storage diagnostic when the declared length exceeds
/// either cap.
fn check_declared_size(
    declared: Option<u64>,
    max_bytes: u64,
    total_remaining: u64,
) -> Result<(), FailureDiagnostic> {
    let Some(length) = declared else {
        return Ok(());
    };
    if length > max_bytes {
        tracing::warn!(bytes = length, cap = max_bytes, "image size limit rejected");
        return Err(FailureDiagnostic::new("photo-cdn", "Size limit"));
    }
    if length > total_remaining {
        tracing::warn!(
            bytes = length,
            remaining = total_remaining,
            "image storage limit rejected"
        );
        return Err(FailureDiagnostic::new(
            "photo-cdn",
            "Temporary storage limit",
        ));
    }
    Ok(())
}

/// Read the body while enforcing the per-file and remaining-storage caps.
///
/// # Errors
///
/// Returns the transport, size, storage, or empty-body diagnostic that stops
/// the read.
async fn read_image_body(
    response: &mut reqwest::Response,
    max_bytes: u64,
    total_remaining: u64,
) -> Result<(Vec<u8>, u64), FailureDiagnostic> {
    let mut body = Vec::new();
    let mut size = 0_u64;
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        FailureDiagnostic::new(
            "photo-cdn",
            if error.is_timeout() {
                "Timeout"
            } else {
                "Network error"
            },
        )
    })? {
        size = size.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        if size > max_bytes {
            tracing::warn!(bytes = size, cap = max_bytes, "image size limit rejected");
            return Err(FailureDiagnostic::new("photo-cdn", "Size limit"));
        }
        if size > total_remaining {
            tracing::warn!(
                bytes = size,
                remaining = total_remaining,
                "image storage limit rejected"
            );
            return Err(FailureDiagnostic::new(
                "photo-cdn",
                "Temporary storage limit",
            ));
        }
        body.extend_from_slice(&chunk);
    }
    if size == 0 {
        return Err(FailureDiagnostic::new("photo-cdn", "Empty photo"));
    }
    Ok((body, size))
}

/// Spawn the blocking write and surface a worker panic as a file error.
///
/// # Errors
///
/// Returns a file I/O diagnostic when the worker panics or the write fails.
async fn persist_image(dir: &Path, name: &str, body: Vec<u8>) -> Result<(), FailureDiagnostic> {
    let target = dir.join(name);
    let owned_dir = dir.to_owned();
    spawn_blocking(move || persist_photo(&owned_dir, &target, &body))
        .await
        .unwrap_or_else(|_| Err(FailureDiagnostic::new("photo-cdn", "File I/O error")))
}

/// Write the body to a temporary file and persist it without clobbering.
///
/// # Errors
///
/// Returns a [`FailureDiagnostic`] when the part file cannot be created,
/// written, or persisted.
fn persist_photo(dir: &Path, target: &Path, body: &[u8]) -> Result<(), FailureDiagnostic> {
    let mut temp = tempfile::Builder::new()
        .prefix("photo-")
        .suffix(".part")
        .tempfile_in(dir)
        .map_err(|error| {
            tracing::error!(kind = ?error.kind(), "image part create failed");
            FailureDiagnostic::new("photo-cdn", "File I/O error")
        })?;
    temp.write_all(body).map_err(|error| {
        tracing::error!(kind = ?error.kind(), "image part write failed");
        FailureDiagnostic::new("photo-cdn", "File I/O error")
    })?;
    let _persisted: fs::File = temp.persist_noclobber(target).map_err(|error| {
        tracing::error!(kind = ?error.error.kind(), "image part persist failed");
        FailureDiagnostic::new("photo-cdn", "File I/O error")
    })?;
    Ok(())
}

// The manifest is shared with yt-dlp; only this append's byte delta belongs to the total.
/// Append the photo path to the shared manifest and return the appended bytes.
///
/// # Errors
///
/// Returns the I/O error from stat, open, metadata, or write.
fn append_manifest_entry(photo: &Path, manifest: &Path) -> IoResult<u64> {
    let metadata = fs::metadata(photo)?;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(manifest)?;
    let previous_size = file.metadata()?.len();
    writeln!(file, "{}", photo.display())?;
    Ok(metadata
        .len()
        .saturating_add(file.metadata()?.len().saturating_sub(previous_size)))
}

/// How the saved extension for a candidate is chosen.
#[derive(Clone, Copy)]
enum ExtensionHint {
    /// Extension known from the URL path.
    Known(&'static str),
    /// Extension derived from the response content type.
    FromContentType,
}

/// Download and select up to `max_files` images into `dir`.
///
/// # Errors
///
/// Returns one diagnostic per image that could not be delivered; an empty
/// vector is never returned as an error.
pub(crate) async fn add_images(
    images: &[Url],
    alternates: &[Vec<Url>],
    cfg: &Settings,
    dir: &Path,
    max_files: usize,
    selection: &mut Selection,
    deadline: time::Instant,
) -> Result<(), Vec<FailureDiagnostic>> {
    let manifest = dir.join("completed-paths.txt");
    let mut failures = Vec::new();
    let mut used = disk_usage_async(dir).await;
    for (index, first) in images.iter().enumerate() {
        if selection.files.len() == max_files {
            skip_overflow(images.len(), index, selection);
            break;
        }
        let mut delivered = false;
        let mut failure = None;
        let mut size_rejected = false;
        for url in once(first).chain(alternates.get(index).into_iter().flatten()) {
            let Some(remaining) = image_remaining(cfg, &used) else {
                failure = Some(FailureDiagnostic::new("photo-cdn", "File I/O error"));
                break;
            };
            if remaining == 0 {
                failure = Some(FailureDiagnostic::new(
                    "photo-cdn",
                    "Temporary storage limit",
                ));
                break;
            }
            let path_ext = url.path().rsplit('.').next().unwrap_or("");
            let ext_hint = if url.host_str() == Some("pbs.twimg.com") {
                ExtensionHint::FromContentType
            } else {
                let Some(ext) = image_extension(path_ext) else {
                    let _: &mut FailureDiagnostic = failure.get_or_insert_with(|| {
                        FailureDiagnostic::new("photo-cdn", "Unsupported format")
                    });
                    continue;
                };
                ExtensionHint::Known(ext)
            };
            let attempt_deadline = if alternates.get(index).is_some_and(|urls| !urls.is_empty()) {
                let bounded = time::Instant::now()
                    .checked_add(Duration::from_secs(8))
                    .unwrap_or(deadline);
                deadline.min(bounded)
            } else {
                deadline
            };
            let outcome =
                fetch_image_candidate(url, index, ext_hint, dir, cfg, remaining, attempt_deadline)
                    .await;
            match outcome {
                Ok((ext, name)) => {
                    let path = dir.join(name);
                    let Some(added) = record_manifest(&path, &manifest).await else {
                        let _cleanup: IoResult<()> = remove_file(&path).await;
                        failure = Some(FailureDiagnostic::new("photo-cdn", "File I/O error"));
                        break;
                    };
                    if let Ok(used_total) = &mut used {
                        *used_total = used_total.saturating_add(added);
                    }
                    selection.files.push(MediaFile {
                        path,
                        kind: if ext == "webp" {
                            MediaKind::Document
                        } else {
                            MediaKind::Photo
                        },
                    });
                    delivered = true;
                    break;
                }
                Err(diagnostic) => {
                    size_rejected |= diagnostic.detail == "Size limit";
                    failure = Some(diagnostic);
                }
            }
        }
        if !delivered {
            record_failed_image(selection, &mut failures, size_rejected, failure);
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures)
    }
}

/// Account for images dropped once the file cap is full.
const fn skip_overflow(images_len: usize, index: usize, selection: &mut Selection) {
    let overflow = images_len.saturating_sub(index);
    selection.skipped = selection.skipped.saturating_add(overflow);
    selection.limit_skipped = selection.limit_skipped.saturating_add(overflow);
}

/// Record one image that no candidate delivered.
fn record_failed_image(
    selection: &mut Selection,
    failures: &mut Vec<FailureDiagnostic>,
    size_rejected: bool,
    failure: Option<FailureDiagnostic>,
) {
    selection.skipped = selection.skipped.saturating_add(1);
    if size_rejected {
        selection.size_skipped = selection.size_skipped.saturating_add(1);
    }
    if let Some(diagnostic) = failure {
        trace_event(failures, diagnostic);
    }
}

/// Remaining storage budget for one image given current usage.
fn image_remaining(cfg: &Settings, used: &IoResult<u64>) -> Option<u64> {
    let used_bytes = used.as_ref().ok()?;
    Some(
        cfg.max_media_bytes
            .saturating_mul(u64::try_from(config().media.max_files).unwrap_or(u64::MAX))
            .saturating_sub(*used_bytes),
    )
}

/// Fetch one candidate with the optional per-attempt window applied.
///
/// # Errors
///
/// Returns the timeout or request diagnostic from the bounded attempt.
async fn fetch_image_candidate(
    url: &Url,
    index: usize,
    ext_hint: ExtensionHint,
    dir: &Path,
    cfg: &Settings,
    remaining: u64,
    attempt_deadline: time::Instant,
) -> Result<(String, String), FailureDiagnostic> {
    time::timeout_at(
        attempt_deadline,
        fetch_image(url, index, ext_hint, dir, cfg, remaining),
    )
    .await
    .unwrap_or_else(|_| Err(FailureDiagnostic::new("photo-cdn", "Timeout")))
}

/// Request one image URL and save a validated copy.
///
/// # Errors
///
/// Returns the diagnostic from pinning, the request, or saving the download.
async fn fetch_image(
    url: &Url,
    index: usize,
    ext_hint: ExtensionHint,
    dir: &Path,
    cfg: &Settings,
    remaining: u64,
) -> Result<(String, String), FailureDiagnostic> {
    let client = pinned_client(url).await.map_err(|error| {
        tracing::warn!(error = %error, "image client pin failed");
        FailureDiagnostic::new("photo-cdn", "Network error")
    })?;
    let mut request = client.get(url.clone());
    if url.host_str().is_some_and(|host| {
        host.ends_with(".tiktokcdn.com")
            || host.ends_with(".tiktokcdn-us.com")
            || host.ends_with(".tiktokcdn-eu.com")
    }) {
        request = request.header(USER_AGENT, TIKTOK_USER_AGENT);
    }
    let response = request.send().await.map_err(|error| {
        FailureDiagnostic::new(
            "photo-cdn",
            if error.is_timeout() {
                "Timeout"
            } else {
                "Network error"
            },
        )
    })?;
    if !response.status().is_success() {
        tracing::warn!(
            host = url.host_str(),
            status = response.status().as_u16(),
            "image fetch rejected"
        );
        return Err(http_failure(response.status()));
    }
    let mime = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|header| header.to_str().ok())
        .unwrap_or("");
    tracing::debug!(
        host = url.host_str(),
        mime = content_kind(mime),
        cap = cfg.max_media_bytes,
        "image fetch start"
    );
    let (expected_ext, ext) = match ext_hint {
        ExtensionHint::FromContentType => (
            None,
            twitter_image_extension(
                url,
                response
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|header| header.to_str().ok()),
            )
            .ok_or_else(|| FailureDiagnostic::new("photo-cdn", "Unsupported format"))?,
        ),
        ExtensionHint::Known(ext) => (Some(ext), ext),
    };
    let name = format!("photo-{index:02}.{ext}");
    save_image_response(
        response,
        dir,
        &name,
        cfg.max_media_bytes,
        remaining,
        expected_ext,
    )
    .await?;
    Ok((ext.to_owned(), name))
}

/// Append the delivered photo to the shared manifest, returning the byte delta.
async fn record_manifest(path: &Path, manifest: &Path) -> Option<u64> {
    let photo = path.to_owned();
    let manifest_path = manifest.to_owned();
    spawn_blocking(move || append_manifest_entry(&photo, &manifest_path))
        .await
        .unwrap_or_else(|_| Err(IoError::other("manifest task failed")))
        .ok()
}
