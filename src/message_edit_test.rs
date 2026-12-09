use crate::feature_support::FeatureApi;
use crate::*;
use serde_json::json;

#[tokio::test]
/// # Panics
///
/// Panics when the stub server does not receive the expected edit request.
async fn a_chat_edit_prefers_telegram_html() {
    let api = FeatureApi::new().await;
    let chat = ChatId(-920_001);
    let edited =
        message_edit::edit_chat_chunk(&api.bot, chat, MessageId(7), "**жирный** ответ").await;
    assert!(edited);
    let requests = api.snapshot().await;
    let edit = requests
        .iter()
        .find(|request| request.method == "editmessagetext")
        .expect("editMessageText request");
    assert_eq!(edit.fields["chat_id"], json!(chat.0));
    assert_eq!(edit.fields["message_id"], json!(7_i32));
    assert_eq!(edit.fields["parse_mode"], json!("HTML"));
    assert!(
        edit.fields["text"]
            .as_str()
            .is_some_and(|text| text.contains("<b>жирный</b>")),
        "{}",
        edit.fields["text"]
    );
}

#[tokio::test]
/// # Panics
///
/// Panics when the stub server does not receive the expected edit request.
async fn an_inline_edit_addresses_the_inline_message() {
    let api = FeatureApi::new().await;
    let edited = message_edit::edit_inline_text(&api.bot, "inline-7", "ответ").await;
    assert!(edited);
    let requests = api.snapshot().await;
    let edit = requests
        .iter()
        .find(|request| request.method == "editmessagetext")
        .expect("inline editMessageText request");
    assert_eq!(edit.fields["inline_message_id"], json!("inline-7"));
    assert_eq!(edit.fields["text"], json!("ответ"));
    assert!(
        edit.fields.get("chat_id").is_none(),
        "an inline edit must not address an unknown chat"
    );
}

#[test]
/// # Panics
///
/// Panics when the clamp assertion fails.
fn an_overlong_edit_is_clamped_and_marked() {
    let long = "а".repeat(5000);
    let clamped = message_edit::edit_text(&long);
    assert!(clamped.chars().count() <= 4096);
    assert!(clamped.ends_with('…'), "a cut edit must say it was cut");
    let at_limit = "б".repeat(4096);
    assert_eq!(
        message_edit::edit_text(&at_limit),
        at_limit,
        "a chunk that fits the edit limit must not lose its tail"
    );
    assert_eq!(message_edit::edit_text("короткий ответ"), "короткий ответ");
}
