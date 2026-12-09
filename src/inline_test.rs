use crate::*;
use teloxide::types::{InlineKeyboardButtonKind, InlineQueryResult, InputMessageContent};

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn the_article_carries_the_question_verbatim() {
    let question = "погода спб";
    let InlineQueryResult::Article(article) = inline::article(question, "MyBot") else {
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
    let markup = article
        .reply_markup
        .expect("the result needs a keyboard for inline_message_id");
    let button = markup
        .inline_keyboard
        .iter()
        .flatten()
        .next()
        .expect("one button");
    assert!(
        matches!(&button.kind, InlineKeyboardButtonKind::Url(url) if url.as_str() == "https://t.me/MyBot"),
        "the button must be a plain URL: {:?}",
        button.kind
    );
}

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn long_questions_keep_the_title_bounded() {
    let question = "очень длинный вопрос ".repeat(20);
    let InlineQueryResult::Article(article) = inline::article(&question, "MyBot") else {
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

#[test]
/// # Panics
///
/// Panics when the fallback assertion fails.
fn provider_markup_only_answer_falls_back_to_the_error() {
    let dsml = "<｜｜DSML｜｜ calls>\n<｜｜DSML｜｜ invoke name=\"read_url\">\n</｜｜DSML｜｜ invoke>\n</｜｜DSML｜｜ calls>";
    assert_eq!(
        inline::answer_text(dsml),
        "Не получилось ответить, попробуй ещё раз.",
        "a stripped-to-empty answer must not be sent as an empty edit"
    );
    assert_eq!(
        inline::answer_text(""),
        "Не получилось ответить, попробуй ещё раз."
    );
    assert!(inline::answer_text("обычный ответ").contains("обычный"));
}
