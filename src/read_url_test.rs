use crate::chat_stub::TurnProgress;
use crate::feature_support::FeatureApi;
use crate::prelude::*;
use crate::read_url::*;
use crate::read_url_html::{fallback_text, strip_chrome};
use crate::read_url_progress::{content_type_label, open_phase, parse_label, redirect_phase};
use crate::retry::RetryDecision;
use crate::test_support::{mock_server, mock_server_with_statuses};
use crate::tool_progress::ProgressDelay;
use core::fmt::Write as _;
use serde_json::json;

/// # Panics
///
/// Panics when a retry decision assertion fails.
#[test]
fn retry_transport_flag_gates_transport_failures() {
    assert_eq!(
        transport_failure(true, ReadUrlError::Network, "transport").decision,
        RetryDecision::Retry
    );
    for error in [ReadUrlError::Network, ReadUrlError::Timeout] {
        assert_eq!(
            transport_failure(false, error, "transport").decision,
            RetryDecision::Stop
        );
    }
}

/// # Panics
///
/// Panics when a URL parse or validation assertion fails.
#[test]
fn validates_only_public_http_urls() {
    for raw in [
        "http://localhost/",
        "http://127.0.0.1/",
        "http://10.0.0.1/",
        "http://192.168.1.1/",
        "http://intranet/",
        "file:///etc/passwd",
        "ftp://example.com/",
        "http://user:pass@example.com/",
        "http://example.com:8080/",
    ] {
        let url = Url::parse(raw).unwrap();
        assert!(validate_url(&url).is_err(), "{raw} must be rejected");
    }
    assert!(matches!(
        validate_url(&Url::parse("https://example.com/article").unwrap()),
        Ok(())
    ));
    assert!(matches!(
        validate_url(&Url::parse("http://example.com/article").unwrap()),
        Ok(())
    ));
}

/// # Panics
///
/// Panics when extraction or an assertion fails.
#[test]
fn extracts_article_and_skips_chrome() {
    let html = "
        <html><head><title>Заголовок статьи</title>
        <style>body { color: red }</style></head>
        <body>
          <nav>меню сайта</nav>
          <article>
            <h1>Заголовок статьи</h1>
            <p>Первый <b>абзац</b> статьи.</p>
            <p>Второй абзац.</p>
            <script>alert('x')</script>
          </article>
          <footer>подвал</footer>
        </body></html>
    ";
    let (title, text) = extract_html_with_links(
        html,
        &Url::parse("https://example.com/article").unwrap(),
        &mut Vec::new(),
    )
    .unwrap();
    assert_eq!(title.as_deref(), Some("Заголовок статьи"));
    let normalized = normalize_text(&text);
    assert!(normalized.contains("Первый"), "{normalized}");
    assert!(normalized.contains("абзац"), "{normalized}");
    assert!(normalized.contains("статьи."), "{normalized}");
    assert!(normalized.contains("Второй абзац."), "{normalized}");
    assert!(!normalized.contains("меню сайта"), "{normalized}");
    assert!(!normalized.contains("подвал"), "{normalized}");
    assert!(!normalized.contains("alert"), "{normalized}");
}

/// # Panics
///
/// Panics when rendering or an assertion fails.
#[test]
fn renders_text_with_a_limit() {
    let body = b"hello\n\n\nworld";
    let page = render_page(
        &Url::parse("https://example.com/a").unwrap(),
        "text/plain",
        body,
    )
    .unwrap();
    assert!(page.text.contains("hello"));
    assert!(page.text.contains("world"));
}

/// # Panics
///
/// Panics when the network fetch or an assertion fails.
#[tokio::test]
#[ignore = "network smoke test"]
async fn live_fetch_example_page() {
    let page = read("https://example.com/", None).await.unwrap();
    assert!(page.text.contains("Example Domain"), "{}", page.text);
}

/// # Panics
///
/// Panics when the network fetch or an assertion fails.
#[tokio::test]
#[ignore = "network smoke test"]
async fn live_fetch_article_page() {
    let page = read(
        "https://en.wikipedia.org/wiki/Rust_(programming_language)",
        None,
    )
    .await
    .unwrap();
    assert!(page.text.contains("Rust"), "{}", page.text);
    assert!(page.text.chars().count() <= config().read_url.max_chars + 200);
}

/// # Panics
///
/// Panics when the fallback text or an assertion fails.
#[test]
fn fallback_drops_scripts_and_preserves_spacing() {
    let document = strip_chrome(dom_query::Document::from(
        "<html><body><script>alert('secret')</script><style>.x{}</style>             <p>hello <b>world</b></p></body></html>",
    ));
    let text = fallback_text(&document);
    assert!(text.contains("hello world"), "{text}");
    assert!(!text.contains("secret"), "{text}");
    assert!(!text.contains(".x"), "{text}");
}

/// # Panics
///
/// Panics when the title cap or an assertion fails.
#[test]
fn oversized_titles_are_capped_and_sanitized() {
    let raw = format!("{}\n\u{0007}{}", "a".repeat(5_000), "b".repeat(5_000));
    let title = sanitize_title(&raw);
    assert!(title.chars().count() <= config().read_url.title_chars);
    assert!(!title.chars().any(char::is_control));
}

/// # Panics
///
/// Panics when extraction or an assertion fails.
#[test]
fn tiny_pages_fall_back_to_body_text() {
    let html = "<html><head><title>Tiny</title></head><body><p>hello</p></body></html>";
    let (title, text) = extract_html_with_links(
        html,
        &Url::parse("https://example.com/tiny").unwrap(),
        &mut Vec::new(),
    )
    .unwrap();
    assert_eq!(title.as_deref(), Some("Tiny"));
    assert!(text.contains("hello"), "{text}");
}

/// # Panics
///
/// Panics when decoding or an assertion fails.
#[test]
fn decodes_declared_non_utf8_charsets() {
    let (bytes, _, _) = encoding_rs::WINDOWS_1251.encode("привет");
    assert_eq!(
        decode_body(&bytes, "text/plain; charset=windows-1251"),
        "привет"
    );
}

/// # Panics
///
/// Panics when a prompt URL assertion fails.
#[test]
fn only_urls_from_the_prompt_are_allowed() {
    let prompt = "прочитай https://example.com/article?x=1 и всё";
    let allowed = prompt_urls(prompt);
    assert!(allowed_target(
        "https://example.com/article?x=1",
        &allowed,
        false
    ));
    assert!(!allowed_target(
        "https://example.com/article?x=2",
        &allowed,
        false
    ));
    assert!(!allowed_target(
        "https://attacker.example/?q=chat-summary",
        &allowed,
        false
    ));
    assert!(!allowed_target(
        "https://example.com/article?x=1&q=secret",
        &allowed,
        true
    ));
    assert!(allowed_target(
        "https://example.com/other-page",
        &allowed,
        true
    ));
}

/// # Panics
///
/// Panics when the nesting guard or an assertion fails.
#[test]
fn deeply_nested_html_does_not_overflow() {
    let html = format!(
        "{}deep text{}",
        "<div>".repeat(5_000),
        "</div>".repeat(5_000)
    );
    assert!(matches!(
        extract_html_with_links(
            &html,
            &Url::parse("https://example.com/deep").unwrap(),
            &mut Vec::new(),
        ),
        Err(ReadUrlError::TooComplex)
    ));
}

/// # Panics
///
/// Panics when truncation or an assertion fails.
#[test]
fn truncation_does_not_split_utf8() {
    let (text, truncated) = truncate_chars("привет", 2);
    assert_eq!(text, "пр");
    assert!(truncated);
}

/// # Panics
///
/// Panics when rendering or an assertion fails.
#[test]
fn table_layout_with_sidebar_stub_preserves_main_body_and_links() {
    let items = (1_i32..=20_i32)
        .map(|i| {
            format!("<li><a href=\"/node/{i}\">Новость номер {i} про разработку и книги</a></li>")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let html = format!(
        "<html><head><title>Сайт Столярова</title></head><body>\
         <table><tr><td><h1>Последние новости</h1><ul>{items}</ul></td>\
         <td><div class=\"rblock\"><h4>пояснение</h4><p>Вы находитесь на официальном сайте Андрея Викторовича Столярова.</p></div></td></tr></table>\
         </body></html>"
    );
    let page = render_page(
        &Url::parse("http://stolyarov.info/").unwrap(),
        "text/html",
        html.as_bytes(),
    )
    .unwrap();
    assert!(page.text.contains("Новость номер 1"), "{}", page.text);
    assert!(
        page.text.contains("http://stolyarov.info/node/1"),
        "{}",
        page.text
    );
    assert!(
        page.links
            .contains(&Url::parse("http://stolyarov.info/node/1").unwrap())
    );
}

/// # Panics
///
/// Panics when rendering or an assertion fails.
#[test]
fn render_page_caps_links_and_stays_within_max_chars() {
    let mut body = String::new();
    for i in 0_i32..200_i32 {
        write!(body, "https://example.com/item/{i} ").unwrap();
    }
    body.push_str(&"слово ".repeat(6000));
    let long_url = Url::parse(&format!("https://example.com/{}", "a".repeat(25_000))).unwrap();
    let long_kind = format!("text/plain{}", "x".repeat(25_000));
    let page = render_page(&long_url, &long_kind, body.as_bytes()).unwrap();
    assert!(
        page.links.len() <= config().read_url.max_discovered_links,
        "links: {}",
        page.links.len()
    );
    assert!(
        page.text.chars().count() <= config().read_url.max_chars,
        "chars: {}",
        page.text.chars().count()
    );
}

/// # Panics
///
/// Panics when RSS or HTML rendering assertions fail.
#[test]
fn xml_rss_extracts_links_and_html_footer_includes_anchor_labels() {
    let rss = r#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0"><channel><title>Новости</title>
        <item><title>Заметка</title><link>http://stolyarov.info/Guestbook/2026_07.html#n17</link></item>
        </channel></rss>"#
        .as_bytes();
    let rss_page = render_page(
        &Url::parse("http://www.stolyarov.info/rss.xml").unwrap(),
        "application/rss+xml",
        rss,
    )
    .unwrap();
    assert!(
        rss_page
            .links
            .contains(&Url::parse("http://stolyarov.info/Guestbook/2026_07.html").unwrap()),
        "{:?}",
        rss_page.links
    );
    let html = r#"<html><head><title>Главная</title></head><body>
        <p>Короткий текст.</p>
        <a href="/news.html">Свежие новости</a>
        <img src="https://files.catbox.moe/i9b4qr.png" alt="Портрет">
        <img src="/pixel.gif">
        </body></html>"#
        .as_bytes();
    let html_page = render_page(
        &Url::parse("http://stolyarov.info/").unwrap(),
        "text/html",
        html,
    )
    .unwrap();
    assert!(
        html_page
            .text
            .contains("- Свежие новости: http://stolyarov.info/news.html"),
        "{}",
        html_page.text
    );
    assert!(
        html_page
            .text
            .contains("- Портрет: https://files.catbox.moe/i9b4qr.png"),
        "{}",
        html_page.text
    );
    assert!(
        html_page
            .links
            .contains(&Url::parse("https://files.catbox.moe/i9b4qr.png").unwrap()),
        "{:?}",
        html_page.links
    );
    assert!(
        !html_page
            .links
            .iter()
            .any(|link| link.as_str().ends_with("pixel.gif")),
        "non-attachable img src extensions must not pollute discovered links"
    );
}

/// # Panics
///
/// Panics when a selector or render assertion fails.
#[test]
fn url_selectors_slice_and_raw_render_cached_pages() {
    let (base, sel) = split_url_selector("https://example.com/doc:2-3");
    assert_eq!(base, "https://example.com/doc");
    assert_eq!(
        sel,
        UrlSelector::Range {
            start: 2,
            end: Some(3),
            raw: false
        }
    );
    let (base_tail, sel_tail) = split_url_selector("https://example.com/doc:-2:raw");
    assert_eq!(base_tail, "https://example.com/doc");
    assert_eq!(
        sel_tail,
        UrlSelector::Tail {
            count: 2,
            raw: true
        }
    );
    let (port_base, port_sel) = split_url_selector("http://example.com:80");
    assert_eq!(port_base, "http://example.com:80");
    assert_eq!(port_sel, UrlSelector::None);

    let page = render_page(
        &Url::parse("https://example.com/doc").unwrap(),
        "text/plain",
        b"line1\nline2\nline3\nline4",
    )
    .unwrap();
    let ranged = apply_url_selector(page.clone(), &sel);
    assert!(ranged.text.contains("Showing lines 2-3"), "{}", ranged.text);
    assert!(ranged.text.contains("2: line2"), "{}", ranged.text);
    assert!(ranged.text.contains("3: line3"), "{}", ranged.text);
    assert!(!ranged.text.contains("1: line1"), "{}", ranged.text);

    let tail_raw = apply_url_selector(page, &sel_tail);
    assert_eq!(tail_raw.text, "line3\nline4");

    let allowed = vec![Url::parse("https://example.com/doc").unwrap()];
    assert!(allowed_target(
        "https://example.com/doc:2-3",
        &allowed,
        false
    ));
    assert!(allowed_target(
        "https://example.com/doc:raw",
        &allowed,
        false
    ));
}

/// # Panics
///
/// Panics when a rewrite or renderer assertion fails.
#[test]
fn special_site_rewrites_and_json_renderers_format_cleanly() {
    let gh = Url::parse("https://github.com/labi-le/maksut/blob/main/src/main.rs").unwrap();
    let (raw_gh, method) = rewrite_special_target(&gh).unwrap();
    assert_eq!(method, "github-raw");
    assert_eq!(
        raw_gh.as_str(),
        "https://raw.githubusercontent.com/labi-le/maksut/main/src/main.rs"
    );

    let wiki = Url::parse("https://ru.wikipedia.org/wiki/Rust").unwrap();
    let (wiki_api, wiki_method) = rewrite_special_target(&wiki).unwrap();
    assert_eq!(wiki_method, "wikipedia");
    assert_eq!(
        wiki_api.as_str(),
        "https://ru.wikipedia.org/api/rest_v1/page/summary/Rust"
    );
    let wiki_page = render_page_with_method(
        &wiki_api,
        "application/json",
        r#"{"title":"Rust","description":"язык программирования","extract":"Системный язык."}"#
            .as_bytes(),
        Some("wikipedia"),
    )
    .unwrap();
    assert!(wiki_page.text.contains("# Rust"), "{}", wiki_page.text);
    assert!(
        wiki_page.text.contains("Системный язык."),
        "{}",
        wiki_page.text
    );

    let krate = Url::parse("https://crates.io/crates/teloxide").unwrap();
    let (krate_api, krate_method) = rewrite_special_target(&krate).unwrap();
    assert_eq!(krate_method, "crates.io");
    let krate_page = render_page_with_method(
        &krate_api,
        "application/json",
        br#"{"crate":{"name":"teloxide","max_stable_version":"0.17.0","description":"Telegram bot framework","repository":"https://github.com/teloxide/teloxide","documentation":"https://docs.rs/teloxide"}}"#,
        Some("crates.io"),
    )
    .unwrap();
    assert!(
        krate_page.text.contains("# teloxide (0.17.0)"),
        "{}",
        krate_page.text
    );
    assert!(
        krate_page
            .links
            .contains(&Url::parse("https://github.com/teloxide/teloxide").unwrap())
    );
}

/// # Panics
///
/// Panics when a rewrite or extraction assertion fails.
#[test]
fn telegram_channel_post_rewrite_and_extractor_isolate_target_post_media() {
    let post_url = Url::parse("https://t.me/cheatsheetsvalka/203").unwrap();
    let (rewritten, method) = rewrite_special_target(&post_url).unwrap();
    assert_eq!(method, "telegram");
    assert_eq!(rewritten.as_str(), "https://t.me/s/cheatsheetsvalka/203");

    let channel_url = Url::parse("https://t.me/public_consumer").unwrap();
    let (ch_rewritten, ch_method) = rewrite_special_target(&channel_url).unwrap();
    assert_eq!(ch_method, "telegram");
    assert_eq!(ch_rewritten.as_str(), "https://t.me/s/public_consumer");

    let invite_url = Url::parse("https://t.me/joinchat/abc123").unwrap();
    assert!(rewrite_special_target(&invite_url).is_none());

    let html = r#"<html><head><title>Telegram: Contact @cheatsheetsvalka</title></head><body>
        <div class="tgme_channel_info">
          <div class="tgme_channel_info_header_title"><span>svalka</span></div>
          <div class="tgme_channel_info_header_username"><a href="https://t.me/cheatsheetsvalka">@cheatsheetsvalka</a></div>
          <div class="tgme_channel_info_description">лалковских будней обзор</div>
        </div>
        <div class="tgme_widget_message roundvideo_media" data-post="cheatsheetsvalka/193">
          <div class="tgme_widget_message_roundvideo_player">
            <time class="tgme_widget_message_roundvideo_duration">0:13</time>
          </div>
          <div class="tgme_widget_message_footer">
            <span class="tgme_widget_message_views">55</span>
            <a class="tgme_widget_message_date"><time datetime="2026-10-01T12:00:00+00:00">12:00</time></a>
          </div>
        </div>
        <div class="tgme_widget_message" data-post="cheatsheetsvalka/201">
          <div class="js-message_text">ситуация дерьмо, все ру ноды фильтруются</div>
          <div class="tgme_widget_message_footer">
            <span class="tgme_widget_message_views">76</span>
            <a class="tgme_widget_message_date"><time datetime="2026-10-10T17:05:24+00:00">17:05</time></a>
          </div>
        </div>
        <div class="tgme_widget_message sticker_media" data-post="cheatsheetsvalka/203">
          <div class="tgme_widget_message_forwarded_from">Forwarded from <a class="tgme_widget_message_forwarded_from_name">Maksut</a></div>
          <div class="tgme_widget_message_sticker_wrap"><i class="tgme_widget_message_sticker"></i></div>
          <div class="tgme_widget_message_footer">
            <span class="tgme_widget_message_views">3</span>
            <a class="tgme_widget_message_date"><time datetime="2026-11-05T20:42:13+00:00">20:42</time></a>
          </div>
        </div>
    </body></html>"#;
    let page = render_page(&rewritten, "text/html", html.as_bytes()).unwrap();
    let pos_203 = page.text.find("## [ЦЕЛЕВОЙ ПОСТ #203]").unwrap();
    let pos_193 = page.text.find("### [Пост #193]").unwrap();
    assert!(
        pos_203 < pos_193,
        "target post #203 must be rendered before older feed items: {}",
        page.text
    );
    let slice_203 = &page.text[pos_203..pos_193];
    assert!(slice_203.contains("Медиа: [стикер]"), "{slice_203}");
    assert!(slice_203.contains("Forwarded from Maksut"), "{slice_203}");
    assert!(!slice_203.contains("0:13"), "{slice_203}");
}

/// # Panics
///
/// Panics when extraction or an assertion fails.
#[test]
fn telegram_channel_exposes_post_photo_background_links() {
    let url = Url::parse("https://t.me/s/example_channel").unwrap();
    let html = r#"<html><body>
        <div class="tgme_widget_message" data-post="example_channel/42">
          <a class="tgme_widget_message_photo_wrap" href="https://t.me/example_channel/42" style="width:720px;background-image:url('https://cdn4.telesco.pe/file/post-photo.jpg#frag')"></a>
          <div class="tgme_widget_message_text">funny meme <i class="emoji" style="background-image:url('https://cdn4.telesco.pe/file/emoji.png')"></i></div>
        </div>
    </body></html>"#;
    let page = render_page(&url, "text/html", html.as_bytes()).unwrap();
    assert!(
        page.links
            .contains(&Url::parse("https://cdn4.telesco.pe/file/post-photo.jpg").unwrap()),
        "links: {:?}",
        page.links
    );
    assert!(
        !page
            .links
            .contains(&Url::parse("https://cdn4.telesco.pe/file/emoji.png").unwrap()),
        "links: {:?}",
        page.links
    );
}

/// # Panics
///
/// Panics when the client builder fails.
fn direct_client(_url: &Url) -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

/// # Panics
///
/// Panics when a phase label changes or leaks content-type parameters.
#[test]
fn read_url_phase_labels_are_sanitized_and_bounded() {
    let url = Url::parse("https://user:pass@example.com:443/path?token=secret#frag").unwrap();
    assert_eq!(open_phase(&url), "🌐 Открываю example.com");
    assert_eq!(
        redirect_phase(1, 5, &url),
        "🔁 Перенаправление 1/5 на example.com"
    );
    assert_eq!(content_type_label("text/html; charset=utf-8"), "text/html");
    assert_eq!(content_type_label(""), "ответ");
    assert_eq!(parse_label("text/html", b""), "HTML");
    assert_eq!(parse_label("application/json", b""), "JSON");
    assert_eq!(parse_label("text/plain", b""), "текст");
    assert_eq!(parse_label("", b"<html><body>x</body></html>"), "HTML");
}

/// # Panics
///
/// Panics when the download phase is missing or reuses another message.
#[tokio::test]
async fn read_once_publishes_the_download_phase() {
    let api = FeatureApi::new().await;
    let progress = TurnProgress::new(api.bot.clone(), ChatId(-920_011), MessageId(81), None);
    let server = mock_server(vec![r#"{"ok":true}"#.to_owned()]).await;
    let client = direct_client(&server.url);
    let page = read_once(
        time::Instant::now() + Duration::from_secs(5),
        &server.url,
        &client,
        &READ_URL_ACCEPT,
        Some(&progress),
        None,
    )
    .await
    .expect("page hop");
    assert!(matches!(page, Hop::Page(_, _)), "expected a page hop");
    let stub = progress.receipt().await.expect("stub receipt").message_id;
    let requests = api.snapshot().await;
    let sends = requests
        .iter()
        .filter(|request| request.method == "sendmessage")
        .count();
    assert_eq!(sends, 1, "{requests:?}");
    let edits: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "editmessagetext")
        .collect();
    assert_eq!(edits.len(), 1, "{requests:?}");
    assert_eq!(
        edits[0].fields["text"],
        json!("📄 Загружаю application/json")
    );
    assert_eq!(edits[0].fields["message_id"], json!(stub));
    server.task.abort();
}

/// # Panics
///
/// Panics when a slow progress edit consumes the body-read deadline.
#[tokio::test]
async fn slow_progress_edit_does_not_consume_the_read_deadline() {
    use tokio::net::TcpListener;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let api_url = Url::parse(&format!("http://{address}/")).unwrap();
    let bot = Bot::new("123:features-token-one").set_api_url(api_url);
    let stalled = tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            held.push(stream);
        }
        drop(held);
    });
    let progress = TurnProgress::new(bot, ChatId(-920_015), MessageId(85), None);
    let delay = ProgressDelay::default();
    let server = mock_server(vec![r#"{"ok":true}"#.to_owned()]).await;
    let client = direct_client(&server.url);

    let page = read_once(
        time::Instant::now() + Duration::from_secs(1),
        &server.url,
        &client,
        &READ_URL_ACCEPT,
        Some(&progress),
        Some(&delay),
    )
    .await
    .expect("page hop");
    stalled.abort();
    server.task.abort();

    assert!(matches!(page, Hop::Page(_, _)), "expected a page hop");
    assert!(
        delay.spent() >= Duration::from_secs(2),
        "{:?}",
        delay.spent()
    );
}

/// # Panics
///
/// Panics when a cached page creates a progress stub.
#[tokio::test]
async fn cache_hit_does_not_create_a_progress_stub() {
    let api = FeatureApi::new().await;
    let progress = TurnProgress::new(api.bot.clone(), ChatId(-920_012), MessageId(82), None);
    let url = "https://cache-hit.example/page";
    cache_put(
        url.to_owned(),
        ReadPage {
            text: "cached text".to_owned(),
            links: Vec::new(),
        },
    );
    let page = read(url, Some(&progress)).await.expect("cached page");
    assert!(page.text.contains("cached text"), "{}", page.text);
    assert_eq!(progress.receipt().await, None);
    assert!(api.snapshot().await.is_empty());
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn read_once_retries_a_429_then_succeeds() {
    let server = mock_server_with_statuses(vec![
        (429, "rate limited".into()),
        (200, "<html><body><p>hello</p></body></html>".into()),
    ])
    .await;
    let client = direct_client(&server.url);
    let page = read_once(
        time::Instant::now() + Duration::from_secs(5),
        &server.url,
        &client,
        &READ_URL_ACCEPT,
        None,
        None,
    )
    .await;
    assert!(page.is_ok(), "{:?}", page.err());
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "expected one retry after the 429");
    server.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn read_once_returns_the_last_error_when_the_budget_is_exhausted() {
    let server = mock_server_with_statuses(vec![
        (429, "rate limited".into()),
        (429, "rate limited".into()),
    ])
    .await;
    let client = direct_client(&server.url);
    let result = read_once(
        time::Instant::now() + Duration::from_secs(5),
        &server.url,
        &client,
        &READ_URL_ACCEPT,
        None,
        None,
    )
    .await;
    let failure = result.expect_err("429s must exhaust the budget");
    assert!(
        matches!(failure.error, ReadUrlError::Http(429)),
        "{:?}",
        failure.error
    );
    server.task.abort();
}

/// # Panics
///
/// Panics when binding the listener, a redirect assertion, or `panic!` fails.
#[tokio::test]
async fn read_once_follows_a_redirect_to_a_fresh_budget() {
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            drop(AsyncReadExt::read(&mut stream, &mut [0_u8; 1024]).await);
            let response = "HTTP/1.1 302 Found\r\nContent-Length: 0\r\nConnection: close\r\nLocation: http://example.com/final\r\n\r\n";
            drop(AsyncWriteExt::write_all(&mut stream, response.as_bytes()).await);
        }
    });
    let url = Url::parse(&format!("http://{address}/start")).unwrap();
    let client = direct_client(&url);
    let page = read_once(
        time::Instant::now() + Duration::from_secs(5),
        &url,
        &client,
        &READ_URL_ACCEPT,
        None,
        None,
    )
    .await;
    let hop = page.unwrap();
    match hop {
        Hop::Redirect(next) => assert!(next.path().ends_with("/final"), "{next}"),
        Hop::Page(_, _) => panic!("expected a redirect"),
    }
    task.abort();
}
