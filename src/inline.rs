use crate::*;
use sha2::{Digest as _, Sha256};
use teloxide::types::{
    InlineQueryResult, InlineQueryResultArticle, InputMessageContent, InputMessageContentText, User,
};

/// Telegram's `editMessageText` limit is 4096 characters; leave room for the
/// ellipsis the clamp appends.
const ANSWER_MAX_CHARS: usize = 3800;
/// Title length shown in the inline result list.
const TITLE_MAX_CHARS: usize = 60;
/// Honest failure text: the inline message has no chat context to explain more.
const ERROR_TEXT: &str = "Не получилось ответить, попробуй ещё раз.";

/// Answers one inline query without touching the model.
///
/// Telegram waits seconds, so the single article result only carries the
/// question; the model runs after the user sends that result (`handle_chosen`).
///
/// # Errors
///
/// Returns the Telegram error when `answerInlineQuery` fails.
pub(crate) async fn handle_query(
    bot: &Bot,
    query: InlineQuery,
    cfg: &Settings,
) -> ResponseResult<()> {
    let allowed = cfg.chat.is_some()
        && inline_access::allowed(&cfg.database, query.from.id, cfg.owner_id).await;
    let question = query.query.trim();
    let results = if allowed && !question.is_empty() {
        vec![article(question)]
    } else {
        Vec::new()
    };
    bot.answer_inline_query(query.id, results)
        .cache_time(0)
        .is_personal(true)
        .await
        .map(|_| ())?;
    Ok(())
}

/// One article result whose sent message is the question itself; the answer
/// later replaces it in place.
pub(crate) fn article(question: &str) -> InlineQueryResult {
    let title = format!(
        "Спросить Максута: {}",
        truncate_text(question, TITLE_MAX_CHARS)
    );
    InlineQueryResult::Article(
        InlineQueryResultArticle::new(
            "ask",
            title,
            InputMessageContent::Text(InputMessageContentText::new(question)),
        )
        .description("Ответ придёт правкой в это же сообщение"),
    )
}

/// Starts the answer for a sent inline result.
///
/// `chosen_inline_result` has no `chat_id` and no `message_id`, only
/// `inline_message_id`, so the bot cannot post into that chat. It edits the
/// chosen message instead, which is what the participant sees as the answer.
pub(crate) async fn handle_chosen(bot: &Bot, chosen: ChosenInlineResult, cfg: &Arc<Settings>) {
    let Some(inline_message_id) = chosen.inline_message_id.clone() else {
        tracing::debug!("inline result without inline_message_id");
        return;
    };
    if !inline_access::allowed(&cfg.database, chosen.from.id, cfg.owner_id).await {
        tracing::info!(user_id = chosen.from.id.0, "inline generation refused");
        return;
    }
    let question = chosen.query.trim().to_owned();
    if question.is_empty() {
        return;
    }
    let Some(chat) = cfg.chat.clone() else {
        return;
    };
    let task_bot = bot.clone();
    let task_cfg = Arc::clone(cfg);
    let user = chosen.from;
    let _detached = tokio::spawn(async move {
        answer(task_bot, task_cfg, chat, user, inline_message_id, question).await;
    });
}

/// Generates one inline answer and edits the chosen message with it.
async fn answer(
    bot: Bot,
    cfg: Arc<Settings>,
    chat: ChatConfig,
    user: User,
    inline_message_id: String,
    question: String,
) {
    let Some(_permit) = chat.acquire().await else {
        return;
    };
    let chat_id = inline_chat_id(&inline_message_id);
    let author = display_author_name(&user);
    record_row(&cfg.database, chat_id, &user, &author, "user", &question).await;
    let started = time::Instant::now();
    match chat
        .one_shot(&chat.system_prompt, &question, config().chat.max_tokens)
        .await
    {
        Ok(completion) => {
            let raw = completion
                .message
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            // Usage survives an empty answer too: the provider billed it.
            UsageSite {
                chat_id,
                user_id: user.id,
                author_name: author.clone(),
            }
            .record(&cfg.database, &chat.model, KIND_CHAT, completion.usage)
            .await;
            let text = if raw.is_empty() {
                ERROR_TEXT.to_owned()
            } else {
                clamp_answer(&style_chat_reply(raw))
            };
            record_row(&cfg.database, chat_id, &user, &author, "assistant", &text).await;
            let edited = rich_message::edit_inline_text(&bot, &inline_message_id, &text).await;
            tracing::info!(
                elapsed_ms = elapsed_ms(started),
                edited,
                "inline answer finished"
            );
        }
        Err(reason) => {
            tracing::warn!(reason = %reason, "inline answer failed");
            let _edited: bool =
                rich_message::edit_inline_text(&bot, &inline_message_id, ERROR_TEXT).await;
        }
    }
}

/// Negative, deterministic pseudo-chat for inline logs, so the question and
/// answer are still embedded and searchable without inventing a real chat id.
pub(crate) fn inline_chat_id(inline_message_id: &str) -> ChatId {
    let digest = Sha256::digest(inline_message_id.as_bytes());
    let mut head = [0_u8; 8];
    for (slot, byte) in head.iter_mut().zip(digest.iter()) {
        *slot = *byte;
    }
    let value = (u64::from_be_bytes(head) >> 1_u32) | 1_u64;
    let positive = i64::try_from(value).unwrap_or(i64::MAX);
    ChatId(positive.checked_neg().unwrap_or(i64::MIN))
}

/// Clamps an answer to what one edited message can carry.
pub(crate) fn clamp_answer(text: &str) -> String {
    let mut clamped = truncate_text(text, ANSWER_MAX_CHARS);
    if clamped.chars().count() < text.chars().count() {
        clamped.push('…');
    }
    clamped
}

/// Records one inline message row, ignoring storage failures.
async fn record_row(
    pool: &SqlitePool,
    chat_id: ChatId,
    user: &User,
    author_name: &str,
    role: &str,
    text: &str,
) {
    let record = RecordMessage::new(
        chat_id,
        i64::try_from(user.id.0).unwrap_or(i64::MAX),
        author_name,
        role,
        text,
    );
    if let Err(error) = record_message(pool, record).await {
        tracing::debug!(%error, "inline message record failed");
    }
}
