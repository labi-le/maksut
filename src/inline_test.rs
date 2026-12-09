use crate::*;
use teloxide::types::{InlineQueryResult, InputMessageContent};

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn the_article_carries_the_question_verbatim() {
    let question = "погода спб";
    let InlineQueryResult::Article(article) = inline::article(question) else {
        panic!("the inline result must be an article");
    };
    assert_eq!(article.id, "ask");
    assert!(
        article.title.starts_with("Спросить Максута"),
        "{}",
        article.title
    );
    let InputMessageContent::Text(content) = article.input_message_content else {
        panic!("the article must send text");
    };
    assert_eq!(
        content.message_text, question,
        "the sent message is the question the chosen-result handler answers"
    );
}

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn long_questions_keep_the_title_bounded() {
    let question = "очень длинный вопрос ".repeat(20);
    let InlineQueryResult::Article(article) = inline::article(&question) else {
        panic!("the inline result must be an article");
    };
    assert!(
        article.title.chars().count() <= 80,
        "title was {} chars",
        article.title.chars().count()
    );
}

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn the_synthetic_chat_is_stable_negative_and_distinct() {
    let first = inline::inline_chat_id("inline-message-a");
    let again = inline::inline_chat_id("inline-message-a");
    let other = inline::inline_chat_id("inline-message-b");
    assert_eq!(
        first, again,
        "the same inline message must map to one chat id"
    );
    assert_ne!(first, other);
    assert!(
        first.0 < 0,
        "a synthetic chat id must not collide with a real one"
    );
}

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn an_overlong_answer_is_clamped_and_marked() {
    let long = "ответ ".repeat(2000);
    let clamped = inline::clamp_answer(&long);
    assert!(
        clamped.chars().count() <= 3801,
        "clamped to {}",
        clamped.chars().count()
    );
    assert!(clamped.ends_with('…'), "a cut answer must say it was cut");
    let short = "короткий ответ";
    assert_eq!(inline::clamp_answer(short), short);
}
