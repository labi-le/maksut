use crate::*;
use core::fmt::{Display, Formatter, Result as FmtResult};
use std::process::Command as StdCommand;

/// Extracts the numeric status id from a twitter or x.com status URL.
pub(crate) fn twitter_status_id(url: &Url) -> Option<&str> {
    if image_source(url) != Some("twitter") {
        return None;
    }
    let path = url.path().strip_suffix('/').unwrap_or_else(|| url.path());
    let mut segments = path.trim_start_matches('/').split('/');
    let (Some(user), Some("status"), Some(id)) =
        (segments.next(), segments.next(), segments.next())
    else {
        return None;
    };
    let valid_index = |index: &str| {
        !index.is_empty()
            && index.bytes().all(|byte| byte.is_ascii_digit())
            && index.bytes().any(|byte| byte != b'0')
    };
    let suffix_valid = match (segments.next(), segments.next(), segments.next()) {
        (None | Some("video"), None, None) => true,
        (Some("photo" | "video"), Some(index), None) => valid_index(index),
        _ => false,
    };
    (suffix_valid
        && !user.is_empty()
        && !id.is_empty()
        && id.bytes().all(|byte| byte.is_ascii_digit()))
    .then_some(id)
}

/// Failure while fetching photos for a twitter status.
#[derive(Debug)]
pub(crate) struct TwitterImagesError {
    /// Whether the stored cookies are stale and need a refresh.
    pub auth: bool,
    /// Underlying provider or I/O message, when available.
    pub detail: Option<String>,
}

impl TwitterImagesError {
    /// Builds an error, marking whether the stored cookies need a refresh.
    pub(crate) const fn new(auth: bool) -> Self {
        Self { auth, detail: None }
    }

    /// Wraps a lower-level failure while keeping the auth flag.
    fn with_detail(auth: bool, error: impl Display) -> Self {
        Self {
            auth,
            detail: Some(error.to_string()),
        }
    }
}

impl Display for TwitterImagesError {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        match &self.detail {
            Some(detail) => f.write_str(detail),
            None => f.write_str("twitter image extraction failed"),
        }
    }
}

/// Downloads the photos of a twitter status through the helper script.
///
/// # Errors
///
/// Returns an error when the URL carries no status id, the cookie jar fails,
/// the helper exits non-zero, its output is not the expected JSON, or the
/// configured timeout elapses.
pub(crate) async fn extract_twitter_images(
    url: &Url,
    cfg: &Settings,
    dir: &Path,
    duration: Duration,
) -> Result<ImageMetadata, TwitterImagesError> {
    let id = twitter_status_id(url).ok_or_else(|| TwitterImagesError::new(false))?;
    let cookie = process_cookies_async(cfg.cookies_file.as_deref(), dir)
        .await
        .map_err(|error| TwitterImagesError::with_detail(false, error))?;
    let mut cmd = Command::new(&cfg.python_bin);
    let _: &mut Command = cmd
        .arg(&cfg.twitter_helper)
        .arg(id)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some((_, path)) = &cookie {
        let _: &mut Command = cmd.arg(path);
    }
    #[cfg(unix)]
    let _: &mut StdCommand = cmd.as_std_mut().process_group(0);
    let child = cmd
        .spawn()
        .map_err(|error| TwitterImagesError::with_detail(false, error))?;
    let mut process = DownloadProcess::new(child)
        .map_err(|error| TwitterImagesError::with_detail(false, error))?;
    let mut stdout = process
        .take_stdout(config().media.max_twitter_json_bytes.saturating_add(1))
        .map_err(|error| TwitterImagesError::with_detail(false, error))?;
    let (bytes, status) = time::timeout(duration, async {
        let mut bytes = Vec::new();
        let _: usize = stdout
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| TwitterImagesError::with_detail(false, error))?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > config().media.max_twitter_json_bytes {
            return Err(TwitterImagesError::new(false));
        }
        let status = process
            .wait()
            .await
            .map_err(|error| TwitterImagesError::with_detail(false, error))?;
        Ok::<_, TwitterImagesError>((bytes, status))
    })
    .await
    .map_err(|error| TwitterImagesError::with_detail(false, error))??;
    if !status.success() {
        return Err(TwitterImagesError::new(status.code() == Some(3)));
    }
    let info: Value = serde_json::from_slice(&bytes)
        .map_err(|error| TwitterImagesError::with_detail(false, error))?;
    let urls = info
        .get("photos")
        .and_then(Value::as_array)
        .ok_or_else(|| TwitterImagesError::new(false))?;
    let has_video = info
        .get("has_video")
        .and_then(Value::as_bool)
        .ok_or_else(|| TwitterImagesError::new(false))?;
    let mut result = ImageMetadata {
        images: Vec::new(),
        has_video,
        skipped: 0,
        limit_skipped: 0,
        alternates: Vec::new(),
        description: info
            .get("description")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned),
    };
    for raw in urls {
        if let Some(image) = raw
            .as_str()
            .and_then(|raw_url| image_cdn_url(raw_url, "twitter"))
        {
            if !result.images.contains(&image) {
                result.images.push(image);
            }
        } else {
            result.skipped = result.skipped.saturating_add(1);
        }
    }
    Ok(result)
}

/// Resolves a file extension from the URL format, the content type, or the path.
pub(crate) fn twitter_image_extension(
    url: &Url,
    content_type: Option<&str>,
) -> Option<&'static str> {
    let url_format = url
        .query_pairs()
        .find(|(key, _)| key == "format")
        .and_then(|(_, format)| image_extension(&format));
    let content_format = content_type.map(|value| image_extension(value.split(';').next()?.trim()));
    match (url_format, content_format) {
        (_, Some(None)) => None,
        (Some(expected), Some(Some(actual))) if expected != actual => None,
        (Some(expected), _) => Some(expected),
        (None, Some(Some(actual))) => Some(actual),
        (None, None) => image_extension(url.path().rsplit('.').next()?),
    }
}
