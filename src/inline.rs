use crate::*;
use teloxide::types::{
    InlineKeyboardButton, InlineKeyboardMarkup, InlineQueryResult, InlineQueryResultArticle,
    InputMessageContent, InputMessageContentText, User,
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
        vec![article(question, &cfg.bot_username)]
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
///
/// Telegram fills `ChosenInlineResult.inline_message_id` only for a message
/// that carries an inline keyboard, so the result always attaches one; without
/// it the answer could never be edited into the sent message.
pub(crate) fn article(question: &str, bot_username: &str) -> InlineQueryResult {
    let title = format!(
        "Спросить Максута: {}",
        truncate_text(question, TITLE_MAX_CHARS)
    );
    let mut result = InlineQueryResultArticle::new(
        "ask",
        title,
        InputMessageContent::Text(InputMessageContentText::new(question)),
    )
    .description("Ответ придёт правкой в это же сообщение");
    if let Ok(url) = Url::parse(&format!("https://t.me/{bot_username}")) {
        result = result.reply_markup(InlineKeyboardMarkup::new([[InlineKeyboardButton::url(
            "Открыть чат с Максутом",
            url,
        )]]));
    } else {
        tracing::warn!("inline result has no usable bot link");
    }
    InlineQueryResult::Article(result)
}

/// Starts the answer for a sent inline result.
///
/// Telegram sends this update only when inline feedback is enabled in
/// `@BotFather` (`/setinlinefeedback`). `chosen_inline_result` has no `chat_id`
/// and no `message_id`, only `inline_message_id`, so the bot cannot post into
/// that chat. It edits the chosen message instead, which is what the
/// participant sees as the answer.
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
    // Inline results carry no `chat_id`, so there is no chat log to append to.
    // The spend still belongs to the requester: a private chat id equals the
    // user's id, which is where their DM with the bot would report it.
    let chat_id = ChatId(i64::try_from(user.id.0).unwrap_or(i64::MAX));
    let author = display_author_name(&user);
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
            .record(
                &cfg.database,
                &chat.model,
                usage::KIND_INLINE,
                completion.usage,
            )
            .await;
            let text = answer_text(raw);
            let edited = message_edit::edit_inline_text(&bot, &inline_message_id, &text).await;
            tracing::info!(
                elapsed_ms = elapsed_ms(started),
                edited,
                "inline answer finished"
            );
        }
        Err(reason) => {
            tracing::warn!(reason = %reason, "inline answer failed");
            let _edited: bool =
                message_edit::edit_inline_text(&bot, &inline_message_id, ERROR_TEXT).await;
        }
    }
}

/// The text an inline message is edited to: the styled model answer, or the
/// honest error when styling leaves nothing to show.
///
/// `style_chat_reply` strips provider tool markup, so a non-empty `content` can
/// still become empty.
pub(crate) fn answer_text(raw: &str) -> String {
    let styled = style_chat_reply(raw);
    if styled.trim().is_empty() {
        ERROR_TEXT.to_owned()
    } else {
        clamp_answer(&styled)
    }
}

/// Clamps an answer to what one edited message can carry.
pub(crate) fn clamp_answer(text: &str) -> String {
    let mut clamped = truncate_text(text, ANSWER_MAX_CHARS);
    if clamped.chars().count() < text.chars().count() {
        clamped.push('…');
    }
    clamped
}
