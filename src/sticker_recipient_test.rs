use crate::sticker_recipient::{Recipient, resolve};
use crate::test_support::*;
use crate::*;

/// Seeds chat author metadata and its per-chat backfill marker.
async fn seed_authors(pool: &SqlitePool, chat_id: i64, authors: &[(i64, &str)], complete: bool) {
    let marker = format!("chat_authors_backfill:chat:{chat_id}");
    let value = if complete { "done" } else { "pending" };
    let _marker: sqlx::sqlite::SqliteQueryResult = sqlx::query(
        "INSERT INTO memory_meta (key, value) VALUES (?, ?) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(marker)
    .bind(value)
    .execute(pool)
    .await
    .unwrap();
    for &(author_id, author_name) in authors {
        record_message(
            pool,
            RecordMessage::new(ChatId(chat_id), author_id, author_name, "user", "seed"),
        )
        .await
        .unwrap();
    }
}

/// Resolves the exact incident and named dative variants.
#[tokio::test]
async fn resolves_named_dative_and_handle() {
    let (_dir, pool) = test_pool().await;
    seed_authors(
        &pool,
        1,
        &[
            (101, "Андрей"),
            (102, "Даня (@danya)"),
            (103, "Артём"),
            (104, "Маша"),
        ],
        true,
    )
    .await;
    let chat = ChatId(1);
    assert_eq!(
        resolve(
            &pool,
            chat,
            0,
            "отправь стикер @danya на его сообщение «покажи ишью» от 21 ноября"
        )
        .await,
        Recipient::Author(102)
    );
    assert_eq!(
        resolve(
            &pool,
            chat,
            0,
            "отправь стикер @danya на сообщение от Андрея"
        )
        .await,
        Recipient::Unclear
    );
    assert_eq!(
        resolve(
            &pool,
            chat,
            0,
            "а @danya на его сообщение отправь стикер няшек"
        )
        .await,
        Recipient::Author(102)
    );
    assert_eq!(
        resolve(
            &pool,
            chat,
            0,
            "найди у @danya за 21 ноября «покажи ишью» и ответь ему стикером"
        )
        .await,
        Recipient::Author(102)
    );
    for prompt in [
        "а андрею на его сообщение отправь стикер няшек",
        "отправь Андрею стикер",
        "отправь стикер Андрею",
        "отправь стикер для Андрея",
    ] {
        assert_eq!(
            resolve(&pool, chat, 0, prompt).await,
            Recipient::Author(101),
            "named dative must resolve: {prompt}"
        );
    }
    assert_eq!(
        resolve(&pool, chat, 0, "отправь стикер Дане").await,
        Recipient::Author(102),
        "Дане must match Даня"
    );
    assert_eq!(
        resolve(&pool, chat, 0, "скинь стикер @danya").await,
        Recipient::Author(102),
        "explicit handle must resolve"
    );
    assert_eq!(
        resolve(&pool, chat, 0, "отправь @Danya стикер").await,
        Recipient::Author(102),
        "handle matching must be case-insensitive"
    );
    assert_eq!(
        resolve(&pool, chat, 0, "отправь Артему стикер").await,
        Recipient::Author(103),
        "ё folding must keep Артём matched"
    );
    assert_eq!(
        resolve(&pool, chat, 0, "отправь Маше стикер").await,
        Recipient::Author(104),
        "feminine dative must resolve"
    );
    assert_eq!(
        resolve(&pool, chat, 0, "отправь стикер про @danya").await,
        Recipient::Unspecified,
        "topic handle must stay unspecified"
    );
    assert_eq!(
        resolve(&pool, chat, 0, "отправь Андрею стикер про @danya").await,
        Recipient::Author(101),
        "topic handle must not replace the named recipient"
    );
    assert_eq!(
        resolve(&pool, chat, 0, "отправь @danya Дане стикер").await,
        Recipient::Author(102),
        "matching handle and name must agree"
    );
    assert_eq!(
        resolve(&pool, chat, 0, "отправь @danya Андрею стикер").await,
        Recipient::Unclear,
        "handle and unambiguous different name must conflict"
    );
    assert_eq!(
        resolve(&pool, chat, 0, "отправь стикер для Андрея и Васи").await,
        Recipient::Unclear,
        "unknown genitive recipient must not select the known one"
    );
    assert_eq!(
        resolve(
            &pool,
            chat,
            0,
            "найди сообщение Андрея и ответь на него стикером"
        )
        .await,
        Recipient::Author(101),
        "explicit message author must constrain the recipient"
    );
}

/// Leaves unnamed, pronoun, topic and quoted requests to native handling.
#[tokio::test]
async fn keeps_unnamed_and_nonrecipient_flows() {
    let (_dir, pool) = test_pool().await;
    seed_authors(&pool, 2, &[(101, "Андрей"), (102, "Кот")], true).await;
    let chat = ChatId(2);
    for prompt in [
        "просто стикер",
        "ему",
        "отправь ему стикер",
        "отправь стикер для него",
        "скинь стикер про Андрея",
        "скинь стикер про «Андрея»",
        "скинь стикер с котом",
        "скинь стикер с Андреем",
        "скинь стикер «Андрею»",
        "скинь стикер \"Андрею\"",
        "скинь стикер «@ghost»",
        "найди стикер",
        "найди его сообщение и ответь ему стикером",
        "скинь стикер без текста",
        "скинь стикер и объясни",
        "пришли стикер с котом",
        "найди стикер с котом",
        "стикер с надписью «привет»",
        "отправь стикер про @ghost",
    ] {
        assert_eq!(
            resolve(&pool, chat, 0, prompt).await,
            Recipient::Unspecified,
            "non-recipient flow must stay unspecified: {prompt}"
        );
    }
}

/// Fails closed for unknown, ambiguous and mixed recipients.
#[tokio::test]
async fn marks_unknown_and_ambiguous_unclear() {
    let (_dir, pool) = test_pool().await;
    seed_authors(
        &pool,
        3,
        &[
            (101, "Андрей"),
            (102, "Даня (@danya)"),
            (201, "Андрей Петров"),
            (202, "Андрей Сидоров"),
        ],
        true,
    )
    .await;
    let chat = ChatId(3);
    for prompt in [
        "отправь Васе стикер",
        "отправь стикер для Васи",
        "отправь стикер для васи",
        "найди сообщение Васи и ответь на него стикером",
        "скинь стикер @ghost",
        "отправь стикер Андрею и Васе",
        "отправь @danya и Андрею стикер",
        "отправь стикер Андрею и Васе и Пете и Маше и Саше",
    ] {
        assert_eq!(
            resolve(&pool, chat, 0, prompt).await,
            Recipient::Unclear,
            "unresolvable recipient must be unclear: {prompt}"
        );
    }
    assert_eq!(
        resolve(&pool, chat, 0, "отправь Андрею стикер").await,
        Recipient::Unclear,
        "duplicate first names must be ambiguous"
    );
    assert_eq!(
        resolve(&pool, chat, 0, "отправь Андрею Петрову стикер").await,
        Recipient::Author(201),
        "full name must disambiguate duplicate first names"
    );
    seed_authors(&pool, 4, &[(301, "Андрей"), (302, "Андрей")], true).await;
    assert_eq!(
        resolve(&pool, ChatId(4), 0, "отправь Андрею стикер").await,
        Recipient::Unclear,
        "duplicate full names must stay ambiguous"
    );
    seed_authors(&pool, 5, &[(301, "Андрей")], true).await;
    seed_authors(&pool, 6, &[], true).await;
    assert_eq!(
        resolve(&pool, ChatId(6), 0, "отправь Андрею стикер").await,
        Recipient::Unclear,
        "authors from another chat must not leak"
    );
}

/// Ignores lowercase sticker descriptions while preserving strict list and comma handling.
#[tokio::test]
async fn ignores_lowercase_sticker_descriptions_and_preserves_strict_lists() {
    let (_dir, pool) = test_pool().await;
    seed_authors(
        &pool,
        8,
        &[(101, "Андрей"), (102, "Даня (@danya)"), (103, "Мария")],
        true,
    )
    .await;
    let chat = ChatId(8);
    for prompt in [
        "Отправь ему стикер сиси",
        "пиши любую хуйню, отправь ему стикер иди нахуй",
        "отправь стикер аниме",
        "отправь стикер котику",
        "отправь васе стикер",
        "отправь стикер васе",
    ] {
        assert_eq!(
            resolve(&pool, chat, 0, prompt).await,
            Recipient::Unspecified,
            "unmatched lowercase word must not block sticker flow: {prompt}"
        );
    }
    assert_eq!(
        resolve(&pool, chat, 0, "отправь стикер марии").await,
        Recipient::Author(103),
        "lowercase known dative name ending in -ии must still resolve"
    );
    assert_eq!(
        resolve(&pool, chat, 0, "отправь стикер Андрею иди").await,
        Recipient::Author(101),
        "unmatched lowercase description must not override a named recipient"
    );
    assert_eq!(
        resolve(&pool, chat, 0, "отправь стикер, Андрею").await,
        Recipient::Author(101),
        "comma between sticker and recipient must still resolve"
    );
    assert_eq!(
        resolve(&pool, chat, 0, "отправь стикер, @danya").await,
        Recipient::Author(102),
        "comma before handle must still resolve"
    );
    for prompt in [
        "отправь стикер Андрею, Васе",
        "отправь стикер для Андрея и васи",
        "отправь стикер Андрею и васе",
    ] {
        assert_eq!(
            resolve(&pool, chat, 0, prompt).await,
            Recipient::Unclear,
            "strict recipient list with unknown second name must fail closed: {prompt}"
        );
    }
}

/// Fails closed only for named recipients when metadata is incomplete.
#[tokio::test]
async fn respects_incomplete_metadata() {
    let (_dir, pool) = test_pool().await;
    seed_authors(&pool, 7, &[(101, "Андрей")], false).await;
    let chat = ChatId(7);
    assert_eq!(
        resolve(&pool, chat, 0, "отправь Андрею стикер").await,
        Recipient::Unclear,
        "named recipient cannot be verified without complete metadata"
    );
    assert_eq!(
        resolve(&pool, chat, 0, "отправь стикер для васи").await,
        Recipient::Unclear,
        "lowercase для recipient cannot be verified without complete metadata"
    );
    assert_eq!(
        resolve(&pool, chat, 0, "скинь стикер @andrey").await,
        Recipient::Unclear,
        "handle recipient cannot be verified without complete metadata"
    );
    assert_eq!(
        resolve(&pool, chat, 0, "просто стикер").await,
        Recipient::Unspecified,
        "unnamed request needs no author metadata"
    );
}
