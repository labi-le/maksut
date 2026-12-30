//! Lexical and prompt heuristics used by the router gate.

use crate::ResolvedChatInput;
use crate::addressing::{AddressKind, BotMention, ReplyTarget};
use crate::memory_guard::detect_memory_flags;
use crate::prelude::Message;
use crate::reply_target::{self, TopicKey};
use crate::router::{
    RouterInput, addresses_other, clamp_state, expects_answer, has_question_or_request,
    is_short_reaction, lower_has_action_verb,
};

/// Generic bot nouns that can introduce a directed vocative.
const GENERIC_BOT_VOCATIVES: &[&str] = &["робот", "бот", "нейросеть", "нейронка", "иишка"];
/// Second-person forms that mark a request as directed.
const SECOND_PERSON_FORMS: &[&str] = &[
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
    "вы",
    "вас",
    "вам",
    "вами",
    "ваш",
    "ваша",
    "ваше",
    "ваши",
    "вашего",
    "вашей",
    "вашему",
    "вашим",
    "ваших",
    "вашими",
];
/// Second-person modal verbs that can introduce a polite request.
const SECOND_PERSON_MODALS: &[&str] = &["можешь", "можете"];
/// Politeness words skipped before a leading imperative.
const POLITE_PREFIXES: &[&str] = &[
    "пожалуйста",
    "плиз",
    "пж",
    "будь",
    "добр",
    "добра",
    "любезен",
    "любезна",
];
/// Pronouns that can point at the replied-to peer message.
const DEMONSTRATIVE_WORDS: &[&str] = &[
    "это",
    "этот",
    "эта",
    "эти",
    "этого",
    "этой",
    "этому",
    "этим",
    "этих",
    "этими",
    "эту",
];

/// How a message relates to another participant's side of the exchange.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PeerRelation {
    /// No peer-directed evidence.
    None,
    /// Peer evidence exists, but the bot may still be a semantic candidate.
    Evidence,
    /// The message is directed at another participant.
    Directed,
}

impl PeerRelation {
    /// Any peer-directed evidence exists.
    pub(super) const fn evidence(self) -> bool {
        !matches!(self, Self::None)
    }

    /// The message is directed at another participant.
    pub(super) const fn directed(self) -> bool {
        matches!(self, Self::Directed)
    }
}

/// Whether `text` consists solely of one or more `@username` handles.
pub(super) fn is_bare_peer_ping(text: &str) -> bool {
    let mut any = false;
    for raw in text.split_whitespace() {
        let trimmed = raw
            .trim_matches(|ch: char| matches!(ch, ',' | ':' | '!' | '?' | '.' | ';' | ')' | '('));
        if trimmed.is_empty() {
            continue;
        }
        let Some(handle) = trimmed.strip_prefix('@') else {
            return false;
        };
        if handle.len() < 2
            || !handle
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        {
            return false;
        }
        any = true;
    }
    any
}

/// Classifies another-participant evidence for one resolved message.
pub(super) fn peer_relation(
    input: &ResolvedChatInput,
    third_person_candidate: bool,
    generic_request: bool,
    split_peer_ping: bool,
) -> (PeerRelation, bool) {
    if input.address != AddressKind::None || input.wake_name {
        return (PeerRelation::None, false);
    }
    let other_vocative = if generic_request {
        generic_vocative_rest(&input.prompt).is_some_and(addresses_other)
    } else {
        addresses_other(&input.prompt)
            || (split_peer_ping && !input.bot_mention.is_any() && !generic_request)
    };
    let evidence = input.reply_target.is_other() || input.reply_context.is_some() || other_vocative;
    let relation =
        if other_vocative || (!input.bot_mention.is_any() && !third_person_candidate && evidence) {
            PeerRelation::Directed
        } else if evidence {
            PeerRelation::Evidence
        } else {
            PeerRelation::None
        };
    (relation, other_vocative)
}

/// Whether a remark starts with a third-person reference to the bot.
pub(crate) fn third_person_reference(text: &str) -> bool {
    let lower = text.to_lowercase();
    let mut words = lower
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty());
    let first = words.next();
    let leads = ["он", "она", "оно", "они", "его", "ему", "ей", "им", "их"];
    first.is_some_and(|word| leads.contains(&word))
        || (first == Some("это") && words.next().is_some_and(|word| leads.contains(&word)))
}

/// Whether the bounded history contains a bot turn.
pub(crate) fn history_has_bot_turn(history: &str) -> bool {
    history
        .lines()
        .any(|line| line.split_whitespace().next() == Some("assistant"))
}

/// Whether the text contains an imperative request verb.
pub(super) fn is_directed_request(text: &str) -> bool {
    lower_has_action_verb(text)
}

/// Whether the text is a non-trivial question.
pub(super) fn is_substantive_question(text: &str) -> bool {
    text.chars().filter(|ch| ch.is_alphanumeric()).count() >= 3 && expects_answer(text)
}

/// Whether the text is a short, unambiguous question about a recent reply.
pub(super) fn is_clear_clarification(text: &str) -> bool {
    let trimmed = text.trim();
    let chars = trimmed.chars().count();
    if chars == 0 || chars > 120 {
        return false;
    }
    if !trimmed.ends_with('?')
        || trimmed.contains('.')
        || trimmed.contains('!')
        || trimmed.contains(';')
        || trimmed.contains("http://")
        || trimmed.contains("https://")
    {
        return false;
    }
    let alnum = trimmed.chars().filter(|ch| ch.is_alphanumeric()).count();
    alnum >= 2
        && !is_short_reaction(trimmed)
        && !addresses_other(trimmed)
        && expects_answer(trimmed)
}

/// Whether the text is a standalone yes/no answer.
pub(super) fn is_choice_answer(text: &str) -> bool {
    let normalized: String = text
        .to_lowercase()
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .collect();
    matches!(normalized.as_str(), "да" | "нет")
}

/// Whether `word` is one of the generic bot vocative nouns.
fn is_generic_bot_noun(word: &str) -> bool {
    let noun = word
        .trim_matches(|ch: char| !ch.is_alphanumeric())
        .to_lowercase();
    GENERIC_BOT_VOCATIVES.contains(&noun.as_str())
}

/// Whether `word` can be the single adjective before a generic vocative.
fn is_vocative_modifier(word: &str) -> bool {
    word.chars().count() >= 2 && word.chars().all(|ch| ch.is_alphabetic() || ch == '-')
}

/// Splits the first whitespace-delimited word from the remaining text.
fn split_first_word(text: &str) -> Option<(&str, &str)> {
    let trimmed = text.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    let end = trimmed
        .find(|ch: char| ch.is_whitespace())
        .unwrap_or(trimmed.len());
    let word = trimmed.get(..end)?;
    let rest = trimmed.get(end..)?.trim_start();
    Some((word, rest))
}

/// Returns the request text after a leading generic bot vocative.
fn generic_vocative_rest(text: &str) -> Option<&str> {
    let trimmed = text.trim_start();
    if let Some(separator) = trimmed.find([',', ':', '!']) {
        let (head, tail) = trimmed.split_at(separator);
        let rest = tail.get(1..).unwrap_or_default().trim_start();
        let words: Vec<&str> = head.split_whitespace().collect();
        return match words.len() {
            1 => words
                .first()
                .copied()
                .filter(|noun| is_generic_bot_noun(noun))
                .map(|_| rest),
            2 => {
                let modifier = words.first().copied()?;
                let noun = words.last().copied()?;
                (is_vocative_modifier(modifier) && is_generic_bot_noun(noun)).then_some(rest)
            }
            _ => None,
        };
    }
    let (first, rest) = split_first_word(trimmed)?;
    if is_generic_bot_noun(first) {
        return Some(rest);
    }
    if !is_vocative_modifier(first) {
        return None;
    }
    let (second, tail) = split_first_word(rest)?;
    if !is_generic_bot_noun(second) {
        return None;
    }
    Some(tail)
}

/// Whether `word` looks like a directed imperative request verb.
fn is_imperative_request(word: &str) -> bool {
    if word.chars().count() < 2 || !word.chars().all(char::is_alphabetic) {
        return false;
    }
    if word.ends_with("ть") || word.ends_with("ти") || word.ends_with("чь") || word.ends_with("шь")
    {
        return false;
    }
    let direct = word.ends_with('й') || word.ends_with('ь') || word.ends_with('и');
    let plural = word
        .strip_suffix("те")
        .is_some_and(|base| base.ends_with('й') || base.ends_with('ь') || base.ends_with('и'));
    (direct || plural) && lower_has_action_verb(word)
}

/// Whether a message asks the bot to act on a pointed-to object.
pub(super) fn is_directed_demonstrative_request(text: &str) -> bool {
    let lower = text.to_lowercase();
    let mut demonstrative = false;
    let mut imperative = false;
    for word in lower
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        demonstrative |= DEMONSTRATIVE_WORDS.contains(&word);
        imperative |= is_imperative_request(word);
    }
    demonstrative && imperative
}

/// Whether the native reply points at a usable human peer message in this scope.
pub(super) fn usable_peer_parent(message: &Message, input: &ResolvedChatInput) -> bool {
    if input
        .reply_context
        .as_deref()
        .is_none_or(|context| context.trim().is_empty())
        || !input.reply_target.is_other()
    {
        return false;
    }
    let Some(parent) = message.reply_to_message() else {
        return false;
    };
    if reply_target::confirmed_reply_parent(message.chat.id, message).is_none()
        || parent.forward_origin().is_some()
    {
        return false;
    }
    let current_topic = reply_target::topic_key(message);
    if current_topic == TopicKey::Unverifiable || reply_target::topic_key(parent) != current_topic {
        return false;
    }
    let Some(sender) = message.from.as_ref() else {
        return false;
    };
    let Some(author) = parent.from.as_ref() else {
        return false;
    };
    if author.is_bot || author.id.0 == 0_u64 || author.id == sender.id {
        return false;
    }
    let raw = parent.text().or_else(|| parent.caption()).unwrap_or("");
    let flags = detect_memory_flags(raw);
    flags & (crate::FLAG_SECRET | crate::FLAG_INJECTION) == 0
}

/// Whether a message opens with a generic bot vocative and asks it directly.
pub(super) fn directed_generic_bot_request(text: &str) -> bool {
    let Some(rest) = generic_vocative_rest(text) else {
        return false;
    };
    let lower = rest.to_lowercase();
    let words: Vec<&str> = lower
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let has_second_person = words.iter().any(|word| SECOND_PERSON_FORMS.contains(word));
    let has_modal = words.iter().any(|word| SECOND_PERSON_MODALS.contains(word));
    let has_imperative = words.iter().copied().any(is_imperative_request);
    if has_imperative {
        if has_second_person || has_modal {
            return true;
        }
        return words
            .iter()
            .copied()
            .find(|word| !POLITE_PREFIXES.contains(word))
            .is_some_and(is_imperative_request);
    }
    has_modal && lower_has_action_verb(&lower)
}

/// Whether an unaddressed message has the shape that can wake the bot.
pub(crate) fn ambient_question(
    text: &str,
    forwarded: bool,
    has_reply: bool,
    mention: BotMention,
) -> bool {
    let lower = text.to_lowercase();
    let mentioned = mention.is_any();
    if forwarded
        || addresses_other(text)
        || is_short_reaction(text)
        || lower.starts_with("[переслано]")
        || (has_reply && !mentioned)
    {
        return false;
    }
    mentioned
        || has_question_or_request(&lower)
        || lower.split(|ch: char| !ch.is_alphanumeric()).any(|word| {
            ["бот", "нейронк", "иишк"]
                .iter()
                .any(|stem| word.starts_with(stem))
        })
}

/// Whether the router needs the bounded recent history for this input.
pub(crate) fn history_needed(input: &ResolvedChatInput, forwarded: bool) -> bool {
    input.address == AddressKind::None
        && (input.wake_name
            || (!forwarded && input.bot_mention.is_any())
            || (!forwarded && directed_generic_bot_request(&input.prompt))
            || input.followup
            || (!forwarded
                && input.reply_target == ReplyTarget::None
                && (third_person_reference(&input.prompt)
                    || ambient_question(
                        &input.prompt,
                        forwarded,
                        input.reply_context.is_some(),
                        input.bot_mention,
                    ))))
}

/// Whether the recent packet holds a question or a bot turn.
pub(crate) fn history_expects_answer(history: &str) -> bool {
    history.lines().any(|line| {
        let Some((role, rest)) = line.split_once(' ') else {
            return false;
        };
        if role == "assistant" {
            return true;
        }
        role == "user"
            && rest
                .split_once(": ")
                .is_some_and(|(_, body)| expects_answer(body))
    })
}

/// Renders the bounded classifier state for one candidate message.
pub(crate) fn jev_state(input: &RouterInput<'_>) -> String {
    let chat = if input.chat_kind.is_private() {
        "личный"
    } else {
        "группа"
    };
    let address = match input.address {
        AddressKind::Explicit => "явное",
        AddressKind::Named => "по имени",
        AddressKind::None => "нет",
    };
    let followup = if input.followup { "да" } else { "нет" };
    let wake_name = if input.wake_name { "да" } else { "нет" };
    let mention = if input.bot_mention.is_any() || input.generic_address {
        "да"
    } else {
        "нет"
    };
    let reply = match input.reply_target {
        ReplyTarget::Bot => "боту",
        ReplyTarget::Other => "другому участнику",
        ReplyTarget::None if input.reply_context.is_some() => "есть",
        ReplyTarget::None => "нет",
    };
    let trimmed_sender = input.sender.trim();
    let sender = if trimmed_sender.is_empty() {
        "неизвестен".to_owned()
    } else {
        trimmed_sender.to_owned()
    };
    let message = clamp_state(input.text.trim());
    let mut state = format!(
        "чат: {chat}\nговорит: {sender}\nобращение: {address}\nупоминание бота: {mention}\nокно продолжения: {followup}\nимя отдельным сообщением: {wake_name}\nответ на сообщение: {reply}"
    );
    if !input.history.is_empty() {
        state.push_str("\nпоследние сообщения:\n");
        state.push_str(&clamp_state(input.history));
    }
    state.push_str("\nсообщение: ");
    state.push_str(&message);
    match input.reply_context {
        Some(context) => {
            state.push_str("\nконтекст ответа: ");
            state.push_str(&clamp_state(context));
        }
        None if input.reply_target.is_some() => state.push_str("\nконтекст ответа: скрыт"),
        None => {}
    }
    state
}
