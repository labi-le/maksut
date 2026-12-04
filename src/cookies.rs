use core::str::from_utf8;
use std::io;

use tokio::task::spawn_blocking;

use crate::prelude::*;
use crate::user_errors::internal_reason;

/// Static text returned for every cookie preparation failure; the cause is
/// logged, never returned, because this string can reach a chat.
const COOKIE_REASON: &str = "Не удалось подготовить cookies";

/// Which jar rows may be sent for one request. `subdomain_hosts` receives
/// `Domain=TRUE` rows; `exact_hosts` receives `Domain=FALSE` rows.
#[derive(Clone, Copy)]
pub(crate) struct CookieScope<'scope> {
    /// Hosts whose `Domain=TRUE` rows apply to the request.
    pub subdomain_hosts: &'scope [&'scope str],
    /// Hosts whose `Domain=FALSE` rows apply to the request.
    pub exact_hosts: &'scope [&'scope str],
    /// Cookie names that must be present for the jar to be usable.
    pub auth_names: &'scope [&'scope str],
}

/// Cookie scope for `TikTok` page requests.
const TIKTOK_SCOPE: CookieScope<'static> = CookieScope {
    subdomain_hosts: &["tiktok.com", "www.tiktok.com"],
    exact_hosts: &["www.tiktok.com"],
    auth_names: &["sessionid", "sessionid_ss"],
};

/// Builds the `TikTok` `Cookie` header from the original bind-mounted jar.
///
/// # Errors
///
/// Returns an error when the jar is unreadable, malformed, oversized, or lacks
/// the auth cookies.
pub(crate) fn tiktok_page_cookies(
    source: Option<&Path>,
    page: &Url,
) -> Result<Option<String>, String> {
    page_cookies(source, page, &TIKTOK_SCOPE)
}

/// Builds the `Cookie` header for `page` from the Netscape jar at `source`.
///
/// # Errors
///
/// Returns an error when the jar is unreadable, malformed, exceeds the
/// configured limits, or lacks a usable auth cookie.
pub(crate) fn page_cookies(
    source: Option<&Path>,
    page: &Url,
    scope: &CookieScope<'_>,
) -> Result<Option<String>, String> {
    let Some(bytes) = read_cookie_jar(source)? else {
        return Ok(None);
    };
    let jar = from_utf8(&bytes)
        .map_err(|cause| internal_reason(cause, "cookie jar is not valid utf-8", COOKIE_REASON))?;
    let mut lines = jar.lines();
    if lines.next().map(|line| line.trim_end_matches('\r')) != Some("# Netscape HTTP Cookie File") {
        return Err(COOKIE_REASON.to_owned());
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|cause| internal_reason(cause, "system clock is before the epoch", COOKIE_REASON))?
        .as_secs();
    let mut header = String::new();
    let mut cookie_count = 0_usize;
    let mut found = false;
    let mut auth_found = false;
    for line in lines {
        let row = line.trim_end_matches('\r');
        if row.is_empty() || (row.starts_with('#') && !row.starts_with("#HttpOnly_")) {
            continue;
        }
        let cookie = match scoped_cookie_row(row, page, scope) {
            Ok(Some(cookie)) => cookie,
            Ok(None) => continue,
            Err(()) => return Err(COOKIE_REASON.to_owned()),
        };
        found = true;
        if cookie.secure && page.scheme() != "https"
            || (cookie.expires != 0 && cookie.expires <= now)
        {
            continue;
        }
        if scope.auth_names.contains(&cookie.name) {
            auth_found = true;
        }
        let separator = if header.is_empty() { 1 } else { 3 };
        let extra = cookie
            .name
            .len()
            .saturating_add(cookie.value.len())
            .saturating_add(separator);
        if header.len().saturating_add(extra) > config().cookies.max_header_bytes {
            return Err(COOKIE_REASON.to_owned());
        }
        if !header.is_empty() {
            header.push_str("; ");
        }
        header.push_str(cookie.name);
        header.push('=');
        header.push_str(cookie.value);
        cookie_count = cookie_count.saturating_add(1);
    }
    if !found || !auth_found {
        return Err(COOKIE_REASON.to_owned());
    }
    tracing::debug!(
        cookies = cookie_count,
        host = page.host_str(),
        "page cookies prepared"
    );
    Ok((!header.is_empty()).then_some(header))
}

/// Reads the jar bytes; `None` means no jar is configured.
///
/// # Errors
///
/// Returns an error when the jar is unreadable or exceeds `cookies.max_jar_bytes`.
fn read_cookie_jar(source: Option<&Path>) -> Result<Option<Vec<u8>>, String> {
    let Some(jar_source) = source else {
        return Ok(None);
    };
    if fs::metadata(jar_source)
        .map_err(|cause| internal_reason(cause, "cookie jar metadata failed", COOKIE_REASON))?
        .len()
        > config().cookies.max_jar_bytes
    {
        return Err(COOKIE_REASON.to_owned());
    }
    let file = fs::File::open(jar_source)
        .map_err(|cause| internal_reason(cause, "cookie jar open failed", COOKIE_REASON))?;
    let mut bytes = Vec::new();
    let _: usize = file
        .take(config().cookies.max_jar_bytes)
        .read_to_end(&mut bytes)
        .map_err(|cause| internal_reason(cause, "cookie jar read failed", COOKIE_REASON))?;
    Ok(Some(bytes))
}

/// A well-formed jar row that belongs to the requested page.
struct ScopedCookieRow<'row> {
    /// Cookie name as stored in the jar.
    name: &'row str,
    /// Cookie value as stored in the jar.
    value: &'row str,
    /// Whether the row is marked `Secure`.
    secure: bool,
    /// Expiry timestamp in seconds; `0` marks a session cookie.
    expires: u64,
}

/// Parses one jar row and returns it when it is in scope and sendable.
///
/// `Ok(None)` covers rows for another host or path and rows whose value cannot
/// travel in a `Cookie` header.
///
/// # Errors
///
/// Returns an error for malformed rows.
fn scoped_cookie_row<'row>(
    row: &'row str,
    page: &Url,
    scope: &CookieScope<'_>,
) -> Result<Option<ScopedCookieRow<'row>>, ()> {
    let mut fields = row.split('\t');
    let (
        Some(domain),
        Some(subdomains),
        Some(path),
        Some(secure),
        Some(expiry),
        Some(name),
        Some(value),
    ) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    )
    else {
        return Err(());
    };
    let bare_domain = domain.strip_prefix("#HttpOnly_").unwrap_or(domain);
    let host_matches = if subdomains == "TRUE" {
        let host_domain = bare_domain.strip_prefix('.').unwrap_or(bare_domain);
        scope
            .subdomain_hosts
            .iter()
            .any(|host| host_domain.eq_ignore_ascii_case(host))
    } else {
        scope
            .exact_hosts
            .iter()
            .any(|host| bare_domain.eq_ignore_ascii_case(host))
    };
    if !host_matches {
        return Ok(None);
    }
    let request_path = page.path();
    let path_matches = request_path.starts_with(path)
        && (path.ends_with('/')
            || request_path.len() == path.len()
            || request_path.as_bytes().get(path.len()) == Some(&b'/'));
    if !path_matches {
        return Ok(None);
    }
    let valid_field = |field: &str| {
        field
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b';' | b',' | b'\\' | b'"'))
    };
    let valid_name = |byte: u8| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte);
    if fields.next().is_some()
        || bare_domain.is_empty()
        || !valid_field(bare_domain)
        || !valid_field(path)
        || !path.starts_with('/')
        || !valid_field(expiry)
        || !name.bytes().all(valid_name)
        || name.is_empty()
        || !matches!(subdomains, "TRUE" | "FALSE")
        || !matches!(secure, "TRUE" | "FALSE")
    {
        return Err(());
    }
    // Browsers store auxiliary cookies such as g_state as JSON. Their value
    // cannot be sent verbatim in a Cookie header, but it must not make the
    // whole jar unusable when the auth cookies are valid.
    if !value
        .bytes()
        .all(|byte| (0x21..=0x7e).contains(&byte) && !matches!(byte, b';' | b',' | b'\\' | b'"'))
    {
        return Ok(None);
    }
    let Ok(expires) = expiry.parse::<u64>() else {
        return Err(());
    };
    Ok(Some(ScopedCookieRow {
        name,
        value,
        secure: secure == "TRUE",
        expires,
    }))
}

/// Validates the source without creating a temporary copy. The preflight uses this
/// to distinguish an unusable jar from a storage failure in the work directory.
///
/// # Errors
///
/// Returns an error when the jar is unreadable, malformed, or contains no rows.
pub(crate) fn validate_cookie_jar(source: &Path) -> Result<(), String> {
    match count_valid_cookie_rows(source) {
        Ok(cookies) => {
            tracing::debug!(cookies, "cookie jar validated");
            Ok(())
        }
        Err(reason) => {
            tracing::warn!(%reason, "cookie jar validation failed");
            Err(reason)
        }
    }
}

/// Counts the jar rows that pass the same checks as `page_cookies`.
///
/// # Errors
///
/// Returns an error when the jar is unreadable, malformed, or contains no rows.
fn count_valid_cookie_rows(source: &Path) -> Result<usize, String> {
    let file = fs::File::open(source)
        .map_err(|cause| internal_reason(cause, "cookie jar open failed", COOKIE_REASON))?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let _: usize = reader
        .read_line(&mut line)
        .map_err(|cause| internal_reason(cause, "cookie jar read failed", COOKIE_REASON))?;
    if line.trim_end_matches(['\r', '\n']) != "# Netscape HTTP Cookie File" {
        return Err(COOKIE_REASON.to_owned());
    }
    let mut cookies = 0_usize;
    loop {
        line.clear();
        if reader
            .read_line(&mut line)
            .map_err(|cause| internal_reason(cause, "cookie jar read failed", COOKIE_REASON))?
            == 0
        {
            break;
        }
        let row = line.trim_end_matches(['\r', '\n']);
        if row.is_empty() || (row.starts_with('#') && !row.starts_with("#HttpOnly_")) {
            continue;
        }
        let mut fields = row.split('\t');
        let (
            Some(host),
            Some(domain),
            Some(path),
            Some(secure),
            Some(expiry),
            Some(name),
            Some(_value),
        ) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        )
        else {
            return Err(COOKIE_REASON.to_owned());
        };
        if fields.next().is_some()
            || host.is_empty()
            || !path.starts_with('/')
            || name.is_empty()
            || !matches!(domain, "TRUE" | "FALSE")
            || !matches!(secure, "TRUE" | "FALSE")
            || expiry.parse::<u64>().is_err()
        {
            return Err(COOKIE_REASON.to_owned());
        }
        cookies = cookies.saturating_add(1);
    }
    if cookies == 0 {
        return Err(COOKIE_REASON.to_owned());
    }
    Ok(cookies)
}

/// Runs jar parsing on the blocking pool so async callers do not stall.
///
/// # Errors
///
/// Returns an error when the jar cannot be prepared or the worker panics.
async fn blocking_cookies<T>(
    task: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String>
where
    T: Send + 'static,
{
    spawn_blocking(task)
        .await
        .unwrap_or_else(|_| Err("Не удалось подготовить cookies".to_owned()))
}

/// Copies the jar into a request-private directory on the blocking pool.
///
/// # Errors
///
/// Returns an error when the jar cannot be validated or copied.
pub(crate) async fn process_cookies_async(
    source: Option<&Path>,
    dir: &Path,
) -> Result<Option<(tempfile::TempDir, PathBuf)>, String> {
    let source_path = source.map(Path::to_path_buf);
    let work_dir = dir.to_path_buf();
    blocking_cookies(move || process_cookies(source_path.as_deref(), &work_dir)).await
}

/// Validates the jar on the blocking pool.
///
/// # Errors
///
/// Returns an error when the jar is unreadable, malformed, or contains no rows.
pub(crate) async fn validate_cookie_jar_async(source: &Path) -> Result<(), String> {
    let source_path = source.to_path_buf();
    blocking_cookies(move || validate_cookie_jar(&source_path)).await
}

/// Builds the `TikTok` `Cookie` header on the blocking pool.
///
/// # Errors
///
/// Returns an error when the jar cannot be read or lacks the auth cookies.
pub(crate) async fn tiktok_page_cookies_async(
    source: Option<&Path>,
    page: &Url,
) -> Result<Option<String>, String> {
    let source_path = source.map(Path::to_path_buf);
    let page_url = page.clone();
    let result =
        blocking_cookies(move || tiktok_page_cookies(source_path.as_deref(), &page_url)).await;
    if let Err(reason) = &result {
        tracing::warn!(reason = %reason, "cookies preparation failed");
    }
    result
}

/// Builds the `Cookie` header for one page on the blocking pool.
///
/// # Errors
///
/// Returns an error when the jar cannot be read or lacks usable cookies.
pub(crate) async fn page_cookies_async(
    source: Option<&Path>,
    page: &Url,
    scope: CookieScope<'static>,
) -> Result<Option<String>, String> {
    let source_path = source.map(Path::to_path_buf);
    let page_url = page.clone();
    let result =
        blocking_cookies(move || page_cookies(source_path.as_deref(), &page_url, &scope)).await;
    if let Err(reason) = &result {
        tracing::warn!(reason = %reason, "cookies preparation failed");
    }
    result
}

/// Copies the jar into a request-private directory for one subprocess.
///
/// # Errors
///
/// Returns an error when the jar cannot be validated or copied.
pub(crate) fn process_cookies(
    source: Option<&Path>,
    dir: &Path,
) -> Result<Option<(tempfile::TempDir, PathBuf)>, String> {
    let Some(jar_source) = source else {
        return Ok(None);
    };
    validate_cookie_jar(jar_source)?;
    let mut file = fs::File::open(jar_source)
        .map_err(|cause| internal_reason(cause, "cookie jar open failed", COOKIE_REASON))?;
    let temp = tempfile::Builder::new()
        .prefix("cookies-")
        .tempdir_in(dir)
        .map_err(|cause| internal_reason(cause, "cookie temp dir failed", COOKIE_REASON))?;
    let path = temp.path().join("cookies.txt");
    let mut copy = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|cause| internal_reason(cause, "cookie copy open failed", COOKIE_REASON))?;
    let _: u64 = io::copy(&mut file, &mut copy)
        .map_err(|cause| internal_reason(cause, "cookie copy failed", COOKIE_REASON))?;
    Ok(Some((temp, path)))
}
