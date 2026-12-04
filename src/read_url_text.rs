use crate::memory::ChatMessage;
use crate::read_url::prompt_urls;

/// Decodes a response body using its declared charset or a detected one.
pub(crate) fn decode_body(body: &[u8], content_type: &str) -> String {
    let header_encoding = content_type.split(';').skip(1).find_map(|part| {
        let (key, value) = part.split_once('=')?;
        if !key.trim().eq_ignore_ascii_case("charset") {
            return None;
        }
        let label = value.trim().trim_matches(['"', '\'']);
        encoding_rs::Encoding::for_label(label.as_bytes())
    });
    let encoding = header_encoding.unwrap_or_else(|| {
        let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
        let _used: bool = detector.feed(body, true);
        detector.guess(None, chardetng::Utf8Detection::Allow)
    });
    tracing::debug!(
        bytes = body.len(),
        encoding = encoding.name(),
        "body decoded"
    );
    encoding.decode(body).0.into_owned()
}

/// Collapses whitespace inside each line and trims repeated blank lines.
pub(crate) fn normalize_text(raw: &str) -> String {
    let mut lines = Vec::new();
    for line in raw.lines() {
        let normalized_line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !normalized_line.is_empty() || lines.last().is_some_and(|prev: &String| !prev.is_empty())
        {
            lines.push(normalized_line);
        }
    }
    lines.join("\n").trim().to_owned()
}

/// Cuts `text` to `max` characters and reports whether it was cut.
pub(crate) fn truncate_chars(text: &str, max: usize) -> (String, bool) {
    if max == 0 {
        return (String::new(), !text.is_empty());
    }
    match text.char_indices().nth(max) {
        Some((index, _)) => (text.get(..index).unwrap_or_default().to_owned(), true),
        None => (text.to_owned(), false),
    }
}

/// URLs from this turn and the URLs that should be fetched for it.
pub(crate) fn collect_turn_urls(
    prompt: &str,
    reply_context: Option<&str>,
    recent: &[ChatMessage],
    remembered: &[url::Url],
) -> (Vec<url::Url>, Vec<url::Url>) {
    let mut fresh = prompt_urls(prompt);
    for source in reply_context.into_iter().chain(
        recent
            .iter()
            .rev()
            .take(10)
            .map(|message| message.text.as_str()),
    ) {
        for url in prompt_urls(source) {
            if !fresh.contains(&url) {
                fresh.push(url);
            }
        }
    }
    let mut targets = fresh.clone();
    for url in remembered.iter().rev() {
        if !targets.contains(url) {
            targets.push(url.clone());
        }
    }
    (fresh, targets)
}
