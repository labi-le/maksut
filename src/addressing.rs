use crate::chat_media::message_has_attachment;
use teloxide::types::Message;

/// Case-folded name forms that address the bot by name.
pub(crate) const BOT_NAME_FORMS: &[&str] = &[
    "максут",
    "максута",
    "максуту",
    "максутом",
    "максуте",
    "максутка",
    "максутки",
    "максутке",
    "максутку",
    "максуткой",
    "максуток",
    "максутик",
    "максутика",
    "максутику",
    "максутиком",
    "максутике",
    "максутики",
    "maksut",
];

/// Name forms that can act as a vocative at a message edge.
const BOT_VOCATIVE_FORMS: &[&str] = &["максут", "максутка", "максутик", "maksut"];

/// Token equality must survive a repeated-letter stretch.
fn fold_repeats(value: &str) -> String {
    let mut folded = String::with_capacity(value.len());
    let mut previous = None;
    for ch in value.chars() {
        if previous != Some(ch) {
            folded.push(ch);
            previous = Some(ch);
        }
    }
    folded
}

/// Whether a lowercased token names the bot, allowing stretched letters.
fn is_name_form(word: &str, bot_name: Option<&str>) -> bool {
    let folded = fold_repeats(word);
    BOT_NAME_FORMS.contains(&folded.as_str())
        || bot_name.is_some_and(|name| folded == fold_repeats(name))
}

/// Whether the message is only a bot name, a wake word rather than content.
pub(crate) fn is_bare_bot_name(text: &str, bot_username: &str) -> bool {
    let trimmed = trim_name_edges(text);
    let mut words = trimmed.split_whitespace();
    let Some(word) = words.next() else {
        return false;
    };
    if words.next().is_some() {
        return false;
    }
    let core = word.trim_matches(|ch: char| !ch.is_alphanumeric());
    if core.is_empty() {
        return false;
    }
    let bot_name = (!bot_username.is_empty()).then(|| bot_username.to_lowercase());
    is_name_form(&core.to_lowercase(), bot_name.as_deref())
}

/// Lead words that turn a name mention into a third-person statement.
const THIRD_PERSON_LEAD_WORDS: &[&str] = &[
    "это",
    "вот",
    "опять",
    "снова",
    "просто",
    "же",
    "уже",
    "там",
    "тут",
    "тоже",
    "даже",
    "как",
    "зато",
    "хотя",
    "ведь",
];
/// How the message relates to the bot, as far as addressing goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AddressKind {
    /// Nobody addressed the bot; only a router may wake it up.
    None,
    /// One of the bot name forms appears and some content remains.
    Named,
    /// Private chat, a reply to the bot, or an explicit `@username` mention.
    Explicit,
}

/// Media uploads posted by the bot always end with an attribution line
/// (`От <name>`) and a trailing `Ссылка` line (`src/caption.rs`).
///
/// A reply to such a post is a comment to the human who shared the link, not
/// a reply to the bot unless the message also mentions the bot by name or
/// `@username`.
pub(crate) fn is_bot_media_post(reply: &Message) -> bool {
    let Some(caption) = reply.caption().or_else(|| {
        message_has_attachment(reply)
            .then(|| reply.text())
            .flatten()
    }) else {
        return false;
    };
    let mut lines = caption.lines().rev().map(str::trim);
    lines.next() == Some("Ссылка")
        && lines
            .next()
            .is_some_and(|line| line.starts_with("От ") && line.len() > "От ".len())
}

/// Whether the message replies to one of the bot's own messages.
pub(crate) fn reply_to_bot(message: &Message, bot_username: &str) -> bool {
    message.reply_to_message().is_some_and(|reply| {
        !is_bot_media_post(reply)
            && reply.from.as_ref().is_some_and(|user| {
                user.is_bot
                    && user
                        .username
                        .as_deref()
                        .is_some_and(|name| name.eq_ignore_ascii_case(bot_username))
            })
    })
}

/// True when a word is exactly `@<bot_username>` and some other content
/// remains; `@bot_extra`, `mail@host` domains, and a bare mention do not count.
pub(crate) fn explicit_mention(text: &str, bot_username: &str) -> bool {
    let bot_name = bot_username.trim().to_lowercase();
    if bot_name.is_empty() {
        return false;
    }
    let mention = format!("@{bot_name}");
    let mut found = false;
    let mut rest = String::new();
    for word in text.split_whitespace() {
        let core = word.trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '@' && ch != '_');
        if core.eq_ignore_ascii_case(&mention) {
            found = true;
        } else {
            rest.push_str(word);
            rest.push(' ');
        }
    }
    found && !trim_name_edges(&rest).is_empty()
}

/// Classifies how the message relates to the bot.
pub(crate) fn address_kind(message: &Message, text: &str, bot_username: &str) -> AddressKind {
    let private = message.chat.is_private() || reply_to_bot(message, bot_username);
    let kind = if private || explicit_mention(text, bot_username) {
        AddressKind::Explicit
    } else if named_content_left(text, bot_username)
        && (message.reply_to_message().is_none() || vocative_bot_address(text, bot_username))
    {
        AddressKind::Named
    } else {
        AddressKind::None
    };
    tracing::trace!(kind = ?kind, text_len = text.chars().count(), "address kind");
    kind
}

/// True when at least one bot name form is present and stripping it leaves
/// real content. A message that is only `"максут"` stays unaddressed, exactly as
/// `chat_prompt` treats it.
pub(crate) fn named_content_left(text: &str, bot_username: &str) -> bool {
    let bot_name = (!bot_username.is_empty()).then(|| bot_username.to_lowercase());
    let mut cleaned = text.to_owned();
    let mut named = false;
    for name in BOT_NAME_FORMS.iter().copied().chain(bot_name.as_deref()) {
        let (rest, found) = strip_name(&cleaned, name);
        if found {
            named = true;
            cleaned = rest;
        }
    }
    named && !trim_name_edges(&cleaned).is_empty()
}

/// When a group message replies to another human, a casual third-person mention
/// (`"это Максут"`, `"опять максут акции обрушил"`) is directed at the
/// replied-to human, not the bot.
///
/// Only an edge vocative (`"максут, ..."`, `"... максут?"`) that is not a bare
/// `"это максут"` clause addresses the bot directly.
pub(crate) fn vocative_bot_address(text: &str, bot_username: &str) -> bool {
    let words: Vec<String> = text
        .split_whitespace()
        .filter_map(|w| {
            let core = w.trim_matches(|ch: char| !ch.is_alphanumeric());
            (!core.is_empty()).then(|| core.to_lowercase())
        })
        .collect();
    if words.len() < 2 {
        return false;
    }
    let bot_name = (!bot_username.is_empty()).then(|| fold_repeats(&bot_username.to_lowercase()));
    let is_vocative = |word: &str| {
        let folded = fold_repeats(word);
        BOT_VOCATIVE_FORMS.contains(&folded.as_str())
            || bot_name.as_deref().is_some_and(|name| folded == name)
    };
    let first_voc = words.first().is_some_and(|w| is_vocative(w));
    let last_voc = words.last().is_some_and(|w| is_vocative(w));
    if !first_voc && !last_voc {
        return false;
    }
    if !first_voc
        && words
            .first()
            .is_some_and(|w| THIRD_PERSON_LEAD_WORDS.contains(&w.as_str()))
    {
        return false;
    }
    true
}

/// The same edge punctuation `chat_prompt` removes before deciding that a
/// prompt is empty.
pub(crate) fn trim_name_edges(text: &str) -> &str {
    text.trim_matches(|ch: char| {
        ch.is_whitespace() || matches!(ch, ',' | '.' | ':' | ';' | '!' | '?' | '-')
    })
}

/// Strips one name word from `text`, reporting whether `name` was found.
pub(crate) fn strip_name(text: &str, name: &str) -> (String, bool) {
    let folded_name = fold_repeats(name);
    let words: Vec<&str> = text.split_whitespace().collect();
    let matches: Vec<usize> = words
        .iter()
        .enumerate()
        .filter_map(|(index, word)| {
            let core = word.trim_matches(|ch: char| !ch.is_alphanumeric());
            (!core.is_empty() && fold_repeats(&core.to_lowercase()) == folded_name).then_some(index)
        })
        .collect();
    if matches.is_empty() {
        return (text.to_owned(), false);
    }
    let last = words.len().saturating_sub(1);
    let edge_hit = matches.contains(&0) || matches.contains(&last);
    if !edge_hit {
        return (text.to_owned(), true);
    }
    let kept: Vec<&str> = words
        .into_iter()
        .enumerate()
        .filter_map(|(index, word)| {
            let strip = (index == 0 || index == last) && matches.contains(&index);
            (!strip).then_some(word)
        })
        .collect();
    (kept.join(" "), true)
}

/// Other participants' name forms that act as a vocative.
pub(crate) const OTHER_PARTICIPANT_VOCATIVES: &[&str] = &[
    "денис",
    "дениска",
    "вадик",
    "даня",
    "дань",
    "ваня",
    "вань",
    "ваньок",
    "ванёк",
    "влад",
    "владулик",
    "владик",
    "влудик",
    "кирилл",
    "кирюх",
    "андрей",
    "андрюх",
    "андрюха",
    "анрюх",
    "олег",
    "олежа",
    "иван",
    "лейла",
    "павел",
    "паша",
    "евгений",
    "женя",
    "виталий",
    "виталик",
    "марина",
    "даниил",
    "алиса",
    "алису",
    "алисе",
    "алисой",
];

/// Pronouns that start a third-person statement about the bot.
const THIRD_PERSON_LEAD_PRONOUNS: &[&str] = &["он", "она", "оно", "они", "ему", "ей", "им"];

/// Second-person forms that address the bot directly.
const SECOND_PERSON_WORDS: &[&str] = &[
    "ты",
    "тебя",
    "тебе",
    "тобой",
    "тобою",
    "твой",
    "твоя",
    "твое",
    "твоё",
    "твои",
    "твоего",
    "твоей",
    "твоему",
    "твоим",
    "твоих",
    "твоими",
];

/// Whether a comma precedes the last word of `text`.
fn has_comma_before_last_word(text: &str) -> bool {
    let trimmed = text.trim_end_matches(|ch: char| !ch.is_alphanumeric());
    let without_last = trimmed.trim_end_matches(char::is_alphanumeric);
    without_last.trim_end().ends_with(',')
}

/// Whether the message addresses another participant rather than the bot.
pub(crate) fn addresses_other_participant(text: &str, has_question: bool) -> bool {
    if text
        .split_whitespace()
        .any(|w| w.starts_with('@') && w.len() > 2)
    {
        return true;
    }
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let Some(first) = words.first() else {
        return false;
    };
    if OTHER_PARTICIPANT_VOCATIVES.contains(first) {
        return true;
    }
    if THIRD_PERSON_LEAD_PRONOUNS.contains(first)
        && !words.iter().any(|w| {
            let folded = fold_repeats(w);
            BOT_NAME_FORMS.contains(&folded.as_str())
        })
        && !has_question
    {
        return true;
    }
    words.len() >= 2
        && words
            .last()
            .is_some_and(|last| OTHER_PARTICIPANT_VOCATIVES.contains(last))
        && (!words.iter().any(|w| SECOND_PERSON_WORDS.contains(w))
            || has_comma_before_last_word(text))
}

/// Whether the text asks for a sticker, matching any verb and noun pair.
pub(crate) fn explicit_sticker_request(text: &str) -> bool {
    const VERBS: &[&str] = &[
        "скинь",
        "покажи",
        "добавь",
        "кинь",
        "перестал",
        "не шл",
        "найди",
        "отправь",
        "пришли",
        "давай",
    ];
    const NOUNS: &[&str] = &["стикер", "пак", "девоч", "девуш", "гачи", "пися", "котик"];
    let lowered = text.to_lowercase();
    VERBS.iter().any(|verb| lowered.contains(verb))
        && NOUNS.iter().any(|noun| lowered.contains(noun))
}

/// Whether the text asks for a feature or issue to be filed.
pub(crate) fn explicit_feature_request(text: &str) -> bool {
    const VERBS: &[&str] = &[
        "добавь",
        "измени",
        "убери",
        "запили",
        "почини",
        "оформ",
        "созда",
        "завед",
        "запис",
        "сдела",
    ];
    const NOUNS: &[&str] = &[
        "бот",
        "фич",
        "функци",
        "поведени",
        "возможност",
        "хотелк",
        "ишью",
        "issue",
        "тикет",
        "задач",
        "заявк",
    ];
    let lowered = text.to_lowercase();
    VERBS.iter().any(|verb| lowered.contains(verb))
        && NOUNS.iter().any(|noun| lowered.contains(noun))
}

/// The sticker search query that best matches the request.
pub(crate) fn sticker_request_query(text: &str) -> &'static str {
    let lowered = text.to_lowercase();
    if lowered.contains("девоч") || lowered.contains("девуш") {
        "девушка"
    } else if lowered.contains("гачи") {
        "гачимучи"
    } else if lowered.contains("пися") || lowered.contains("член") {
        "пися"
    } else if lowered.contains("кот") {
        "кот"
    } else if lowered.contains("собак") {
        "собака"
    } else if lowered.contains("груст") {
        "грустный"
    } else {
        "стикер"
    }
}
