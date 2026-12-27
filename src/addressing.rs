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

/// Nominative name forms that can act as an unambiguous vocative.
const BOT_NOMINATIVE_FORMS: &[&str] = &["максут", "максутка", "максутик", "maksut"];

/// Whether a word is a nominative name form or the configured bot username.
fn is_nominative_name(word: &str, bot_name: Option<&str>) -> bool {
    let folded = fold_repeats(word);
    BOT_NOMINATIVE_FORMS.contains(&folded.as_str())
        || bot_name.is_some_and(|name| folded == fold_repeats(name))
}

/// How a message mentions the bot by name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BotMention {
    /// The text contains no bot name or username.
    #[default]
    None,
    /// Only an oblique form appears, for example `у максута`.
    Oblique,
    /// A nominative name appears mid-sentence.
    Middle,
    /// A nominative name is the first or last token.
    Edge,
}

impl BotMention {
    /// Any bot-name form appears in the text.
    pub(crate) const fn is_any(self) -> bool {
        !matches!(self, Self::None)
    }

    /// A nominative name appears anywhere in the text.
    pub(crate) const fn is_nominative(self) -> bool {
        matches!(self, Self::Middle | Self::Edge)
    }

    /// A nominative name is the first or last token.
    pub(crate) const fn at_edge(self) -> bool {
        matches!(self, Self::Edge)
    }
}

/// Classifies all bot-name forms in one pass over the message words.
pub(crate) fn classify_bot_mention(text: &str, bot_username: &str) -> BotMention {
    let folded_bot = (!bot_username.is_empty()).then(|| fold_repeats(&bot_username.to_lowercase()));
    let mut words = text.split_whitespace().peekable();
    let mut saw_any = false;
    let mut saw_nominative = false;
    let mut is_first = true;
    while let Some(word) = words.next() {
        let first = is_first;
        is_first = false;
        let last = words.peek().is_none();
        let core = word.trim_matches(|ch: char| !ch.is_alphanumeric());
        if core.is_empty() {
            continue;
        }
        let folded = fold_repeats(&core.to_lowercase());
        let named = BOT_NAME_FORMS.contains(&folded.as_str())
            || folded_bot.as_deref() == Some(folded.as_str());
        if !named {
            continue;
        }
        saw_any = true;
        let nominative = BOT_NOMINATIVE_FORMS.contains(&folded.as_str())
            || folded_bot.as_deref() == Some(folded.as_str());
        if !nominative {
            continue;
        }
        if first || last {
            return BotMention::Edge;
        }
        saw_nominative = true;
    }
    if saw_nominative {
        BotMention::Middle
    } else if saw_any {
        BotMention::Oblique
    } else {
        BotMention::None
    }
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

/// Who a Telegram reply points at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ReplyTarget {
    /// The message is not a reply.
    #[default]
    None,
    /// The message replies to one of the bot's own messages.
    Bot,
    /// The message replies to another participant's message.
    Other,
}

impl ReplyTarget {
    /// Classifies the Telegram reply target once from the message metadata.
    pub(crate) fn classify(message: &Message, bot_username: &str) -> Self {
        if message.reply_to_message().is_none() {
            Self::None
        } else if reply_to_bot(message, bot_username) {
            Self::Bot
        } else {
            Self::Other
        }
    }

    /// The reply targets the bot's own message.
    pub(crate) const fn is_bot(self) -> bool {
        matches!(self, Self::Bot)
    }

    /// The reply targets another participant's message.
    pub(crate) const fn is_other(self) -> bool {
        matches!(self, Self::Other)
    }

    /// The message replies to any Telegram message.
    pub(crate) const fn is_some(self) -> bool {
        !matches!(self, Self::None)
    }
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
    address_kind_with_target(
        message,
        text,
        bot_username,
        ReplyTarget::classify(message, bot_username),
    )
}

/// Classifies addressing with a precomputed Telegram reply target.
pub(crate) fn address_kind_with_target(
    message: &Message,
    text: &str,
    bot_username: &str,
    reply_target: ReplyTarget,
) -> AddressKind {
    let private = message.chat.is_private() || reply_target.is_bot();
    let kind = if private || explicit_mention(text, bot_username) {
        AddressKind::Explicit
    } else if named_content_left(text, bot_username) && vocative_bot_address(text, bot_username) {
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

/// Lead words that make a leading bot name a third-person statement.
const THIRD_PERSON_NAME_LEADERS: &[&str] = &[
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
    "зато",
    "хотя",
    "ведь",
    "он",
    "она",
    "они",
    "ему",
    "ей",
    "его",
];

/// Whether the first name token is followed by a direct-address delimiter.
fn name_followed_by_punctuation(text: &str) -> bool {
    text.split_whitespace().next().is_some_and(|word| {
        word.trim_end_matches(|ch: char| ch.is_alphanumeric() || ch == '@' || ch == '_')
            .chars()
            .any(|ch| matches!(ch, ',' | ':' | '!' | '?'))
    })
}

/// Whether a word looks like a third-person past-tense verb.
fn looks_past_tense(word: &str) -> bool {
    word.chars().count() > 2
        && (word.ends_with('л') || word.ends_with("ла") || word.ends_with("ло"))
}

/// Whether a comma-delimited nominative bot name acts as a vocative
/// inside a sentence, such as `Нет, Максут, продолжай`.
fn comma_delimited_bot_vocative(text: &str, bot_name: Option<&str>) -> bool {
    let mut previous_had_comma = false;
    let mut first = true;
    for token in text.split_whitespace() {
        let preceded_by_comma = first || previous_had_comma;
        first = false;
        previous_had_comma = token.trim_end_matches(char::is_alphanumeric).contains(',');
        if !preceded_by_comma {
            continue;
        }
        let core = token.trim_matches(|ch: char| !ch.is_alphanumeric());
        if core.is_empty() || !is_nominative_name(&core.to_lowercase(), bot_name) {
            continue;
        }
        let suffix = token
            .trim_start_matches(|ch: char| !ch.is_alphanumeric())
            .trim_start_matches(char::is_alphanumeric);
        if suffix.contains(',') {
            return true;
        }
    }
    false
}

/// Whether the text directly addresses the bot by name at an edge or as a
/// comma-delimited vocative inside a sentence.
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
    let bot_name = (!bot_username.is_empty()).then(|| bot_username.to_lowercase());
    if comma_delimited_bot_vocative(text, bot_name.as_deref()) {
        return true;
    }
    let is_name = |word: &str| is_nominative_name(word, bot_name.as_deref());
    let first_named = words.first().is_some_and(|word| is_name(word));
    let last_named = words.last().is_some_and(|word| is_name(word));
    if first_named {
        if name_followed_by_punctuation(text) {
            return true;
        }
        let Some(second) = words.get(1) else {
            return false;
        };
        return !THIRD_PERSON_NAME_LEADERS.contains(&second.as_str()) && !looks_past_tense(second);
    }
    if last_named {
        return words.first().is_some_and(|first| {
            !THIRD_PERSON_LEAD_WORDS.contains(&first.as_str())
                && !THIRD_PERSON_LEAD_PRONOUNS.contains(&first.as_str())
        });
    }
    false
}

/// The edge punctuation stripped around prompt text.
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

/// Second-person forms that address a participant directly.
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

/// Common sentence starters that are not peer names.
const NON_NAME_STARTERS: &[&str] = &[
    "да",
    "нет",
    "не",
    "слушай",
    "слушайте",
    "смотри",
    "смотрите",
    "кстати",
    "хорошо",
    "ладно",
    "понятно",
    "конечно",
    "спасибо",
    "привет",
    "здравствуйте",
    "давай",
    "давайте",
    "блин",
    "бля",
    "прости",
    "извини",
    "значит",
    "может",
    "вообще",
    "короче",
    "просто",
    "например",
    "впрочем",
    "согласен",
    "согласна",
    "правда",
    "понял",
];

/// Whether a word has a common Russian imperative ending.
fn looks_imperative(word: &str) -> bool {
    word.chars().count() >= 2
        && word.chars().all(char::is_alphabetic)
        && (word.ends_with('й') || word.ends_with('ь') || word.ends_with('и'))
}

/// Whether the text opens with a peer vocative like `Костя, ...`.
fn leading_peer_vocative(text: &str, has_question: bool) -> bool {
    let trimmed = text.trim_start();
    let Some((raw_name, rest)) = trimmed.split_once(',') else {
        return false;
    };
    let name = raw_name.trim();
    if name.split_whitespace().count() != 1
        || name.chars().count() < 2
        || !name.chars().all(char::is_alphabetic)
        || !name.chars().next().is_some_and(char::is_uppercase)
    {
        return false;
    }
    let lower = name.to_lowercase();
    if BOT_NAME_FORMS.contains(&fold_repeats(&lower).as_str())
        || NON_NAME_STARTERS.contains(&lower.as_str())
        || SECOND_PERSON_WORDS.contains(&lower.as_str())
        || THIRD_PERSON_LEAD_PRONOUNS.contains(&lower.as_str())
    {
        return false;
    }
    let rest_lower = rest.to_lowercase();
    let has_second_person = rest_lower
        .split(|ch: char| !ch.is_alphanumeric())
        .any(|word| SECOND_PERSON_WORDS.contains(&word));
    let imperative = rest
        .split_whitespace()
        .next()
        .is_some_and(|word| looks_imperative(&word.to_lowercase()));
    has_question || has_second_person || imperative
}

/// Whether the message addresses another participant rather than the bot.
pub(crate) fn addresses_other_participant(text: &str, has_question: bool) -> bool {
    if text
        .split_whitespace()
        .any(|w| w.starts_with('@') && w.len() > 2)
    {
        return true;
    }
    if leading_peer_vocative(text, has_question) {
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
