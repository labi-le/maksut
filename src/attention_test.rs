use crate::addressing::{AddressKind, BotMention, ReplyTarget, address_kind};
use crate::prelude::*;
use crate::router::Decision;
use crate::router_test::{
    JEV, chat_fixture, choice_body, jev_router, resolved_input, routed_message,
};
use crate::test_support::jev_stub;
use core::sync::atomic::Ordering;

/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn comma_delimited_bot_vocative_resumes_after_stop_and_preserves_peers() {
    let chat = chat_fixture();
    let chat_id = ChatId(7);
    let text = "Нет, Максут, продолжай: сколько будет 19 плюс 17? Только число.";
    let message = routed_message(10, 1_700_000_010, 7, Some((28, "Вадик")), text);
    let address = address_kind(&message, text, "MyBot");
    assert_eq!(address, AddressKind::Named);
    assert!(
        !chat
            .attention_status(chat_id, Some(UserId(28)), time::Instant::now())
            .await
            .stop_suppressed
    );
    chat.record_stop_at(chat_id, Some(UserId(28)), time::Instant::now())
        .await;
    assert!(
        chat.attention_status(chat_id, Some(UserId(28)), time::Instant::now())
            .await
            .stop_suppressed
    );
    let stub = jev_stub("200 OK", choice_body("silent", 0.99), Duration::ZERO).await;
    let router = jev_router(&stub, Duration::from_secs(2));
    let input = resolved_input(text, false, address, None);
    let outcome = router.gate_outcome(JEV, &chat, &message, &input).await;
    assert_eq!(outcome.decision, Decision::Reply);
    assert!(!outcome.initiative);
    assert_eq!(stub.requests.load(Ordering::SeqCst), 0);
    assert!(
        !chat
            .attention_status(chat_id, Some(UserId(28)), time::Instant::now())
            .await
            .stop_suppressed,
        "an explicit in-sentence bot vocative resumes immediately after a stop"
    );
    let peer_stub = jev_stub("200 OK", choice_body("reply", 0.99), Duration::ZERO).await;
    let peer_router = jev_router(&peer_stub, Duration::from_secs(2));
    for (id, peer_text) in [
        (11, "Роман, а твой бот при чем?"),
        (12, "Вадик, Максут снова ошибся?"),
    ] {
        let peer_chat = chat_fixture();
        let peer_message = routed_message(
            id,
            1_700_000_000 + i64::from(id),
            7,
            Some((28, "Вадик")),
            peer_text,
        );
        assert_eq!(
            address_kind(&peer_message, peer_text, "MyBot"),
            AddressKind::None,
            "{peer_text}"
        );
        let peer_input = resolved_input(peer_text, false, AddressKind::None, None);
        assert_eq!(
            peer_router
                .gate_outcome(JEV, &peer_chat, &peer_message, &peer_input)
                .await
                .decision,
            Decision::Silent,
            "{peer_text}"
        );
    }
    assert_eq!(peer_stub.requests.load(Ordering::SeqCst), 0);
}

/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn unaddressed_followup_uses_jev_and_secondary_question_stays_wait() {
    let chat = chat_fixture();
    let chat_id = ChatId(7);
    let _: bool = chat.note_reply_after(chat_id, Some(UserId(1)), None).await;
    let stub = jev_stub("200 OK", choice_body("reply", 0.99), Duration::ZERO).await;
    let router = jev_router(&stub, Duration::from_secs(2));
    let active_msg = routed_message(10, 1_700_000_010, 7, Some((1, "Денис")), "а что там?");
    let active = resolved_input("а что там?", true, AddressKind::None, None);
    let outcome = router.gate_outcome(JEV, &chat, &active_msg, &active).await;
    assert_eq!(outcome.decision, Decision::Reply);
    assert!(
        !outcome.initiative,
        "the active speaker's question is solicited"
    );
    assert_eq!(stub.requests.load(Ordering::SeqCst), 1);
    let other_msg = routed_message(11, 1_700_000_011, 7, Some((28, "Вадик")), "а что там?");
    let other = resolved_input("а что там?", true, AddressKind::None, None);
    assert_eq!(
        router
            .gate_outcome(JEV, &chat, &other_msg, &other)
            .await
            .decision,
        Decision::Wait,
        "a secondary speaker's uninvited followup question must not bypass the gate"
    );
    assert_eq!(stub.requests.load(Ordering::SeqCst), 1);
    assert!(chat.followup_active(chat_id).await);
}

/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn named_third_person_mention_is_classified_not_assumed_direct() {
    let chat = chat_fixture();
    let message = routed_message(
        10,
        1_700_000_010,
        7,
        Some((28, "Вадик")),
        "Максут опять выдумал",
    );
    let mut input = resolved_input("Максут опять выдумал", false, AddressKind::None, None);
    input.bot_mention = BotMention::Edge;
    let silent_stub = jev_stub("200 OK", choice_body("silent", 0.99), Duration::ZERO).await;
    let silent_router = jev_router(&silent_stub, Duration::from_secs(2));
    assert_eq!(
        silent_router
            .gate_outcome(JEV, &chat, &message, &input)
            .await
            .decision,
        Decision::Silent
    );
    assert_eq!(silent_stub.requests.load(Ordering::SeqCst), 1);
    let reply_stub = jev_stub("200 OK", choice_body("reply", 0.99), Duration::ZERO).await;
    let reply_router = jev_router(&reply_stub, Duration::from_secs(2));
    let outcome = reply_router
        .gate_outcome(JEV, &chat, &message, &input)
        .await;
    assert_eq!(outcome.decision, Decision::Reply);
    assert!(outcome.initiative);
    let body = reply_stub.bodies.lock().unwrap()[0].clone();
    assert!(body.contains("упоминание бота: да"));
    assert!(body.contains("говорит: Вадик"));
    assert!(!body.contains("[28]"));
    assert!(body.contains("Максут опять выдумал"));
}

/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn post_stop_resume_works_after_another_speaker_opened_a_window() {
    let chat = chat_fixture();
    let chat_id = ChatId(7);
    let now = time::Instant::now();
    let expired = now.checked_sub(Duration::from_secs(61)).unwrap();
    let _: bool = chat.note_reply_after(chat_id, Some(UserId(1)), None).await;
    chat.record_stop_at(chat_id, Some(UserId(28)), expired)
        .await;
    chat.record_stop_at(chat_id, Some(UserId(29)), expired)
        .await;
    let stub = jev_stub("200 OK", choice_body("reply", 0.99), Duration::ZERO).await;
    let router = jev_router(&stub, Duration::from_secs(2));
    let directed_msg = routed_message(
        10,
        1_700_000_010,
        7,
        Some((28, "Вадик")),
        "а можешь всё-таки проверить?",
    );
    let directed_input = resolved_input(
        "а можешь всё-таки проверить?",
        true,
        AddressKind::None,
        None,
    );
    let outcome = router
        .gate_outcome(JEV, &chat, &directed_msg, &directed_input)
        .await;
    assert_eq!(outcome.decision, Decision::Reply);
    assert!(!outcome.initiative);
    assert_eq!(stub.requests.load(Ordering::SeqCst), 0);
    let generic_msg = routed_message(11, 1_700_000_011, 7, Some((29, "Андрей")), "а?");
    let generic_input = resolved_input("а?", true, AddressKind::None, None);
    assert_eq!(
        router
            .gate_outcome(JEV, &chat, &generic_msg, &generic_input)
            .await
            .decision,
        Decision::Wait,
        "a generic question mark is not a clear post-stop request"
    );
    let checed = chat_fixture();
    let checked_chat_id = ChatId(8);
    let now = time::Instant::now();
    let expired = now.checked_sub(Duration::from_secs(61)).unwrap();
    checed
        .record_stop_at(checked_chat_id, Some(UserId(30)), expired)
        .await;
    assert!(
        checed
            .claim_initiative_at(checked_chat_id, Some(UserId(1)), now)
            .await
    );
    let bare_msg = routed_message(12, 1_700_000_012, 8, Some((30, "Павел")), "проверь");
    let bare_input = resolved_input("проверь", false, AddressKind::None, None);
    assert_eq!(
        router
            .gate_outcome(JEV, &checed, &bare_msg, &bare_input)
            .await
            .decision,
        Decision::Silent,
        "a bare imperative does not inherit post-stop forced resumption"
    );
    let forwarded_msg = serde_json::from_value(serde_json::json!({
        "message_id": 13_i32,
        "date": 1_700_000_013_i64,
        "chat": { "id": 8_i64, "type": "supergroup" },
        "from": { "id": 30_i32, "is_bot": false, "first_name": "Павел" },
        "text": "а можешь всё-таки проверить?",
        "forward_origin": {
            "type": "hidden_user",
            "date": 1_700_000_000_i64,
            "sender_user_name": "Лейла"
        }
    }))
    .unwrap();
    let forwarded_input = resolved_input(
        "а можешь всё-таки проверить?",
        false,
        AddressKind::None,
        None,
    );
    let forwarded_outcome = router
        .gate_outcome(JEV, &checed, &forwarded_msg, &forwarded_input)
        .await;
    assert_eq!(
        forwarded_outcome.decision,
        Decision::Silent,
        "a forwarded directed request does not force a post-stop reply"
    );
}

/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn active_followup_commentary_is_metered_but_questions_are_solicited() {
    let chat = chat_fixture();
    let chat_id = ChatId(7);
    let _: bool = chat.note_reply_after(chat_id, Some(UserId(1)), None).await;
    let stub = jev_stub("200 OK", choice_body("reply", 0.99), Duration::ZERO).await;
    let router = jev_router(&stub, Duration::from_secs(2));
    let remark_msg = routed_message(
        10,
        1_700_000_010,
        7,
        Some((1, "Денис")),
        "кстати я вчера посмотрел сериал",
    );
    let remark = resolved_input(
        "кстати я вчера посмотрел сериал",
        true,
        AddressKind::None,
        None,
    );
    let outcome = router.gate_outcome(JEV, &chat, &remark_msg, &remark).await;
    assert_eq!(outcome.decision, Decision::Reply);
    assert!(
        outcome.initiative,
        "unaddressed followup commentary must go through the initiative gate"
    );
    let question_msg = routed_message(
        11,
        1_700_000_011,
        7,
        Some((1, "Денис")),
        "а что там по ценам?",
    );
    let question = resolved_input("а что там по ценам?", true, AddressKind::None, None);
    let asked = router
        .gate_outcome(JEV, &chat, &question_msg, &question)
        .await;
    assert_eq!(asked.decision, Decision::Reply);
    assert!(
        !asked.initiative,
        "an active speaker's substantive question is solicited and ignores initiative cooling"
    );
}

/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn filtered_peer_reply_and_peer_stop_preserve_the_active_window() {
    let chat = chat_fixture();
    let chat_id = ChatId(7);
    let _: bool = chat.note_reply_after(chat_id, Some(UserId(1)), None).await;
    let stub = jev_stub("200 OK", choice_body("reply", 0.99), Duration::ZERO).await;
    let router = jev_router(&stub, Duration::from_secs(2));
    let peer_msg = routed_message(10, 1_700_000_010, 7, Some((28, "Вадик")), "а что там?");
    let mut peer_reply = resolved_input("а что там?", true, AddressKind::None, None);
    peer_reply.reply_target = ReplyTarget::Other;
    assert_eq!(
        router
            .gate_outcome(JEV, &chat, &peer_msg, &peer_reply)
            .await
            .decision,
        Decision::Wait
    );
    assert!(chat.followup_active(chat_id).await);
    let peer_stop = routed_message(11, 1_700_000_011, 7, Some((28, "Вадик")), "завали ебало");
    let mut stop_input = resolved_input("завали ебало", true, AddressKind::None, None);
    stop_input.reply_target = ReplyTarget::Other;
    assert_eq!(
        router
            .gate_outcome(JEV, &chat, &peer_stop, &stop_input)
            .await
            .decision,
        Decision::Wait
    );
    assert!(chat.followup_active(chat_id).await);
    assert!(
        !chat
            .attention_status(chat_id, Some(UserId(28)), time::Instant::now())
            .await
            .stop_suppressed,
        "a peer-directed stop must not suppress its sender"
    );
    assert_eq!(stub.requests.load(Ordering::SeqCst), 0);
}

/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn stop_suppression_expires_and_clear_request_resumes_after_minute() {
    let chat = chat_fixture();
    let chat_id = ChatId(7);
    let now = time::Instant::now();
    let stopped = now.checked_sub(Duration::from_secs(61)).unwrap();
    let _: bool = chat.note_reply_after(chat_id, Some(UserId(1)), None).await;
    chat.record_stop_at(chat_id, Some(UserId(28)), stopped)
        .await;
    assert!(chat.followup_active(chat_id).await);
    let status = chat.attention_status(chat_id, Some(UserId(28)), now).await;
    assert!(!status.stop_suppressed);
    assert!(status.stop_resume_available);
    assert!(
        chat.claim_initiative_at(chat_id, Some(UserId(1)), stopped)
            .await
    );
    let status = chat.attention_status(chat_id, Some(UserId(28)), now).await;
    assert!(status.initiative_cooling);
    let stub = jev_stub("200 OK", choice_body("reply", 0.99), Duration::ZERO).await;
    let router = jev_router(&stub, Duration::from_secs(2));
    let msg = routed_message(
        10,
        1_700_000_010,
        7,
        Some((28, "Вадик")),
        "а можешь всё-таки проверить?",
    );
    let input = resolved_input(
        "а можешь всё-таки проверить?",
        false,
        AddressKind::None,
        None,
    );
    let outcome = router.gate_outcome(JEV, &chat, &msg, &input).await;
    assert_eq!(outcome.decision, Decision::Reply);
    assert!(
        !outcome.initiative,
        "a clear request after the stop minute resumes without counting as initiative"
    );
    assert_eq!(
        stub.requests.load(Ordering::SeqCst),
        0,
        "the post-stop directed request resumes deterministically"
    );
    let personal = routed_message(11, 1_700_000_011, 7, Some((28, "Вадик")), "максут проверь");
    let direct = resolved_input("максут проверь", false, AddressKind::Named, None);
    assert_eq!(
        router
            .gate_outcome(JEV, &chat, &personal, &direct)
            .await
            .decision,
        Decision::Reply
    );

    let recent_stop = now.checked_sub(Duration::from_secs(30)).unwrap();
    chat.record_stop_at(chat_id, Some(UserId(29)), recent_stop)
        .await;
    let blocked_msg = routed_message(
        12,
        1_700_000_012,
        7,
        Some((29, "Андрей")),
        "а можешь всё-таки проверить?",
    );
    let blocked_input = resolved_input(
        "а можешь всё-таки проверить?",
        false,
        AddressKind::None,
        None,
    );
    assert_eq!(
        router
            .gate_outcome(JEV, &chat, &blocked_msg, &blocked_input)
            .await
            .decision,
        Decision::Silent
    );
    let explicit_stop =
        routed_message(13, 1_700_000_013, 7, Some((29, "Андрей")), "максут проверь");
    let explicit_input = resolved_input("максут проверь", false, AddressKind::Named, None);
    assert_eq!(
        router
            .gate_outcome(JEV, &chat, &explicit_stop, &explicit_input)
            .await
            .decision,
        Decision::Reply,
        "an explicit name works immediately even during stop suppression"
    );
    assert!(
        !chat
            .attention_status(chat_id, Some(UserId(29)), time::Instant::now())
            .await
            .stop_suppressed,
        "direct named resumption lifts the speaker's suppression"
    );
    let _: bool = chat.note_reply_after(chat_id, Some(UserId(29)), None).await;
    let followup_msg = routed_message(14, 1_700_000_014, 7, Some((29, "Андрей")), "а что там?");
    let followup_input = resolved_input("а что там?", true, AddressKind::None, None);
    let resumed_followup = router
        .gate_outcome(JEV, &chat, &followup_msg, &followup_input)
        .await;
    assert_eq!(resumed_followup.decision, Decision::Reply);
    assert!(!resumed_followup.initiative);
    let future = now.checked_add(Duration::from_secs(181)).unwrap();
    let expired = chat
        .attention_status(chat_id, Some(UserId(28)), future)
        .await;
    assert!(!expired.initiative_cooling);
    assert!(
        chat.claim_initiative_at(chat_id, Some(UserId(28)), future)
            .await
    );
}

/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn stop_outside_followup_is_recognized_after_unsolicited_intervention() {
    let chat = chat_fixture();
    let chat_id = ChatId(7);
    assert!(
        chat.claim_initiative_at(chat_id, Some(UserId(1)), time::Instant::now())
            .await
    );
    let stub = jev_stub("200 OK", choice_body("reply", 0.99), Duration::ZERO).await;
    let router = jev_router(&stub, Duration::from_secs(2));
    let msg = routed_message(10, 1_700_000_010, 7, Some((28, "Вадик")), "завали ебало");
    let input = resolved_input("завали ебало", false, AddressKind::None, None);
    assert_eq!(
        router.gate_outcome(JEV, &chat, &msg, &input).await.decision,
        Decision::Silent
    );
    assert_eq!(stub.requests.load(Ordering::SeqCst), 0);
    assert!(
        chat.attention_status(chat_id, Some(UserId(28)), time::Instant::now())
            .await
            .stop_suppressed
    );
    let unrelated_chat = chat_fixture();
    let unrelated_msg = routed_message(11, 1_700_000_011, 7, Some((29, "Андрей")), "тише");
    let unrelated = resolved_input("тише", false, AddressKind::None, None);
    assert_eq!(
        router
            .gate_outcome(JEV, &unrelated_chat, &unrelated_msg, &unrelated)
            .await
            .decision,
        Decision::Silent
    );
    assert!(
        !unrelated_chat
            .attention_status(ChatId(7), Some(UserId(29)), time::Instant::now())
            .await
            .stop_suppressed,
        "a standalone stop without bot activity must not suppress a speaker"
    );
}

/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn initiative_gate_is_atomic_and_requested_answers_ignore_it() {
    let chat = chat_fixture();
    let chat_id = ChatId(7);
    let stub = jev_stub(
        "200 OK",
        choice_body("reply", 0.99),
        Duration::from_millis(40),
    )
    .await;
    let router = jev_router(&stub, Duration::from_secs(2));
    let msg = routed_message(
        10,
        1_700_000_010,
        7,
        Some((28, "Вадик")),
        "а что думаешь про видеокарты?",
    );
    let input = resolved_input(
        "а что думаешь про видеокарты?",
        false,
        AddressKind::None,
        None,
    );
    let (first, second) = tokio::join!(
        router.gate_outcome(JEV, &chat, &msg, &input),
        router.gate_outcome(JEV, &chat, &msg, &input)
    );
    let replies = [first, second]
        .iter()
        .filter(|outcome| outcome.decision == Decision::Reply && outcome.initiative)
        .count();
    assert_eq!(replies, 1, "one group intervention per window");
    assert_eq!(
        [first, second]
            .iter()
            .filter(|outcome| outcome.decision == Decision::Silent)
            .count(),
        1
    );
    let requests = stub.requests.load(Ordering::SeqCst);
    assert_eq!(requests, 2);
    let third = router.gate_outcome(JEV, &chat, &msg, &input).await;
    assert_eq!(third.decision, Decision::Silent);
    assert_eq!(
        stub.requests.load(Ordering::SeqCst),
        requests,
        "cooling initiative skips the classifier"
    );
    let direct_msg = routed_message(
        11,
        1_700_000_011,
        7,
        Some((28, "Вадик")),
        "максут, что там?",
    );
    let direct = resolved_input("максут, что там?", false, AddressKind::Named, None);
    let answer = router.gate_outcome(JEV, &chat, &direct_msg, &direct).await;
    assert_eq!(answer.decision, Decision::Reply);
    assert!(!answer.initiative);
    assert_eq!(stub.requests.load(Ordering::SeqCst), requests);
    let _: bool = chat.note_reply_after(chat_id, Some(UserId(1)), None).await;
    let followup_msg = routed_message(12, 1_700_000_012, 7, Some((1, "Денис")), "а что там?");
    let followup_input = resolved_input("а что там?", true, AddressKind::None, None);
    let requested = router
        .gate_outcome(JEV, &chat, &followup_msg, &followup_input)
        .await;
    assert_eq!(requested.decision, Decision::Reply);
    assert!(!requested.initiative);
}

/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn peer_vocatives_do_not_consume_initiative_and_discourse_reaches_jev() {
    let chat = chat_fixture();
    let stub = jev_stub("200 OK", choice_body("reply", 0.99), Duration::ZERO).await;
    let router = jev_router(&stub, Duration::from_secs(2));
    for (id, text) in [
        (
            10,
            "Костя, а нахуя ты открепил смешное сообщение которое я закрепил?",
        ),
        (11, "Роман, а твой бот при чем?"),
    ] {
        let message = routed_message(
            id,
            1_700_000_000 + i64::from(id),
            7,
            Some((28, "Вадик")),
            text,
        );
        let input = resolved_input(text, false, AddressKind::None, None);
        assert_eq!(
            router
                .gate_outcome(JEV, &chat, &message, &input)
                .await
                .decision,
            Decision::Silent,
            "{text}"
        );
    }
    assert_eq!(stub.requests.load(Ordering::SeqCst), 0);
    let criticism = routed_message(
        12,
        1_700_000_020,
        7,
        Some((28, "Вадик")),
        "Максут опять выдумал факты",
    );
    let mut criticism_input =
        resolved_input("Максут опять выдумал факты", false, AddressKind::None, None);
    criticism_input.bot_mention = BotMention::Edge;
    let outcome = router
        .gate_outcome(JEV, &chat, &criticism, &criticism_input)
        .await;
    assert_eq!(outcome.decision, Decision::Reply);
    assert!(
        outcome.initiative,
        "peer vocatives must not consume the group's initiative budget"
    );
    let other_chat = chat_fixture();
    let listen = routed_message(
        20,
        1_700_000_030,
        9,
        Some((28, "Вадик")),
        "Слушай, а что думаешь про видеокарты?",
    );
    let listen_input = resolved_input(
        "Слушай, а что думаешь про видеокарты?",
        false,
        AddressKind::None,
        None,
    );
    assert_eq!(
        router
            .gate_outcome(JEV, &other_chat, &listen, &listen_input)
            .await
            .decision,
        Decision::Reply,
        "a discourse marker is not another participant's name"
    );
}

/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn mid_name_direct_request_replies_when_classifier_is_silent() {
    let chat = chat_fixture();
    let stub = jev_stub("200 OK", choice_body("silent", 0.99), Duration::ZERO).await;
    let router = jev_router(&stub, Duration::from_secs(2));
    let first_text = "идея максут раз в день вечером присылай короткие уроки по эсперанто";
    let first_msg = routed_message(10, 1_700_000_000, 7, Some((1, "Денис")), first_text);
    let mut first = resolved_input(first_text, false, AddressKind::None, None);
    first.bot_mention = BotMention::Middle;
    let outcome = router.gate_outcome(JEV, &chat, &first_msg, &first).await;
    assert_eq!(outcome.decision, Decision::Reply);
    assert!(!outcome.initiative);
    let _: bool = chat
        .note_reply_after(ChatId(7), Some(UserId(1)), None)
        .await;
    let second_text = "нет максут продолжай но в более нежном тоне";
    let second_msg = routed_message(11, 1_700_001_000, 7, Some((28, "Вадик")), second_text);
    let mut second = resolved_input(second_text, true, AddressKind::None, None);
    second.bot_mention = BotMention::Middle;
    let second_outcome = router.gate_outcome(JEV, &chat, &second_msg, &second).await;
    assert_eq!(second_outcome.decision, Decision::Reply);
    assert!(!second_outcome.initiative);
    let chatter_text = "в общем-то максут всю идею рассказал";
    let chatter_msg = routed_message(12, 1_700_002_000, 7, Some((28, "Вадик")), chatter_text);
    let mut chatter = resolved_input(chatter_text, false, AddressKind::None, None);
    chatter.bot_mention = BotMention::Middle;
    assert_eq!(
        router
            .gate_outcome(JEV, &chat, &chatter_msg, &chatter)
            .await
            .decision,
        Decision::Silent,
        "a passing mid-sentence mention stays out even when Jev scripted reply"
    );
    assert_eq!(stub.requests.load(Ordering::SeqCst), 1);
}

/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn third_person_pronoun_needs_recent_bot_context_and_is_classified() {
    let chat = chat_fixture();
    let message = routed_message(
        10,
        1_700_000_000,
        7,
        Some((28, "Вадик")),
        "он опять что-то выдумал",
    );
    let mut input = resolved_input("он опять что-то выдумал", false, AddressKind::None, None);
    let reply_stub = jev_stub("200 OK", choice_body("reply", 0.99), Duration::ZERO).await;
    let reply_router = jev_router(&reply_stub, Duration::from_secs(2));
    input.router_history = "assistant бот: вот факты".into();
    let outcome = reply_router
        .gate_outcome(JEV, &chat, &message, &input)
        .await;
    assert_eq!(outcome.decision, Decision::Reply);
    assert!(outcome.initiative);
    assert_eq!(reply_stub.requests.load(Ordering::SeqCst), 1);
    let silent_stub = jev_stub("200 OK", choice_body("silent", 0.99), Duration::ZERO).await;
    let silent_router = jev_router(&silent_stub, Duration::from_secs(2));
    assert_eq!(
        silent_router
            .gate_outcome(JEV, &chat, &message, &input)
            .await
            .decision,
        Decision::Silent,
        "the classifier decides; pronoun references are not forced to reply"
    );
    let mut no_context = resolved_input("он опять что-то выдумал", false, AddressKind::None, None);
    no_context.router_history = String::new();
    assert_eq!(
        reply_router
            .gate_outcome(JEV, &chat, &message, &no_context)
            .await
            .decision,
        Decision::Silent
    );
    assert_eq!(reply_stub.requests.load(Ordering::SeqCst), 1);
    let peer_message = routed_message(
        11,
        1_700_001_000,
        7,
        Some((28, "Вадик")),
        "Роман, он опять что-то выдумал",
    );
    let mut peer_input = resolved_input(
        "Роман, он опять что-то выдумал",
        false,
        AddressKind::None,
        None,
    );
    peer_input.router_history = "assistant бот: вот факты".into();
    assert_eq!(
        reply_router
            .gate_outcome(JEV, &chat, &peer_message, &peer_input)
            .await
            .decision,
        Decision::Silent,
        "a peer vocative protects an unrelated human exchange"
    );
    assert_eq!(reply_stub.requests.load(Ordering::SeqCst), 1);
}

/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn mid_name_peer_reply_remains_a_semantic_candidate() {
    let chat = chat_fixture();
    let message = routed_message(
        10,
        1_700_000_010,
        7,
        Some((28, "Вадик")),
        "еба идея максут раз в день вечером присылай короткие уроки по эсперанто",
    );
    let mut input = resolved_input(
        "еба идея максут раз в день вечером присылай короткие уроки по эсперанто",
        false,
        AddressKind::None,
        None,
    );
    input.bot_mention = BotMention::Middle;
    input.reply_target = ReplyTarget::Other;
    let reply_stub = jev_stub("200 OK", choice_body("reply", 0.99), Duration::ZERO).await;
    let reply_router = jev_router(&reply_stub, Duration::from_secs(2));
    let outcome = reply_router
        .gate_outcome(JEV, &chat, &message, &input)
        .await;
    assert_eq!(outcome.decision, Decision::Reply);
    assert!(!outcome.initiative);
    let silent_stub = jev_stub("200 OK", choice_body("silent", 0.99), Duration::ZERO).await;
    let silent_router = jev_router(&silent_stub, Duration::from_secs(2));
    let mut chatter = resolved_input(
        "в общем-то максут всю идею рассказал",
        false,
        AddressKind::None,
        None,
    );
    chatter.bot_mention = BotMention::Middle;
    chatter.reply_target = ReplyTarget::Other;
    assert_eq!(
        silent_router
            .gate_outcome(JEV, &chat, &message, &chatter)
            .await
            .decision,
        Decision::Silent
    );
}
