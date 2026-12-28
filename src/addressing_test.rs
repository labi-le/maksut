use crate::addressing::{
    AddressKind, BotMention, ReplyTarget, address_kind, addresses_other_participant,
    classify_bot_mention, explicit_mention, explicit_sticker_request, is_bare_bot_name,
    named_content_left, reply_to_bot, vocative_bot_address,
};
use crate::chat_style::resolve_addressed_chat;
use crate::feature_support::feature_message;
use crate::sticker_intent::classify_sticker_request;
use teloxide::types::Message;

/// # Panics
///
/// Panics when the embedded JSON fixture no longer deserialises into a message.
fn message(chat_type: &str, text: &str) -> Message {
    serde_json::from_value(serde_json::json!({
        "message_id": 1,
        "date": 1_700_000_000,
        "chat": { "id": 7, "type": chat_type },
        "text": text
    }))
    .unwrap()
}
/// # Panics
///
/// Panics when a name-only prompt is treated as content.
#[test]
fn bare_name_has_no_content() {
    assert!(!named_content_left("максут", "MyBot"));
    assert!(!named_content_left("  Максут! ", "MyBot"));
    assert!(!named_content_left("maksut", "MyBot"));
    assert!(!named_content_left("максут ?", "MyBot"));
    assert!(!named_content_left("максут, ...", "MyBot"));
}

/// # Panics
///
/// Panics when a stretched name cannot be matched.
#[test]
fn stretched_name_is_a_wake_word() {
    assert!(is_bare_bot_name("максууууут", "MyBot"));
    assert!(is_bare_bot_name("Максууууут!", "MyBot"));
    assert!(!is_bare_bot_name("максут, что нового?", "MyBot"));
    assert!(named_content_left("максууууут, что нового?", "MyBot"));
    assert_eq!(
        kind("supergroup", "максууууут что нового?"),
        AddressKind::Named
    );
    assert!(is_bare_bot_name("mybot", "MyBooot"));
    assert!(named_content_left("mybot, what?", "MyBooot"));
    assert!(vocative_bot_address("mybot, what?", "MyBooot"));
    assert_eq!(
        address_kind(
            &message("supergroup", "mybot, what?"),
            "mybot, what?",
            "MyBooot"
        ),
        AddressKind::Named
    );
}

/// # Panics
///
/// Panics when a name followed by text stops counting as addressed.
#[test]
fn name_with_text_counts_as_addressed() {
    assert!(named_content_left("максут, что нового?", "MyBot"));
    assert!(named_content_left("Maksut привет", "MyBot"));
    assert!(!named_content_left("почему игорёк молчит", "MyBot"));
}

/// # Panics
///
/// Panics when a mention is matched as part of a longer word.
#[test]
fn mention_must_be_the_whole_word() {
    assert!(explicit_mention("@MyBot привет", "MyBot"));
    assert!(explicit_mention("привет @mybot!", "MyBot"));
    assert!(!explicit_mention("@MyBot_extra привет", "MyBot"));
    assert!(!explicit_mention("x@MyBot.ru", "MyBot"));
    assert!(!explicit_mention("привет", "MyBot"));
}

fn kind(chat_type: &str, text: &str) -> AddressKind {
    address_kind(&message(chat_type, text), text, "MyBot")
}

/// # Panics
///
/// Panics when a fixture cannot be deserialised or a classification differs.
#[test]
fn classifier_matches_prompt_addressing() {
    assert_eq!(kind("supergroup", "максут"), AddressKind::None);
    assert_eq!(kind("supergroup", "максут ?"), AddressKind::None);
    assert_eq!(
        kind("supergroup", "максут, что нового?"),
        AddressKind::Named
    );
    assert_eq!(kind("supergroup", "@MyBot привет"), AddressKind::Explicit);
    assert_eq!(kind("supergroup", "@MyBot"), AddressKind::None);
    assert_eq!(kind("private", "привет"), AddressKind::Explicit);
}

/// # Panics
///
/// Panics when a bare mention is classified as explicit.
#[test]
fn bare_mention_is_not_explicit() {
    assert!(!explicit_mention("@MyBot", "MyBot"));
    assert!(explicit_mention("@MyBot что нового", "MyBot"));
}

/// # Panics
///
/// Panics when a fixture cannot be deserialised or a reply is misaddressed.
#[test]
fn reply_to_bot_media_post_is_not_addressed_to_bot() {
    let mut reply_msg = feature_message(-1_002_045_081_420, 1, Some("video"), "v1");
    reply_msg["from"] = serde_json::json!({
        "id": 8_399_828_471_i64,
        "is_bot": true,
        "first_name": "Maksut",
        "username": "MyBot"
    });
    reply_msg["caption"] = serde_json::json!("Делаем это вместе\nОт Андрей\nСсылка");
    let reply_to_video: Message = serde_json::from_value(serde_json::json!({
        "message_id": 218_897_i32,
        "date": 1_700_000_100_i32,
        "chat": { "id": -1_002_045_081_420_i64, "type": "supergroup" },
        "from": { "id": 280_584_660_i32, "is_bot": false, "first_name": "Вадик" },
        "text": "почему у него МакБук изогнутый",
        "reply_to_message": reply_msg
    }))
    .unwrap();
    assert!(!reply_to_bot(&reply_to_video, "MyBot"));
    assert_eq!(
        address_kind(&reply_to_video, "почему у него МакБук изогнутый", "MyBot"),
        AddressKind::None
    );
    assert_eq!(
        address_kind(
            &reply_to_video,
            "максут почему у него МакБук изогнутый",
            "MyBot"
        ),
        AddressKind::Named
    );
    assert_eq!(
        address_kind(&reply_to_video, "это Максут", "MyBot"),
        AddressKind::None,
        "third-person 'это Максут' reply to another user must not address the bot"
    );
    assert_eq!(
        address_kind(&reply_to_video, "опять максут акции обрушил", "MyBot"),
        AddressKind::None,
        "third-person mid-sentence mention in reply to another user must not address the bot"
    );
    assert_eq!(
        address_kind(&reply_to_video, "у максута спроси", "MyBot"),
        AddressKind::None,
        "oblique case mention in reply to another user must not address the bot"
    );
    assert!(
        resolve_addressed_chat(&reply_to_video, "это Максут", "MyBot", false)
            .0
            .is_none()
    );
    assert_eq!(
        resolve_addressed_chat(
            &reply_to_video,
            "максут почему у него МакБук изогнутый",
            "MyBot",
            false
        )
        .0,
        Some(("почему у него МакБук изогнутый".to_owned(), false))
    );
    let dm_reply_to_media: Message = serde_json::from_value(serde_json::json!({
        "message_id": 218_900_i32,
        "date": 1_700_000_180_i32,
        "chat": { "id": 395_448_554_i64, "type": "private" },
        "from": { "id": 395_448_554_i64, "is_bot": false, "first_name": "Денис" },
        "text": "а где звук?",
        "reply_to_message": reply_msg
    }))
    .unwrap();
    assert_eq!(
        resolve_addressed_chat(&dm_reply_to_media, "а где звук?", "MyBot", true).0,
        Some(("а где звук?".to_owned(), false)),
        "private chat replies to non-bot/media messages must stay addressed with their full text"
    );

    let reply_to_text: Message = serde_json::from_value(serde_json::json!({
        "message_id": 218_899_i32,
        "date": 1_700_000_200_i32,
        "chat": { "id": -1_002_045_081_420_i64, "type": "supergroup" },
        "from": { "id": 280_584_660_i32, "is_bot": false, "first_name": "Вадик" },
        "text": "а щас",
        "reply_to_message": {
            "message_id": 218_898_i32,
            "date": 1_700_000_150_i32,
            "chat": { "id": -1_002_045_081_420_i64, "type": "supergroup" },
            "from": { "id": 8_399_828_471_i64, "is_bot": true, "first_name": "Maksut", "username": "MyBot" },
            "text": "обычный ответ бота"
        }
    }))
    .unwrap();
    assert!(reply_to_bot(&reply_to_text, "MyBot"));
    assert_eq!(
        address_kind(&reply_to_text, "а щас", "MyBot"),
        AddressKind::Explicit
    );
}

/// # Panics
///
/// Panics when a message fixture cannot be deserialised or classified.
#[test]
fn third_person_name_mentions_are_not_direct_addresses() {
    for text in [
        "Максут опять выдумал",
        "в общем-то максут всю идею рассказал",
        "бля через максута можно скачать больше чем через тикток",
    ] {
        assert_eq!(kind("supergroup", text), AddressKind::None, "{text}");
        assert!(classify_bot_mention(text, "MyBot").is_any(), "{text}");
    }
    for text in [
        "максут, что нового?",
        "Максут что такое Rust",
        "максут почему у него МакБук изогнутый",
    ] {
        assert_eq!(kind("supergroup", text), AddressKind::Named, "{text}");
    }
    let peer_reply: Message = serde_json::from_value(serde_json::json!({
        "message_id": 10_i32,
        "date": 1_700_000_100_i32,
        "chat": { "id": -1_002_045_081_420_i64, "type": "supergroup" },
        "from": { "id": 280_584_660_i32, "is_bot": false, "first_name": "Вадик" },
        "text": "еба идея максут раз в день вечером присылай короткие уроки по эсперанто",
        "reply_to_message": {
            "message_id": 9_i32,
            "date": 1_700_000_090_i32,
            "chat": { "id": -1_002_045_081_420_i64, "type": "supergroup" },
            "from": { "id": 28_i32, "is_bot": false, "first_name": "Андрей" },
            "text": "идея"
        }
    }))
    .unwrap();
    let text = "еба идея максут раз в день вечером присылай короткие уроки по эсперанто";
    assert!(classify_bot_mention(text, "MyBot").is_any());
    assert_eq!(
        address_kind(&peer_reply, text, "MyBot"),
        AddressKind::None,
        "a mid-sentence name stays a semantic candidate for the router"
    );
}

/// # Panics
///
/// Panics when a peer vocative or discourse marker is classified wrongly.
#[test]
fn peer_vocatives_are_general_but_discourse_markers_are_not() {
    assert!(addresses_other_participant(
        "Костя, а нахуя ты открепил смешное сообщение которое я закрепил?",
        true
    ));
    assert!(addresses_other_participant(
        "Роман, а твой бот при чем?",
        true
    ));
    assert!(addresses_other_participant(
        "Костя, удаляй этого бота",
        false
    ));
    assert!(!addresses_other_participant("Хорошо, ты понял?", true));
    assert!(!addresses_other_participant(
        "Слушай, а что думаешь про видеокарты?",
        true
    ));
    assert!(!addresses_other_participant(
        "смотри, а это работает?",
        true
    ));
    assert!(!addresses_other_participant("Максут, проверь логи", false));
    assert!(!addresses_other_participant(
        "он опять что-то выдумал",
        false
    ));
    assert!(addresses_other_participant("@vasya посмотри", false));
    assert!(addresses_other_participant("посмотри, @vasya", false));
    assert!(!addresses_other_participant(
        "посмотри профиль @vasya",
        false
    ));
    assert!(!addresses_other_participant(
        "посмотри @vasya профиль",
        true
    ));
    assert!(!addresses_other_participant("просто @vasya", true));
    assert!(!addresses_other_participant("ты где, андрей?", true));
}

/// # Panics
///
/// Panics when a comma-delimited bot vocative or a real peer vocative is missed.
#[test]
fn comma_delimited_bot_vocative_is_direct_not_peer() {
    for text in [
        "Нет, Максут, продолжай: сколько будет 19 плюс 17? Только число.",
        "Нет, максут, продолжай сколько будет 19 плюс 17",
        "Ладно, Максутик, проверь это",
        "Слушай, максутка, а что там?",
    ] {
        assert_eq!(kind("supergroup", text), AddressKind::Named, "{text}");
        assert!(!addresses_other_participant(text, true), "{text}");
    }
    for text in ["Роман, а твой бот при чем?", "Вадик, Максут снова ошибся?"]
    {
        assert_eq!(kind("supergroup", text), AddressKind::None, "{text}");
        assert!(addresses_other_participant(text, true), "{text}");
    }
    assert_eq!(kind("supergroup", "Нет, а что дальше?"), AddressKind::None);
    assert!(!addresses_other_participant("Нет, а что дальше?", true));
    assert_eq!(
        kind("supergroup", "Нет, Максута, спроси"),
        AddressKind::None
    );
}

/// # Panics
///
/// Panics when mention or reply-target classification loses a distinction.
#[test]
fn mention_and_reply_target_enums_classify_once() {
    assert_eq!(
        classify_bot_mention("Максут опять выдумал", "MyBot"),
        BotMention::Edge
    );
    assert_eq!(
        classify_bot_mention("в общем-то максут всю идею рассказал", "MyBot"),
        BotMention::Middle
    );
    assert_eq!(
        classify_bot_mention("через максута можно скачать", "MyBot"),
        BotMention::Oblique
    );
    assert_eq!(
        classify_bot_mention("просто текст", "MyBot"),
        BotMention::None
    );
    let target = |from: serde_json::Value, reply: Option<serde_json::Value>| {
        let mut value = serde_json::json!({
            "message_id": 1,
            "date": 1_700_000_000,
            "chat": { "id": -7, "type": "supergroup" },
            "from": from,
            "text": "а что там?"
        });
        if let Some(reply) = reply {
            value["reply_to_message"] = reply;
        }
        let message: Message = serde_json::from_value(value).unwrap();
        ReplyTarget::classify(&message, "MyBot")
    };
    let human = serde_json::json!({"id": 28, "is_bot": false, "first_name": "Вадик"});
    let bot = serde_json::json!({
        "id": 8, "is_bot": true, "first_name": "Maksut", "username": "MyBot"
    });
    let reply = |from: serde_json::Value| {
        serde_json::json!({
            "message_id": 2,
            "date": 1_700_000_000,
            "chat": { "id": -7, "type": "supergroup" },
            "from": from,
            "text": "старое"
        })
    };
    assert_eq!(target(human.clone(), None), ReplyTarget::None);
    assert_eq!(target(human.clone(), Some(reply(bot))), ReplyTarget::Bot);
    assert_eq!(
        target(human.clone(), Some(reply(human))),
        ReplyTarget::Other
    );
}

/// # Panics
///
/// Panics when a vocative imperative or oblique bot-name form is misread.
#[test]
fn bot_vocative_is_nominative_and_keeps_imperatives() {
    for text in [
        "Максут пришли фото",
        "Максут скинь стикер",
        "Максут удали это",
    ] {
        assert!(
            vocative_bot_address(text, "MyBot"),
            "imperative address: {text}"
        );
    }
    assert!(!vocative_bot_address("Максут опять выдумал факты", "MyBot"));
    assert!(!vocative_bot_address("спроси у максута", "MyBot"));
}

/// # Panics
///
/// Panics when a sticker-only request or a mixed request is misclassified.
#[test]
fn sticker_only_request_separates_pure_sticker_asks_from_mixed_asks() {
    for text in [
        "найди какое-то его сообщение и ответь ему на него стикером \"иди нахуй\"",
        "отправь именно ему стикер",
        "скинь стикер",
        "Максут, скинь стикер",
        "скинь стикер без текста",
    ] {
        assert!(explicit_sticker_request(text), "{text}");
        assert!(classify_sticker_request(text).is_only(), "{text}");
    }
    for text in [
        "ответь стикером",
        "просто стикер",
        "только стикер",
        "Максут, просто стикер",
    ] {
        assert!(!explicit_sticker_request(text), "{text}");
        assert!(classify_sticker_request(text).is_only(), "{text}");
    }
    for text in [
        "найди стикерпак",
        "найди пакет",
        "покажи девушку",
        "давай гачимучи",
        "не шли стикер",
    ] {
        assert!(explicit_sticker_request(text), "{text}");
        assert!(!classify_sticker_request(text).is_only(), "{text}");
    }
    for text in [
        "скинь грустного кота",
        "скинь стикер и объясни его сообщение",
        "скинь стикер и объясни",
        "найди сообщение и перескажи историю",
        "скинь стикер и расскажи анекдот",
        "скинь стикер, что там по погоде",
        "скинь стикер и скажи который час?",
        "что значит [стикер отправлен]?",
        "фу",
    ] {
        assert!(!classify_sticker_request(text).is_only(), "{text}");
    }
}

/// # Panics
///
/// Panics when third-party sticker target intent is missed or over-detected.
#[test]
fn sticker_target_request_detects_third_party_targets() {
    for text in [
        "найди его сообщение и ответь на него стикером \"иди нахуй\"",
        "отправь именно ему стикер",
        "ответь стикером на его сообщение",
        "ответь ему стикером",
    ] {
        assert!(classify_sticker_request(text).has_target(), "{text}");
    }
    for text in [
        "скинь стикер",
        "скинь стикер мне",
        "ответь стикером",
        "скинь стикер и объясни его сообщение",
        "скинь стикер про него",
        "скинь стикер с ним",
    ] {
        assert!(!classify_sticker_request(text).has_target(), "{text}");
    }
}

/// # Panics
///
/// Panics when search or selection workflow clauses distort sticker-only intent.
#[test]
fn sticker_only_request_handles_search_and_selection_workflow() {
    let live = "Максут, сначала через chat_search найди у @zoraon за 21 ноября «покажи что ты ему покажешь», выбери оригинал через select_reply_target и ответь ему только стикером без текста";
    assert!(explicit_sticker_request(live));
    for text in [
        live,
        "Максут, найди у @user за 21 ноября «покажи ...», выбери оригинал через select_reply_target и ответь только стикером без текста",
        "через chat_search поищи у @user за 21.11.2025 «...», выбери оригинал и отправь стикер",
        "найди сообщение @user за 21 ноября, выбери через select_reply_target и ответь стикером",
        "поищи у user за ноябрь то сообщение и отправь стикер",
        "найди «...» и отправь стикер",
        "выбери оригинал через select_reply_target и скинь стикер",
    ] {
        let intent = classify_sticker_request(text);
        assert!(intent.is_only(), "{text}");
        assert!(intent.has_target(), "{text}");
    }
    for text in [
        "найди у @user за 21 ноября «...», выбери оригинал и ответь стикером, но объясни почему",
        "через chat_search найди сообщение за 21 ноября и перескажи его",
        "найди у @user за 21 ноября «...» и объясни что там написано",
        "выбери оригинал через select_reply_target и расскажи анекдот",
        "найди у @user за 21 ноября «...», выбери оригинал и ответь стикером. Потом проверь логи",
    ] {
        assert!(!classify_sticker_request(text).is_only(), "{text}");
    }
    let sticker_search = classify_sticker_request("найди стикер с котом за 21 ноября");
    assert!(sticker_search.is_only());
    assert!(!sticker_search.has_target());
    for text in [
        "просто стикер",
        "только стикер",
        "скинь стикер",
        "Максут, скинь стикер",
        "скинь стикер без текста",
        "ответь стикером",
        "Максут, просто стикер",
    ] {
        assert!(classify_sticker_request(text).is_bare(), "{text}");
    }
    for text in [
        live,
        "скинь стикер ему",
        "скинь стикер Вадику",
        "скинь стикер про него",
        "найди стикер с котом за 21 ноября",
        "скинь стикер и объясни",
        "скинь стикер, что там по погоде",
    ] {
        assert!(!classify_sticker_request(text).is_bare(), "{text}");
    }
}
