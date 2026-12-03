use crate::*;
use core::iter::once;
use reqwest::header::{CONTENT_TYPE, USER_AGENT};
use std::io::{Error as IoError, Result as IoResult};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;
use tokio::fs::remove_file;
use tokio::task::spawn_blocking;

pub(crate) struct CachedPinnedClient {
    pub(crate) addresses: Vec<SocketAddr>,
    pub(crate) client: reqwest::Client,
    pub(crate) cached_at: Instant,
}

// A shared anycast address cannot identify a host, so the cache is keyed by both.
pub(crate) static PINNED_CLIENTS: LazyLock<Mutex<HashMap<(String, IpAddr), CachedPinnedClient>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

// Pin resolved addresses and disable redirects for both photos and short links.
pub(crate) async fn pinned_client(url: &Url) -> Result<reqwest::Client, String> {
    pinned_client_with(url, false).await
}

/// The retry of a failed hop must not redial the address that just ate its
/// connect budget: a DNS answer can list a blackholed address first.
pub(crate) async fn pinned_client_rotated(url: &Url) -> Result<reqwest::Client, String> {
    pinned_client_with(url, true).await
}

pub(crate) fn rotate_addresses(addresses: &mut [SocketAddr]) {
    if addresses.len() > 1 {
        addresses.rotate_left(1);
    }
}

async fn pinned_client_with(url: &Url, rotate: bool) -> Result<reqwest::Client, String> {
    let host = url.host_str().ok_or("Отсутствует имя HTTPS-хоста")?;
    let mut addresses: Vec<SocketAddr> = lookup_host((host, 443))
        .await
        .map_err(|error| format!("Не удалось разрешить имя HTTPS-хоста: {error}"))?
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
        .map_err(|error| format!("Не удалось настроить безопасное HTTPS-подключение: {error}"))?;
    if let Some(entries) = cache.as_mut() {
        entries.retain(|_, entry| entry.cached_at.elapsed() < ttl);
        if entries.len() >= config().image_fetch.max_pinned_clients && !entries.contains_key(&key) {
            let oldest = entries
                .iter()
                .min_by_key(|(_, entry)| entry.cached_at)
                .map(|(entry_key, _)| entry_key.clone());
            if let Some(evicted_key) = oldest {
                entries.remove(&evicted_key);
            }
        }
        entries.insert(
            key,
            CachedPinnedClient {
                addresses,
                client: client.clone(),
                cached_at: Instant::now(),
            },
        );
    }
    Ok(client)
}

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
        return Err(FailureDiagnostic::new(
            "photo-cdn",
            user_errors::http_detail(response.status().as_u16()),
        ));
    }
    if let Some(expected) = expected_ext {
        let actual = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|header| header.to_str().ok())
            .and_then(|value| {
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
            });
        if actual != Some(expected) {
            return Err(FailureDiagnostic::new("photo-cdn", "Unsupported format"));
        }
    }
    if let Some(size) = response.content_length().filter(|size| *size > max_bytes) {
        tracing::warn!(bytes = size, cap = max_bytes, "image size limit rejected");
        return Err(FailureDiagnostic::new("photo-cdn", "Size limit"));
    }
    if let Some(size) = response
        .content_length()
        .filter(|size| *size > total_remaining)
    {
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
    tracing::debug!(
        bytes = size,
        elapsed_ms = elapsed_ms(started),
        "image fetch finished"
    );
    let target = dir.join(name);
    let owned_dir = dir.to_owned();
    spawn_blocking(move || persist_photo(&owned_dir, &target, &body))
        .await
        .unwrap_or_else(|_| Err(FailureDiagnostic::new("photo-cdn", "File I/O error")))
}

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
    temp.persist_noclobber(target).map_err(|error| {
        tracing::error!(kind = ?error.error.kind(), "image part persist failed");
        FailureDiagnostic::new("photo-cdn", "File I/O error")
    })?;
    Ok(())
}

// The manifest is shared with yt-dlp; only this append's byte delta belongs to the total.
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

#[derive(Clone, Copy)]
enum ExtensionHint {
    Known(&'static str),
    FromContentType,
}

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
            let overflow = images.len() - index;
            selection.skipped += overflow;
            selection.limit_skipped += overflow;
            break;
        }
        let mut delivered = false;
        let mut failure = None;
        let mut size_rejected = false;
        for url in once(first).chain(alternates.get(index).into_iter().flatten()) {
            let path_ext = url.path().rsplit('.').next().unwrap_or("");
            let ext_hint = if url.host_str() == Some("pbs.twimg.com") {
                ExtensionHint::FromContentType
            } else {
                let Some(ext) = image_extension(path_ext) else {
                    failure
                        .get_or_insert(FailureDiagnostic::new("photo-cdn", "Unsupported format"));
                    continue;
                };
                ExtensionHint::Known(ext)
            };
            let remaining = match &used {
                Ok(used_bytes) => cfg
                    .max_media_bytes
                    .saturating_mul(u64::try_from(config().media.max_files).unwrap_or(u64::MAX))
                    .saturating_sub(*used_bytes),
                Err(_) => {
                    failure = Some(FailureDiagnostic::new("photo-cdn", "File I/O error"));
                    break;
                }
            };
            if remaining == 0 {
                failure = Some(FailureDiagnostic::new(
                    "photo-cdn",
                    "Temporary storage limit",
                ));
                break;
            }
            let attempt_deadline = if alternates.get(index).is_some_and(|urls| !urls.is_empty()) {
                deadline.min(time::Instant::now() + Duration::from_secs(8))
            } else {
                deadline
            };
            let outcome = time::timeout_at(attempt_deadline, async {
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
                    return Err(FailureDiagnostic::new(
                        "photo-cdn",
                        user_errors::http_detail(response.status().as_u16()),
                    ));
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
                Ok::<_, FailureDiagnostic>((ext, name))
            })
            .await;
            match outcome {
                Ok(Ok((ext, name))) => {
                    let path = dir.join(name);
                    let photo = path.clone();
                    let manifest_path = manifest.clone();
                    let appended =
                        spawn_blocking(move || append_manifest_entry(&photo, &manifest_path))
                            .await
                            .unwrap_or_else(|_| Err(IoError::other("manifest task failed")));
                    let added = match appended {
                        Ok(added) => added,
                        Err(_) => {
                            let _: IoResult<()> = remove_file(&path).await;
                            failure = Some(FailureDiagnostic::new("photo-cdn", "File I/O error"));
                            break;
                        }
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
                Ok(Err(diagnostic)) => {
                    size_rejected |= diagnostic.detail == "Size limit";
                    failure = Some(diagnostic);
                }
                Err(_) => {
                    failure = Some(FailureDiagnostic::new("photo-cdn", "Timeout"));
                }
            }
        }
        if !delivered {
            selection.skipped += 1;
            if size_rejected {
                selection.size_skipped += 1;
            }
            if let Some(diagnostic) = failure {
                trace_event(&mut failures, diagnostic);
            }
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures)
    }
}
