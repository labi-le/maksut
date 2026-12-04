use crate::prelude::*;
use crate::read_url::truncate_chars;
use crate::search::clean_text;
use core::fmt::Write as _;

/// Rewrites a `t.me` channel or post URL to its public web preview form,
/// keeping the query string.
pub(crate) fn rewrite_telegram_url(url: &Url, path: &str) -> Option<Url> {
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    match segments.as_slice() {
        [channel] if is_telegram_channel_ident(channel) => {
            let mut out = Url::parse(&format!("https://t.me/s/{channel}")).ok()?;
            out.set_query(url.query());
            Some(out)
        }
        [channel, post_id]
            if is_telegram_channel_ident(channel)
                && !post_id.is_empty()
                && post_id.chars().all(|ch| ch.is_ascii_digit()) =>
        {
            Url::parse(&format!("https://t.me/s/{channel}/{post_id}")).ok()
        }
        _ => None,
    }
}

/// Reports whether a path segment is a plausible channel identifier.
fn is_telegram_channel_ident(seg: &str) -> bool {
    seg.len() >= 4
        && !matches!(
            seg,
            "s" | "c"
                | "joinchat"
                | "addstickers"
                | "addemoji"
                | "proxy"
                | "socks"
                | "share"
                | "iv"
                | "login"
                | "dl"
        )
        && seg
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// Extracts the channel title and up to a few recent posts from a public
/// `t.me/s/<channel>` preview document.
pub(crate) fn extract_telegram_channel(
    document: &dom_query::Document,
    url: &Url,
) -> Option<(Option<String>, String)> {
    let host = url.host_str()?.to_ascii_lowercase();
    if !matches!(
        host.as_str(),
        "t.me" | "www.t.me" | "telegram.me" | "www.telegram.me"
    ) {
        return None;
    }
    let posts = document.select("div.tgme_widget_message[data-post]");
    if posts.is_empty() {
        return None;
    }
    let segments: Vec<&str> = url
        .path()
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let target_post_id = match segments.as_slice() {
        ["s", _, id] | [_, id] if id.chars().all(|ch| ch.is_ascii_digit()) => Some(*id),
        _ => None,
    };
    let ch_title = clean_text(
        &document
            .select_single(".tgme_channel_info_header_title")
            .text(),
    );
    let ch_user = clean_text(
        &document
            .select_single(".tgme_channel_info_header_username")
            .text(),
    );
    let ch_desc = clean_text(
        &document
            .select_single(".tgme_channel_info_description")
            .text(),
    );
    let mut out = String::new();
    if !ch_title.is_empty() || !ch_user.is_empty() {
        _ = writeln!(out, "# {ch_title} {ch_user}");
    }
    if !ch_desc.is_empty() {
        _ = writeln!(out, "{ch_desc}");
    }
    let mut target_block = None;
    let mut other_blocks = Vec::new();
    for post in posts.iter().take(25) {
        let data_post = post
            .attr("data-post")
            .map(|attr_value| attr_value.to_string())
            .unwrap_or_default();
        let post_id = data_post
            .rsplit_once('/')
            .map_or(data_post.as_str(), |(_, id)| id);
        let is_target = target_post_id == Some(post_id);
        let block = format_telegram_post(&post, post_id, is_target);
        if is_target {
            target_block = Some(block);
        } else {
            other_blocks.push(block);
        }
    }
    if let Some(target) = target_block {
        _ = writeln!(out, "\n{target}");
        if !other_blocks.is_empty() {
            out.push_str("\n---\nДругие посты в ленте канала:\n");
        }
    }
    let start = other_blocks.len().saturating_sub(10);
    for block in other_blocks.into_iter().skip(start) {
        _ = writeln!(out, "\n{block}");
    }
    let title = (!ch_title.is_empty()).then_some(ch_title);
    Some((title, out.trim().to_owned()))
}

/// Renders one channel post as a markdown-ish block, marking the requested post.
fn format_telegram_post(post: &dom_query::Selection<'_>, post_id: &str, is_target: bool) -> String {
    let media = post_media(post);
    let fwd = clean_text(
        &post
            .select_single(".tgme_widget_message_forwarded_from")
            .text(),
    );
    let reply_text = clean_text(
        &post
            .select_single(".tgme_widget_message_reply .js-message_reply_text")
            .text(),
    );
    let msg_text = clean_text(&post.select_single(".js-message_text").formatted_text());
    let views = clean_text(&post.select_single(".tgme_widget_message_views").text());
    let date = post
        .select_single(".tgme_widget_message_date time")
        .attr("datetime")
        .map(|attr_value| attr_value.to_string())
        .unwrap_or_default();
    let heading = if is_target {
        format!("## [ЦЕЛЕВОЙ ПОСТ #{post_id}]")
    } else {
        format!("### [Пост #{post_id}]")
    };
    let mut block = heading;
    if !date.is_empty() || !views.is_empty() {
        _ = write!(block, " ({date}, просмотров: {views})");
    }
    block.push('\n');
    if !fwd.is_empty() {
        _ = writeln!(block, "{fwd}");
    }
    if !media.is_empty() {
        _ = writeln!(block, "Медиа: [{}]", media.join(", "));
    }
    if !reply_text.is_empty() {
        _ = writeln!(
            block,
            "> В ответ на: {}",
            truncate_chars(&reply_text, 240).0
        );
    }
    if !msg_text.is_empty() {
        _ = writeln!(block, "Текст: {msg_text}");
    }
    if msg_text.is_empty() && !media.is_empty() {
        block.push_str("Текст: [без текста]\n");
    }
    block.trim_end().to_owned()
}

/// Collects the media labels of one channel post.
fn post_media(post: &dom_query::Selection<'_>) -> Vec<String> {
    let class = post
        .attr("class")
        .map(|attr_value| attr_value.to_string())
        .unwrap_or_default();
    let mut media: Vec<String> = Vec::new();
    if class.contains("sticker_media")
        || post
            .select_single(".tgme_widget_message_sticker_wrap")
            .exists()
    {
        media.push("стикер".into());
    }
    let roundvideo = class.contains("roundvideo_media")
        || post
            .select_single(".tgme_widget_message_roundvideo_player")
            .exists();
    let video = !roundvideo
        && post
            .select_single(".tgme_widget_message_video_player")
            .exists();
    if roundvideo {
        let dur = clean_text(
            &post
                .select_single(".tgme_widget_message_roundvideo_duration")
                .text(),
        );
        media.push(if dur.is_empty() {
            "видеокружок".into()
        } else {
            format!("видеокружок {dur}")
        });
    }
    if video {
        let dur = clean_text(
            &post
                .select_single(".tgme_widget_message_video_duration")
                .text(),
        );
        media.push(if dur.is_empty() {
            "видео".into()
        } else {
            format!("видео {dur}")
        });
    }
    if post
        .select_single(".tgme_widget_message_photo_wrap")
        .exists()
    {
        media.push("фото".into());
    }
    if post
        .select_single(".tgme_widget_message_voice_player")
        .exists()
    {
        media.push("голосовое".into());
    }
    if post
        .select_single(".tgme_widget_message_document_wrap")
        .exists()
    {
        let doc_title = clean_text(
            &post
                .select_single(".tgme_widget_message_document_title")
                .text(),
        );
        media.push(if doc_title.is_empty() {
            "файл".into()
        } else {
            format!("файл: {doc_title}")
        });
    }
    media
}
