use crate::attachment_image::AttachmentFetcher;
use crate::bounded_fetch::Fetched;
use crate::chat_stub::TurnProgress;
use crate::feature_support::FeatureApi;
use crate::fetch_error::{FetchCategory, FetchError};
use crate::read_url_attachment::queue;
use crate::research_attachments::ResearchAttachment;
use crate::test_support::{MockAttachmentFetcher, test_pool};
use crate::*;
use serde_json::json;

fn attachment(url: &str, filename: &str) -> ResearchAttachment {
    ResearchAttachment {
        url: url.to_owned(),
        filename: filename.to_owned(),
        prepared: None,
    }
}

fn png() -> Vec<u8> {
    vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0]
}

fn jpeg() -> Vec<u8> {
    vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, b'J', b'F', b'I', b'F']
}

fn image(url_path: &str) -> Fetched {
    Fetched {
        body: png(),
        content_type: "image/png".to_owned(),
        host: Some("files.example.com".to_owned()),
        path: Some(url_path.to_owned()),
    }
}

struct FileGuard(PathBuf);

impl Drop for FileGuard {
    fn drop(&mut self) {
        drop(fs::remove_file(&self.0));
    }
}

fn chat_config() -> ChatConfig {
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    )
}

fn context<'test>(
    chat: &'test ChatConfig,
    pool: &'test SqlitePool,
    stickers: &'test StickerReplies,
    catalog: &'test StickerCatalog,
) -> ToolContext<'test> {
    ToolContext {
        scheduled_run: false,
        chat,
        pool,
        stickers,
        catalog,
        proposal: None,
        owner: true,
        chat_id: ChatId(1),
        user_id: UserId(1),
        sender_name: "tester",
        username: None,
        message_id: 1,
        reply_user_id: None,
        bot: None,
        progress: None,
        read_url_targets: &[],
        replay_ids: &[],
    }
}

/// # Panics
///
/// Panics when an accepted non-photo is not queued.
#[tokio::test]
async fn non_photo_is_queued_only_when_accepted() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let mut chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    let fetcher = Arc::new(MockAttachmentFetcher::new());
    let shared_fetcher: Arc<dyn AttachmentFetcher> = Arc::<MockAttachmentFetcher>::clone(&fetcher);
    chat.attachment_fetcher = shared_fetcher;
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = context(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);

    let output = queue(
        &ctx,
        &mut state,
        attachment("https://files.example.com/book.pdf", "book.pdf"),
        3,
    )
    .await;

    assert_eq!(
        output,
        "файл book.pdf добавлен в очередь на отправку; содержимое файла не читалось, известны только имя файла и статус очереди. Доставка в Telegram ещё не подтверждена. Не говори, что файл уже отправлен или прочитан."
    );
    assert_eq!(state.read_url_calls, 1);
    assert_eq!(state.research.attachments.len(), 1);
    assert!(state.research.attachments[0].prepared.is_none());
    assert_eq!(fetcher.calls(), 0);
}

/// # Panics
///
/// Panics when a duplicate file is promised or queued twice.
#[tokio::test]
async fn non_photo_duplicate_is_not_queued_twice() {
    let (_dir, pool) = test_pool().await;
    let mut chat = chat_config();
    let fetcher = Arc::new(MockAttachmentFetcher::new());
    chat.attachment_fetcher = Arc::<MockAttachmentFetcher>::clone(&fetcher);
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = context(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    let first = attachment("https://files.example.com/book.pdf", "book.pdf");

    let output = queue(&ctx, &mut state, first.clone(), 3).await;
    assert_eq!(
        output,
        "файл book.pdf добавлен в очередь на отправку; содержимое файла не читалось, известны только имя файла и статус очереди. Доставка в Telegram ещё не подтверждена. Не говори, что файл уже отправлен или прочитан."
    );
    let duplicate = queue(&ctx, &mut state, first, 3).await;

    assert_eq!(
        duplicate,
        "файл book.pdf уже в очереди на отправку; содержимое файла не читалось, известны только имя файла и статус очереди. Доставка в Telegram ещё не подтверждена. Не говори, что файл уже отправлен или прочитан."
    );
    assert_eq!(state.research.attachments.len(), 1);
    assert_eq!(fetcher.calls(), 0);
}

/// # Panics
///
/// Panics when a full queue promises another file.
#[tokio::test]
async fn a_full_non_photo_queue_rejects_a_new_file() {
    let (_dir, pool) = test_pool().await;
    let mut chat = chat_config();
    let fetcher = Arc::new(MockAttachmentFetcher::new());
    chat.attachment_fetcher = Arc::<MockAttachmentFetcher>::clone(&fetcher);
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = context(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    state
        .research
        .attachments
        .push(attachment("https://files.example.com/one.pdf", "one.pdf"));

    let output = queue(
        &ctx,
        &mut state,
        attachment("https://files.example.com/two.pdf", "two.pdf"),
        1,
    )
    .await;

    assert_eq!(output, "лимит вложений на ответ");
    assert_eq!(state.research.attachments.len(), 1);
    assert_eq!(fetcher.calls(), 0);
}

/// # Panics
///
/// Panics when a full queue hides a duplicate file.
#[tokio::test]
async fn a_duplicate_non_photo_is_reported_even_when_the_queue_is_full() {
    let (_dir, pool) = test_pool().await;
    let chat = chat_config();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = context(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    state
        .research
        .attachments
        .push(attachment("https://files.example.com/one.pdf", "one.pdf"));

    let output = queue(
        &ctx,
        &mut state,
        attachment("https://files.example.com/one.pdf", "one.pdf"),
        1,
    )
    .await;

    assert_eq!(
        output,
        "файл one.pdf уже в очереди на отправку; содержимое файла не читалось, известны только имя файла и статус очереди. Доставка в Telegram ещё не подтверждена. Не говори, что файл уже отправлен или прочитан."
    );
    assert_eq!(state.research.attachments.len(), 1);
}

/// # Panics
///
/// Panics when a zero limit accepts a file.
#[tokio::test]
async fn zero_attachment_limit_rejects_a_non_photo_without_queueing() {
    let (_dir, pool) = test_pool().await;
    let chat = chat_config();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = context(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);

    let output = queue(
        &ctx,
        &mut state,
        attachment("https://files.example.com/book.pdf", "book.pdf"),
        0,
    )
    .await;

    assert_eq!(output, "лимит вложений на ответ");
    assert_eq!(state.research.attachments, Vec::<ResearchAttachment>::new());
}

/// # Panics
///
/// Panics when `read_url` reports the limit before a duplicate when full.
#[tokio::test]
async fn read_url_reports_a_duplicate_before_the_full_limit() {
    let (_dir, pool) = test_pool().await;
    let chat = chat_config();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = context(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    let limit = config().research.max_attachments;
    assert!(limit > 0, "default attachment limit must be positive");
    let existing = attachment("https://files.example.com/queued.pdf", "queued.pdf");
    let duplicate_url = existing.url.clone();
    state.research.attachments.push(existing);
    while state.research.attachments.len() < limit {
        let index = state.research.attachments.len();
        state.research.attachments.push(attachment(
            &format!("https://files.example.com/{index}.pdf"),
            &format!("{index}.pdf"),
        ));
    }

    let duplicate = json!({
        "function": {
            "name": "read_url",
            "arguments": json!({"url": duplicate_url}).to_string(),
        }
    });
    let output = run_tool_call(&duplicate, &ctx, &mut state).await;
    assert_eq!(
        output,
        "файл queued.pdf уже в очереди на отправку; содержимое файла не читалось, известны только имя файла и статус очереди. Доставка в Telegram ещё не подтверждена. Не говори, что файл уже отправлен или прочитан."
    );
    assert_eq!(state.research.attachments.len(), limit);

    let fresh = json!({
        "function": {
            "name": "read_url",
            "arguments": "{\"url\":\"https://files.example.com/fresh.pdf\"}",
        }
    });
    let output = run_tool_call(&fresh, &ctx, &mut state).await;
    assert_eq!(output, "лимит вложений на ответ");
    assert_eq!(state.research.attachments.len(), limit);
}

/// # Panics
///
/// Panics when a direct PDF is fetched or worded without the read warning.
#[tokio::test]
async fn run_tool_call_queues_direct_pdf_without_fetching() {
    let (_dir, pool) = test_pool().await;
    let mut chat = chat_config();
    let fetcher = Arc::new(MockAttachmentFetcher::new());
    chat.attachment_fetcher = Arc::<MockAttachmentFetcher>::clone(&fetcher);
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = context(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    let call = json!({
        "function": {
            "name": "read_url",
            "arguments": json!({"url": "https://files.example.com/report.pdf"}).to_string(),
        }
    });

    let output = run_tool_call(&call, &ctx, &mut state).await;

    assert_eq!(
        output,
        "файл report.pdf добавлен в очередь на отправку; содержимое файла не читалось, известны только имя файла и статус очереди. Доставка в Telegram ещё не подтверждена. Не говори, что файл уже отправлен или прочитан."
    );
    assert_eq!(state.read_url_calls, 1);
    assert_eq!(state.research.attachments.len(), 1);
    assert!(state.research.attachments[0].prepared.is_none());
    assert_eq!(fetcher.calls(), 0);
}

/// # Panics
///
/// Panics when a duplicate PDF is fetched or queued twice.
#[tokio::test]
async fn run_tool_call_duplicate_direct_pdf_does_not_queue_or_fetch_twice() {
    let (_dir, pool) = test_pool().await;
    let mut chat = chat_config();
    let fetcher = Arc::new(MockAttachmentFetcher::new());
    chat.attachment_fetcher = Arc::<MockAttachmentFetcher>::clone(&fetcher);
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = context(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    let call = json!({
        "function": {
            "name": "read_url",
            "arguments": json!({"url": "https://files.example.com/report.pdf"}).to_string(),
        }
    });

    let first = run_tool_call(&call, &ctx, &mut state).await;
    let duplicate = run_tool_call(&call, &ctx, &mut state).await;

    assert_eq!(
        first,
        "файл report.pdf добавлен в очередь на отправку; содержимое файла не читалось, известны только имя файла и статус очереди. Доставка в Telegram ещё не подтверждена. Не говори, что файл уже отправлен или прочитан."
    );
    assert_eq!(
        duplicate,
        "файл report.pdf уже в очереди на отправку; содержимое файла не читалось, известны только имя файла и статус очереди. Доставка в Telegram ещё не подтверждена. Не говори, что файл уже отправлен или прочитан."
    );
    assert_eq!(state.research.attachments.len(), 1);
    assert!(state.research.attachments[0].prepared.is_none());
    assert_eq!(fetcher.calls(), 0);
}

/// # Panics
///
/// Panics when a full queue fetches the new PDF or changes the refusal.
#[tokio::test]
async fn run_tool_call_refuses_direct_pdf_when_queue_is_full_without_fetch() {
    let (_dir, pool) = test_pool().await;
    let mut chat = chat_config();
    let fetcher = Arc::new(MockAttachmentFetcher::new());
    chat.attachment_fetcher = Arc::<MockAttachmentFetcher>::clone(&fetcher);
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = context(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    let limit = config().research.max_attachments;
    assert!(limit > 0, "default attachment limit must be positive");
    for index in 0..limit {
        state.research.attachments.push(attachment(
            &format!("https://files.example.com/queued-{index}.pdf"),
            &format!("queued-{index}.pdf"),
        ));
    }
    let call = json!({
        "function": {
            "name": "read_url",
            "arguments": json!({"url": "https://files.example.com/full-new.pdf"}).to_string(),
        }
    });

    let output = run_tool_call(&call, &ctx, &mut state).await;

    assert_eq!(output, "лимит вложений на ответ");
    assert_eq!(state.research.attachments.len(), limit);
    assert_eq!(fetcher.calls(), 0);
}

/// # Panics
///
/// Panics when a page URL returns queue wording or not its cached text.
#[tokio::test]
async fn run_tool_call_returns_cached_page_text_for_page_url() {
    let (_dir, pool) = test_pool().await;
    let mut chat = chat_config();
    let fetcher = Arc::new(MockAttachmentFetcher::new());
    chat.attachment_fetcher = Arc::<MockAttachmentFetcher>::clone(&fetcher);
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = context(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    let url = "https://page-read-test.example/article";
    let page_text =
        "Городской совет утвердил бюджет на 2027 год\nРасходы на транспорт вырастут на 12%.";
    read_url::cache_put(
        url.to_owned(),
        read_url::ReadPage {
            text: page_text.to_owned(),
            links: Vec::new(),
        },
    );
    let call = json!({
        "function": {
            "name": "read_url",
            "arguments": json!({"url": url}).to_string(),
        }
    });

    let output = run_tool_call(&call, &ctx, &mut state).await;

    assert_eq!(output, page_text);
    assert_eq!(state.read_url_calls, 1);
    assert!(state.research.attachments.is_empty());
    assert_eq!(fetcher.calls(), 0);
}

/// # Panics
///
/// Panics when a duplicate URL is downloaded twice.
#[tokio::test]
async fn duplicate_url_is_not_downloaded_twice() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let mut chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    let fetcher = Arc::new(MockAttachmentFetcher::new());
    fetcher.push(Ok(image("/cat.png")));
    let shared_fetcher: Arc<dyn AttachmentFetcher> = Arc::<MockAttachmentFetcher>::clone(&fetcher);
    chat.attachment_fetcher = shared_fetcher;
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = context(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    let first = attachment("https://files.example.com/cat.png", "cat.png");

    let output = queue(&ctx, &mut state, first.clone(), 3).await;
    assert_eq!(
        output,
        "картинка cat.png готова к отправке. Доставка в Telegram ещё не подтверждена. Не говори, что картинка уже отправлена."
    );
    let prepared = state.research.attachments[0]
        .prepared
        .as_ref()
        .expect("prepared image");
    let _guard = FileGuard(prepared.path.clone());

    let duplicate = queue(&ctx, &mut state, first, 1).await;

    assert_eq!(
        duplicate,
        "картинка cat.png уже в очереди на отправку. Доставка в Telegram ещё не подтверждена. Не говори, что картинка уже отправлена."
    );
    assert_eq!(fetcher.calls(), 1, "the duplicate must not be downloaded");
    assert_eq!(state.research.attachments.len(), 1);
}

/// # Panics
///
/// Panics when a full budget still downloads the file.
#[tokio::test]
async fn a_full_attachment_budget_skips_the_download() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let mut chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    let fetcher = Arc::new(MockAttachmentFetcher::new());
    fetcher.push(Ok(Fetched {
        body: jpeg(),
        content_type: "image/jpeg".to_owned(),
        host: Some("files.example.com".to_owned()),
        path: Some("/cat.jpg".to_owned()),
    }));
    let shared_fetcher: Arc<dyn AttachmentFetcher> = Arc::<MockAttachmentFetcher>::clone(&fetcher);
    chat.attachment_fetcher = shared_fetcher;
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = context(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);

    let output = queue(
        &ctx,
        &mut state,
        attachment("https://files.example.com/cat.png", "cat.png"),
        0,
    )
    .await;

    assert_eq!(output, "лимит вложений на ответ");
    assert_eq!(state.research.attachments, Vec::<ResearchAttachment>::new());
    assert_eq!(fetcher.calls(), 0, "a full queue must not download");
}

/// # Panics
///
/// Panics when the 429 answer is queued or reported differently.
#[tokio::test]
async fn a_429_is_reported_without_queueing() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let mut chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    let fetcher = Arc::new(MockAttachmentFetcher::new());
    fetcher.push(Err(FetchError {
        category: FetchCategory::Http,
        status: Some(429),
        host: Some("files.example.com".to_owned()),
        path: Some("/cat.png".to_owned()),
        message: "хост ответил HTTP 429".to_owned(),
        retry_after: None,
    }));
    let shared_fetcher: Arc<dyn AttachmentFetcher> = Arc::<MockAttachmentFetcher>::clone(&fetcher);
    chat.attachment_fetcher = shared_fetcher;
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = context(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);

    let output = queue(
        &ctx,
        &mut state,
        attachment("https://files.example.com/cat.png", "cat.png"),
        3,
    )
    .await;

    assert!(
        output.contains("не отправлено: сайт ограничил запросы"),
        "{output}"
    );
    assert_eq!(state.research.attachments, Vec::<ResearchAttachment>::new());
    assert_eq!(fetcher.calls(), 1);
}

/// # Panics
///
/// Panics when the photo kind is misclassified.
#[test]
fn photo_attachment_is_recognised_by_kind() {
    assert_eq!(
        attachment("https://files.example.com/cat.png", "cat.png").kind(),
        MediaKind::Photo
    );
}

/// # Panics
///
/// Panics when the page preview is labelled or described differently.
#[tokio::test]
async fn a_page_preview_is_labelled_and_described() {
    let server = test_support::mock_server(vec![
        r#"{"choices":[{"message":{"role":"assistant","content":"карточка репозитория labi-le/nixos"}}]}"#
            .to_owned(),
    ])
    .await;
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let mut chat = ChatConfig::new(
        server.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    let fetcher = Arc::new(MockAttachmentFetcher::new());
    fetcher.push(Ok(Fetched {
        body: br#"<!doctype html><html><head>
            <meta property="og:image" content="https://github.com/preview.png">
            </head></html>"#
            .to_vec(),
        content_type: "text/html; charset=utf-8".to_owned(),
        host: Some("github.com".to_owned()),
        path: Some("/labi-le/nixos/blob/main/assets/wallpaper.jpg".to_owned()),
    }));
    fetcher.push(Ok(Fetched {
        body: png(),
        content_type: "image/png".to_owned(),
        host: Some("github.com".to_owned()),
        path: Some("/preview.png".to_owned()),
    }));
    let shared_fetcher: Arc<dyn AttachmentFetcher> = Arc::<MockAttachmentFetcher>::clone(&fetcher);
    chat.attachment_fetcher = shared_fetcher;
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = context(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);

    let output = queue(
        &ctx,
        &mut state,
        attachment(
            "https://github.com/labi-le/nixos/blob/main/assets/wallpaper.jpg",
            "wallpaper.jpg",
        ),
        3,
    )
    .await;

    assert_eq!(
        output,
        "картинка preview-wallpaper.png готова к отправке, но это превью страницы, а не сам файл по ссылке. Доставка в Telegram ещё не подтверждена. Не говори, что картинка уже отправлена.\nна картинке: карточка репозитория labi-le/nixos"
    );
    let duplicate = queue(
        &ctx,
        &mut state,
        attachment(
            "https://github.com/labi-le/nixos/blob/main/assets/wallpaper.jpg",
            "wallpaper.jpg",
        ),
        3,
    )
    .await;
    assert_eq!(
        duplicate,
        "картинка preview-wallpaper.png уже в очереди на отправку. Доставка в Telegram ещё не подтверждена. Не говори, что картинка уже отправлена."
    );
    let prepared = state.research.attachments[0]
        .prepared
        .as_ref()
        .expect("prepared preview");
    let _guard = FileGuard(prepared.path.clone());
    assert_eq!(prepared.origin, attachment_image::AttachmentOrigin::Page);
    assert_eq!(
        prepared.display_name("wallpaper.jpg"),
        "preview-wallpaper.png"
    );
    server.task.abort();
}

/// # Panics
///
/// Panics when an exhausted budget still touches the network.
#[tokio::test]
async fn an_exhausted_turn_budget_does_not_touch_the_network() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let mut chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    let fetcher = Arc::new(MockAttachmentFetcher::new());
    fetcher.push(Ok(image("/cat.png")));
    let shared_fetcher: Arc<dyn AttachmentFetcher> = Arc::<MockAttachmentFetcher>::clone(&fetcher);
    chat.attachment_fetcher = shared_fetcher;
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = context(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    state.attachment_budget = Some(Duration::ZERO);

    let output = queue(
        &ctx,
        &mut state,
        attachment("https://files.example.com/cat.png", "cat.png"),
        3,
    )
    .await;

    assert!(output.contains("лимит времени на вложения"), "{output}");
    assert_eq!(fetcher.calls(), 0);
    assert_eq!(state.research.attachments, Vec::<ResearchAttachment>::new());
}

/// # Panics
///
/// Panics when cleanup leaves the prepared file behind.
#[tokio::test]
async fn cleanup_prepared_removes_a_file_left_by_a_failed_turn() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("attach-test.png");
    fs::write(&path, png()).unwrap();
    let mut state = ToolState::new(false, false);
    state.research.attachments.push(ResearchAttachment {
        url: "https://files.example.com/cat.png".to_owned(),
        filename: "cat.png".to_owned(),
        prepared: Some(attachment_image::PreparedAttachment {
            path: path.clone(),
            kind: MediaKind::Photo,
            filename: "attach-test.png".to_owned(),
            host: Some("files.example.com".to_owned()),
            url_path: Some("/cat.png".to_owned()),
            bytes: u64::try_from(png().len()).unwrap_or(u64::MAX),
            origin: attachment_image::AttachmentOrigin::Direct,
        }),
    });

    state.cleanup_prepared().await;

    assert!(!path.exists(), "the prepared file must be removed");
    assert_eq!(state.research.attachments, Vec::<ResearchAttachment>::new());
}

/// # Panics
///
/// Panics when an invalid photo URL creates a progress stub or fetches.
#[tokio::test]
async fn invalid_photo_url_does_not_publish_a_progress_stub() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let mut chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    let fetcher = Arc::new(MockAttachmentFetcher::new());
    let shared_fetcher: Arc<dyn AttachmentFetcher> = Arc::<MockAttachmentFetcher>::clone(&fetcher);
    chat.attachment_fetcher = shared_fetcher;
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let api = FeatureApi::new().await;
    let progress = TurnProgress::new(api.bot.clone(), ChatId(-920_045), MessageId(115), None);
    let mut ctx = context(&chat, &pool, &stickers, &catalog);
    ctx.progress = Some(&progress);
    let mut state = ToolState::new(false, false);

    let output = queue(
        &ctx,
        &mut state,
        attachment("http://127.0.0.1/x.png", "x.png"),
        3,
    )
    .await;

    assert!(
        output.contains("не отправлено: локальные и служебные адреса запрещены"),
        "{output}"
    );
    assert_eq!(fetcher.calls(), 0);
    assert_eq!(progress.message_id().await, None);
    assert!(api.snapshot().await.is_empty());
    assert_eq!(state.research.attachments, Vec::<ResearchAttachment>::new());
}

/// # Panics
///
/// Panics when the download phase is missing, split across messages, or shown
/// for a rejected download.
#[tokio::test]
async fn photo_progress_publishes_download_phase_on_one_stub() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let mut chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    let fetcher = Arc::new(MockAttachmentFetcher::new());
    fetcher.push(Ok(image("/cat.png")));
    let shared_fetcher: Arc<dyn AttachmentFetcher> = Arc::<MockAttachmentFetcher>::clone(&fetcher);
    chat.attachment_fetcher = shared_fetcher;
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let api = FeatureApi::new().await;
    let progress = TurnProgress::new(api.bot.clone(), ChatId(-920_043), MessageId(113), None);
    let mut ctx = context(&chat, &pool, &stickers, &catalog);
    ctx.progress = Some(&progress);
    let mut state = ToolState::new(false, false);

    let output = queue(
        &ctx,
        &mut state,
        attachment("https://files.example.com/cat.png", "cat.png"),
        3,
    )
    .await;
    assert_eq!(
        output,
        "картинка cat.png готова к отправке. Доставка в Telegram ещё не подтверждена. Не говори, что картинка уже отправлена."
    );
    let prepared = state.research.attachments[0]
        .prepared
        .as_ref()
        .expect("prepared image");
    let _guard = FileGuard(prepared.path.clone());
    let stub = progress.message_id().await.expect("stub message id");
    let requests = api.snapshot().await;
    let sends = requests
        .iter()
        .filter(|request| request.method == "sendmessage")
        .count();
    assert_eq!(sends, 1, "{requests:?}");
    let edit = requests
        .iter()
        .find(|request| request.method == "editmessagetext")
        .expect("download phase edit");
    assert_eq!(
        edit.fields["text"],
        json!("🖼 Скачиваю изображение с files.example.com")
    );
    assert_eq!(edit.fields["message_id"], json!(stub.0));

    api.clear().await;
    let rejected = TurnProgress::new(api.bot.clone(), ChatId(-920_044), MessageId(114), None);
    let mut rejected_ctx = context(&chat, &pool, &stickers, &catalog);
    rejected_ctx.progress = Some(&rejected);
    let mut empty_state = ToolState::new(false, false);
    let limit = queue(
        &rejected_ctx,
        &mut empty_state,
        attachment("https://files.example.com/other.png", "other.png"),
        0,
    )
    .await;
    assert_eq!(limit, "лимит вложений на ответ");
    assert_eq!(rejected.message_id().await, None);
    assert!(api.snapshot().await.is_empty());
}
