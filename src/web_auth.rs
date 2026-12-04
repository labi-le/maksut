//! Telegram Mini App authorization: `initData` is the only credential.
//!
//! Telegram signs the launch payload with the bot token, so a valid signature
//! proves the payload came from Telegram for this bot. The HTTP surface then
//! admits exactly one user, `cfg.owner_id`; static assets stay public because
//! the page has to load before JavaScript can read `initData`.

use crate::*;
use core::hint::black_box;
use sha2::{Digest as _, Sha256};
use std::collections::HashSet;
use url::form_urlencoded;

/// Every `initData` this bot accepts is far smaller; the cap keeps a hostile
/// header from turning parsing into work.
const MAX_INIT_DATA_BYTES: usize = 8 * 1024;
/// KDF label Telegram uses when deriving the payload signing key.
const WEB_APP_KEY: &[u8] = b"WebAppData";
/// A payload whose `auth_date` lies further ahead is a clock anomaly, not a
/// launch. Telegram's own clock is never this far off.
const FUTURE_SKEW_SECS: u64 = 300;

/// Reasons `verify` refuses a launch payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AuthError {
    /// No payload was supplied.
    Missing,
    /// The payload is structurally invalid.
    Malformed,
    /// The signature does not match the bot token.
    BadSignature,
    /// `auth_date` is outside the accepted freshness window.
    Expired,
    /// The signature is valid but the user is not the owner.
    NotOwner {
        /// Telegram user id read from the payload.
        user_id: u64,
    },
}

/// The single decision endpoint: which owner, or which rejection.
///
/// # Errors
///
/// Returns the rejection reason when the payload is missing, malformed, has a
/// bad signature, is outside the freshness window, or names another user.
pub(crate) fn verify(
    init_data: &str,
    bot_token: &str,
    owner_id: UserId,
    max_age_secs: u64,
) -> Result<u64, AuthError> {
    let raw = init_data.trim();
    if raw.is_empty() {
        return Err(AuthError::Missing);
    }
    if raw.len() > MAX_INIT_DATA_BYTES {
        return Err(AuthError::Malformed);
    }
    let pairs = parse_pairs(raw)?;
    let provided = pairs
        .iter()
        .find(|(key, _)| key == "hash")
        .map(|(_, value)| value.as_str())
        .ok_or(AuthError::Malformed)?;
    let provided_digest = decode_hex(provided).ok_or(AuthError::Malformed)?;

    let mut signed: Vec<&(String, String)> =
        pairs.iter().filter(|(key, _)| key != "hash").collect();
    signed.sort_by(|(left, _), (right, _)| left.cmp(right));
    let mut check = String::new();
    for (index, (key, value)) in signed.iter().enumerate() {
        if index > 0 {
            check.push('\n');
        }
        check.push_str(key);
        check.push('=');
        check.push_str(value);
    }

    let secret = hmac_sha256(WEB_APP_KEY, bot_token.as_bytes());
    let expected = hmac_sha256(&secret, check.as_bytes());
    if !constant_time_eq(&expected, &provided_digest) {
        return Err(AuthError::BadSignature);
    }

    let auth_date = pairs
        .iter()
        .find(|(key, _)| key == "auth_date")
        .map(|(_, value)| value.as_str())
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or(AuthError::Malformed)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    if auth_date > now.saturating_add(FUTURE_SKEW_SECS)
        || now.saturating_sub(auth_date) > max_age_secs
    {
        return Err(AuthError::Expired);
    }

    let user = pairs
        .iter()
        .find(|(key, _)| key == "user")
        .map(|(_, value)| value.as_str())
        .ok_or(AuthError::Malformed)?;
    let user_json = serde_json::from_str::<Value>(user).map_err(|error| {
        tracing::debug!(%error, "initData user payload is not valid JSON");
        AuthError::Malformed
    })?;
    let user_id = user_json
        .get("id")
        .and_then(Value::as_u64)
        .ok_or(AuthError::Malformed)?;
    if user_id != owner_id.0 {
        return Err(AuthError::NotOwner { user_id });
    }
    Ok(user_id)
}

/// `Authorization: tma <initData>`. The scheme is case-insensitive and the
/// payload itself may contain spaces after decoding, so only the first space
/// separates them.
pub(crate) fn init_data_from_authorization(header: Option<&str>) -> Option<&str> {
    let (scheme, data) = header?.split_once(' ')?;
    let trimmed = data.trim();
    (scheme.eq_ignore_ascii_case("tma") && !trimmed.is_empty()).then_some(trimmed)
}

/// Splits `initData` into decoded pairs, rejecting duplicate keys.
///
/// # Errors
///
/// Returns `Malformed` when the same key appears more than once.
fn parse_pairs(raw: &str) -> Result<Vec<(String, String)>, AuthError> {
    let pairs: Vec<(String, String)> = form_urlencoded::parse(raw.as_bytes())
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    let mut seen = HashSet::new();
    for (key, _) in &pairs {
        if !seen.insert(key.as_str()) {
            return Err(AuthError::Malformed);
        }
    }
    Ok(pairs)
}

/// Decodes a 64-character hex SHA-256 digest.
fn decode_hex(raw: &str) -> Option<[u8; 32]> {
    let bytes = raw.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let (pairs, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let mut digest = [0_u8; 32];
    for (slot, pair) in digest.iter_mut().zip(pairs) {
        let &[high, low] = pair;
        *slot = (nibble(high)? << 4_u8) | nibble(low)?;
    }
    Some(digest)
}

/// Maps one ASCII hex digit to its value; other bytes yield `None`.
const fn nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => byte.checked_sub(b'0'),
        b'a'..=b'f' => match byte.checked_sub(b'a') {
            Some(offset) => offset.checked_add(10),
            None => None,
        },
        b'A'..=b'F' => match byte.checked_sub(b'A') {
            Some(offset) => offset.checked_add(10),
            None => None,
        },
        _ => None,
    }
}

/// HMAC-SHA256 built from the already-present `sha2`: one keyed inner hash and
/// one outer hash, with the key block zero-padded to 64 bytes or hashed first.
pub(crate) fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0_u8; 64];
    if key.len() > block.len() {
        let digest = Sha256::digest(key);
        for (slot, byte) in block.iter_mut().zip(digest.iter()) {
            *slot = *byte;
        }
    } else {
        for (slot, byte) in block.iter_mut().zip(key.iter()) {
            *slot = *byte;
        }
    }
    let mut inner = Sha256::new();
    for byte in &block {
        inner.update([byte ^ 0x36]);
    }
    inner.update(message);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    for byte in &block {
        outer.update([byte ^ 0x5c]);
    }
    outer.update(inner_digest);
    outer.finalize().into()
}

/// Compares digests in time independent of where they first differ.
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (left_byte, right_byte) in left.iter().zip(right) {
        diff |= left_byte ^ right_byte;
    }
    black_box(diff) == 0
}
