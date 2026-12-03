use core::fmt::Write as _;

use crate::prelude::*;
use crate::read_url::{ReadPage, html_is_too_complex, prompt_urls, truncate_chars, validate_url};
use crate::read_url_telegram::rewrite_telegram_url;
use crate::search::clean_text;

/// Line selection parsed from a `read_url` target suffix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UrlSelector {
    /// No selector; render the whole page.
    None,
    /// Return the body without line numbers or header.
    Raw,
    /// Lines `start..=end` (1-based), with an optional open end.
    Range {
        /// First selected line, 1-based.
        start: usize,
        /// Last selected line, inclusive; `None` means through the end.
        end: Option<usize>,
        /// Emit the slice without numbering.
        raw: bool,
    },
    /// The last `count` lines.
    Tail {
        /// Number of trailing lines to keep.
        count: usize,
        /// Emit the slice without numbering.
        raw: bool,
    },
}

/// Splits a `read_url` target into the base URL and its optional line selector.
pub(crate) fn split_url_selector(raw: &str) -> (&str, UrlSelector) {
    let trimmed = raw.trim();
    if let Some(base) = trimmed.strip_suffix(":raw") {
        if let Some((inner, sel)) = parse_line_suffix(base, true) {
            return (inner, sel);
        }
        if base.contains("://") && !base.ends_with("://") {
            return (base, UrlSelector::Raw);
        }
    }
    if let Some((base, sel)) = parse_line_suffix(trimmed, false) {
        return (base, sel);
    }
    (trimmed, UrlSelector::None)
}

/// Parses the `:raw`, `:L<n>`, `:a+b`, `:a..b` and `:a-b` line suffixes.
fn parse_line_suffix(raw: &str, mut is_raw: bool) -> Option<(&str, UrlSelector)> {
    let mut base = raw;
    if let Some(stripped) = base.strip_suffix(":raw") {
        is_raw = true;
        base = stripped;
    }
    let (candidate_base, suffix) = base.rsplit_once(':')?;
    if !candidate_base.contains("://") || candidate_base.ends_with("://") {
        return None;
    }
    let after_scheme = candidate_base
        .split_once("://")
        .map_or("", |(_, rest)| rest);
    // Do not mistake `http://example.com:80` for a line selector unless there is a path `/`.
    if !after_scheme.contains('/') && suffix.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let line_suffix = suffix.strip_prefix('L').unwrap_or(suffix);
    if let Some(tail_str) = line_suffix.strip_prefix('-') {
        let count = tail_str.parse::<usize>().ok().filter(|&n| n >= 1)?;
        return Some((candidate_base, UrlSelector::Tail { count, raw: is_raw }));
    }
    if let Some((start_s, count_s)) = line_suffix.split_once('+') {
        let start = start_s.parse::<usize>().ok().filter(|&n| n >= 1)?;
        let count = count_s.parse::<usize>().ok().filter(|&n| n >= 1)?;
        let end = Some(start.saturating_add(count).saturating_sub(1));
        return Some((
            candidate_base,
            UrlSelector::Range {
                start,
                end,
                raw: is_raw,
            },
        ));
    }
    if let Some((start_s, end_s)) = line_suffix
        .split_once("..")
        .or_else(|| line_suffix.split_once('-'))
    {
        let start = start_s.parse::<usize>().ok().filter(|&n| n >= 1)?;
        let end = (!end_s.is_empty())
            .then(|| end_s.parse::<usize>().ok().filter(|&last| last >= start))
            .flatten();
        if !end_s.is_empty() && end.is_none() {
            return None;
        }
        return Some((
            candidate_base,
            UrlSelector::Range {
                start,
                end,
                raw: is_raw,
            },
        ));
    }
    let start = line_suffix.parse::<usize>().ok().filter(|&n| n >= 1)?;
    Some((
        candidate_base,
        UrlSelector::Range {
            start,
            end: is_raw.then_some(start),
            raw: is_raw,
        },
    ))
}

/// Applies a parsed line selector to an already rendered page.
pub(crate) fn apply_url_selector(page: ReadPage, selector: &UrlSelector) -> ReadPage {
    if matches!(selector, UrlSelector::None) {
        return page;
    }
    let (header, body) = page
        .text
        .split_once("\n\n---\n\n")
        .map_or((None, page.text.as_str()), |(heading, rest)| {
            (Some(heading), rest)
        });
    let lines: Vec<&str> = body.lines().collect();
    let total = lines.len().max(1);
    let (start_idx, end_idx, raw) = match *selector {
        UrlSelector::None => return page,
        UrlSelector::Raw => {
            return ReadPage {
                text: body.to_owned(),
                links: page.links,
            };
        }
        UrlSelector::Tail { count, raw } => {
            let start = total.saturating_sub(count);
            (start, total, raw)
        }
        UrlSelector::Range { start, end, raw } => {
            let first = start.saturating_sub(1).min(total);
            let last = end.unwrap_or(total).min(total).max(first);
            (first, last, raw)
        }
    };
    let slice = lines.get(start_idx..end_idx).unwrap_or(&[]);
    if raw {
        return ReadPage {
            text: slice.join("\n"),
            links: page.links,
        };
    }
    let mut numbered = String::new();
    if let Some(section_header) = header {
        numbered.push_str(section_header);
        let first_line = start_idx.saturating_add(1);
        _ = writeln!(
            numbered,
            "\nShowing lines {first_line}-{end_idx} of {total}\n\n---\n"
        );
    }
    for (offset, line) in slice.iter().enumerate() {
        let number = start_idx.saturating_add(offset).saturating_add(1);
        _ = writeln!(numbered, "{number}: {line}");
    }
    ReadPage {
        text: numbered.trim_end().to_owned(),
        links: page.links,
    }
}

/// Rewrites recognized site URLs to their public raw/JSON/web preview endpoints.
///
/// Handles GitHub blob/issue, Reddit post/subreddit, Wikipedia article,
/// `crates.io` crate, `PyPI` package, Hacker News item and public Telegram
/// channel/post targets.
pub(crate) fn rewrite_special_target(url: &Url) -> Option<(Url, &'static str)> {
    let host = url.host_str()?.to_ascii_lowercase();
    let path = url.path();
    if host == "github.com" || host == "www.github.com" {
        let segments: Vec<&str> = path
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect();
        if let [owner, repo, "blob", branch, rest @ ..] = segments.as_slice()
            && !rest.is_empty()
        {
            let raw = format!(
                "https://raw.githubusercontent.com/{owner}/{repo}/{branch}/{}",
                rest.join("/")
            );
            if let Ok(parsed) = Url::parse(&raw) {
                return Some((parsed, "github-raw"));
            }
        }
        if let [owner, repo, "issues" | "pull", number] = segments.as_slice()
            && number.chars().all(|ch| ch.is_ascii_digit())
        {
            let api = format!("https://api.github.com/repos/{owner}/{repo}/issues/{number}");
            if let Ok(parsed) = Url::parse(&api) {
                return Some((parsed, "github-issue"));
            }
        }
    }
    if matches!(
        host.as_str(),
        "reddit.com" | "www.reddit.com" | "old.reddit.com"
    ) && !path
        .rsplit_once('.')
        .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("json"))
        && path.len() > 1
    {
        let mut json_url = url.clone();
        json_url.set_path(&format!("{}.json", path.trim_end_matches('/')));
        return Some((json_url, "reddit"));
    }
    if let Some(lang) = host.strip_suffix(".wikipedia.org") {
        let lang_clean = lang.strip_suffix(".m").unwrap_or(lang);
        if !lang_clean.is_empty()
            && lang_clean
                .chars()
                .all(|ch| ch.is_ascii_alphabetic() || ch == '-')
            && let Some(title) = path.strip_prefix("/wiki/")
            && !title.is_empty()
            && !title.contains(':')
        {
            let api =
                format!("https://{lang_clean}.wikipedia.org/api/rest_v1/page/summary/{title}");
            if let Ok(parsed) = Url::parse(&api) {
                return Some((parsed, "wikipedia"));
            }
        }
    }
    if (host == "crates.io" || host == "www.crates.io")
        && let Some(rest) = path.strip_prefix("/crates/")
    {
        let name = rest.split('/').next().unwrap_or("").trim();
        if !name.is_empty() {
            let api = format!("https://crates.io/api/v1/crates/{name}");
            if let Ok(parsed) = Url::parse(&api) {
                return Some((parsed, "crates.io"));
            }
        }
    }
    if (host == "pypi.org" || host == "www.pypi.org")
        && let Some(rest) = path.strip_prefix("/project/")
    {
        let name = rest.split('/').next().unwrap_or("").trim();
        if !name.is_empty() {
            let api = format!("https://pypi.org/pypi/{name}/json");
            if let Ok(parsed) = Url::parse(&api) {
                return Some((parsed, "pypi"));
            }
        }
    }
    if host == "news.ycombinator.com"
        && path == "/item"
        && let Some(id) = url
            .query_pairs()
            .find(|(key, _)| key == "id")
            .map(|(_, value)| value.into_owned())
            .filter(|value| value.chars().all(|ch| ch.is_ascii_digit()))
    {
        let api = format!("https://hacker-news.firebaseio.com/v0/item/{id}.json");
        if let Ok(parsed) = Url::parse(&api) {
            return Some((parsed, "hackernews"));
        }
    }
    if matches!(
        host.as_str(),
        "t.me" | "www.t.me" | "telegram.me" | "www.telegram.me"
    ) && let Some(rewritten) = rewrite_telegram_url(url, path)
    {
        return Some((rewritten, "telegram"));
    }
    None
}

/// Reads a string field from `value`, falling back to `default`.
fn str_field<'value>(value: &'value Value, key: &str, default: &'value str) -> &'value str {
    value.get(key).and_then(Value::as_str).unwrap_or(default)
}

/// Renders a provider-specific JSON payload as markdown with an optional title.
pub(crate) fn format_special_json(method: &str, value: &Value) -> Option<(Option<String>, String)> {
    tracing::debug!(method, "special json extraction");
    match method {
        "github-issue" => {
            let title = value.get("title")?.as_str()?.to_owned();
            let state = str_field(value, "state", "open");
            let user = value
                .pointer("/user/login")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let body = str_field(value, "body", "");
            Some((
                Some(title.clone()),
                format!("# {title}\nState: {state} · Author: {user}\n\n{body}"),
            ))
        }
        "wikipedia" => {
            let title = value.get("title")?.as_str()?.to_owned();
            let desc = str_field(value, "description", "");
            let extract = value.get("extract")?.as_str()?;
            let body = if desc.is_empty() {
                format!("# {title}\n\n{extract}")
            } else {
                format!("# {title}\n*{desc}*\n\n{extract}")
            };
            Some((Some(title), body))
        }
        "reddit" => format_reddit_json(value),
        "crates.io" => {
            let krate = value.get("crate")?;
            let name = krate.get("name")?.as_str()?;
            let version = krate
                .get("max_stable_version")
                .or_else(|| krate.get("newest_version"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let desc = str_field(krate, "description", "");
            let repo = str_field(krate, "repository", "");
            let docs = str_field(krate, "documentation", "");
            Some((
                Some(format!("{name} {version}")),
                format!("# {name} ({version})\n\n{desc}\n\nRepository: {repo}\nDocs: {docs}"),
            ))
        }
        "pypi" => {
            let info = value.get("info")?;
            let name = info.get("name")?.as_str()?;
            let version = str_field(info, "version", "");
            let summary = str_field(info, "summary", "");
            let desc = truncate_chars(str_field(info, "description", ""), 6000).0;
            Some((
                Some(format!("{name} {version}")),
                format!("# {name} ({version})\n{summary}\n\n{desc}"),
            ))
        }
        "hackernews" => {
            let title = str_field(value, "title", "HN Item").to_owned();
            let by = str_field(value, "by", "");
            let score = value.get("score").and_then(Value::as_i64).unwrap_or(0);
            let target = str_field(value, "url", "");
            let text = str_field(value, "text", "");
            Some((
                Some(title.clone()),
                format!("# {title}\nBy {by} · {score} points\nURL: {target}\n\n{text}"),
            ))
        }
        _ => None,
    }
}

/// Renders a Reddit JSON listing (post or subreddit) as markdown.
fn format_reddit_json(value: &Value) -> Option<(Option<String>, String)> {
    if let Some(listing) = value.as_array() {
        let post = listing.first()?.pointer("/data/children/0/data")?;
        let title = post.get("title")?.as_str()?.to_owned();
        let sub = post.get("subreddit").and_then(Value::as_str).unwrap_or("");
        let author = post.get("author").and_then(Value::as_str).unwrap_or("");
        let score = post.get("score").and_then(Value::as_i64).unwrap_or(0);
        let selftext = post.get("selftext").and_then(Value::as_str).unwrap_or("");
        let link_url = post.get("url").and_then(Value::as_str).unwrap_or("");
        let mut out = format!("# {title}\nr/{sub} · u/{author} · {score} points\n");
        if selftext.is_empty() {
            if !link_url.is_empty() {
                _ = writeln!(out, "\nLink: {link_url}");
            }
        } else {
            _ = writeln!(out, "\n{selftext}");
        }
        if let Some(comments) = listing
            .get(1)
            .and_then(|child| child.pointer("/data/children"))
            .and_then(Value::as_array)
        {
            out.push_str("\n## Top Comments\n");
            for item in comments.iter().take(8) {
                let data = item.get("data")?;
                let Some(body) = data.get("body").and_then(Value::as_str) else {
                    continue;
                };
                let comment_author = data.get("author").and_then(Value::as_str).unwrap_or("");
                _ = writeln!(
                    out,
                    "\n- u/{comment_author}: {}",
                    truncate_chars(body, 400).0
                );
            }
        }
        return Some((Some(title), out));
    }
    let children = value.pointer("/data/children")?.as_array()?;
    let mut out = String::from("# Reddit\n\n");
    for item in children.iter().take(15) {
        let Some(data) = item.get("data") else {
            continue;
        };
        let Some(title) = data.get("title").and_then(Value::as_str) else {
            continue;
        };
        let score = data.get("score").and_then(Value::as_i64).unwrap_or(0);
        let permalink = data.get("permalink").and_then(Value::as_str).unwrap_or("");
        _ = writeln!(
            out,
            "- {title} ({score} pts) https://www.reddit.com{permalink}"
        );
    }
    Some((Some("Reddit".into()), out))
}

/// Parses RSS (`<channel><item>`) or Atom (`<feed><entry>`) XML into clean
/// markdown and extracts item links for follow-up `read_url` navigation.
pub(crate) fn render_feed_xml(
    xml: &str,
    base: &Url,
    labeled_links: &mut Vec<(String, Url)>,
) -> Option<(Option<String>, String)> {
    let trimmed = xml.trim_start();
    if (!trimmed.contains("<rss") && !trimmed.contains("<feed") && !trimmed.contains("<channel"))
        || html_is_too_complex(xml)
    {
        return None;
    }
    let doc = dom_query::Document::from(xml);
    let channel = doc.select_single("channel");
    if channel.exists() {
        let feed_title = clean_xml_field(&channel.select_single("title").text());
        let label = if feed_title.is_empty() {
            "RSS Feed"
        } else {
            &feed_title
        };
        let mut md = format!("# {label}\n\n");
        for item in doc.select("item").iter().take(15) {
            let item_title = clean_xml_field(&item.select_single("title").text());
            let pub_date = clean_xml_field(&item.select_single("pubDate, dc\\:date").text());
            let desc =
                clean_xml_field(&item.select_single("description, content\\:encoded").text());
            let item_html = item.html().to_string();
            let link = extract_xml_tag_text(&item_html, "link")
                .or_else(|| extract_xml_tag_text(&item_html, "guid"))
                .unwrap_or_default();
            append_feed_entry(
                &mut md,
                base,
                labeled_links,
                &item_title,
                &pub_date,
                &desc,
                &link,
            );
        }
        for url in prompt_urls(xml) {
            if validate_url(&url).is_ok()
                && !labeled_links.iter().any(|(_, link)| link == &url)
                && labeled_links.len() < 32
            {
                labeled_links.push((String::new(), url));
            }
        }
        return Some(((!feed_title.is_empty()).then_some(feed_title), md));
    }
    let feed = doc.select_single("feed");
    if feed.exists() {
        let feed_title = clean_xml_field(&feed.select_single("title").text());
        let label = if feed_title.is_empty() {
            "Atom Feed"
        } else {
            &feed_title
        };
        let mut md = format!("# {label}\n\n");
        for entry in doc.select("entry").iter().take(15) {
            let entry_title = clean_xml_field(&entry.select_single("title").text());
            let updated = clean_xml_field(&entry.select_single("updated, published").text());
            let summary = clean_xml_field(&entry.select_single("summary, content").text());
            let href = entry
                .select_single("link[href]")
                .attr("href")
                .map(|href| href.to_string())
                .unwrap_or_default();
            append_feed_entry(
                &mut md,
                base,
                labeled_links,
                &entry_title,
                &updated,
                &summary,
                &href,
            );
        }
        return Some(((!feed_title.is_empty()).then_some(feed_title), md));
    }
    None
}

/// Appends one feed entry and its resolved link to `md`.
fn append_feed_entry(
    md: &mut String,
    base: &Url,
    labeled_links: &mut Vec<(String, Url)>,
    title: &str,
    date: &str,
    summary: &str,
    href: &str,
) {
    let title_shown = if title.is_empty() { "Untitled" } else { title };
    _ = writeln!(md, "## {title_shown}");
    if !date.is_empty() {
        _ = writeln!(md, "*{date}*");
    }
    if !summary.is_empty() {
        _ = writeln!(md, "{}", truncate_chars(summary, 500).0);
    }
    if let Ok(mut parsed) = base.join(href.trim()) {
        parsed.set_fragment(None);
        if validate_url(&parsed).is_ok() {
            _ = writeln!(md, "Link: {parsed}");
            if !labeled_links.iter().any(|(_, link)| link == &parsed) && labeled_links.len() < 32 {
                labeled_links.push((title_shown.to_owned(), parsed));
            }
        }
    }
    md.push('\n');
}

/// Strips CDATA markers from one XML field and normalizes its whitespace.
fn clean_xml_field(raw: &str) -> String {
    clean_text(&raw.replace("<![CDATA[", "").replace("]]>", ""))
}

/// Returns the trimmed text of the first `<tag>` element, if any.
fn extract_xml_tag_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)?.saturating_add(open.len());
    let end = xml.get(start..)?.find(&close)?.saturating_add(start);
    let content = xml
        .get(start..end)?
        .trim()
        .trim_start_matches("<![CDATA[")
        .trim_end_matches("]]>")
        .trim();
    (!content.is_empty()).then(|| content.to_owned())
}
