use crate::addressing::{AddressKind, BotMention, ReplyTarget};
use crate::chat_attention::{AttentionStatus, BranchRelation, BranchScope};
use crate::chat_style::is_stop_followup;
use crate::memory_guard::detect_memory_flags;
use crate::prelude::{Message, UserId, time};
use crate::reply_target::{self, TopicKey};
use crate::router::{
    ChatKind, Decision, Forwarded, GateOutcome, Router, RouterInput, addresses_other, clamp_state,
    expects_answer, has_question_or_request, is_short_reaction, lower_has_action_verb,
};
use crate::{ChatConfig, ChatRouterSettings, ResolvedChatInput, RouterMode};

/// Maximum characters of the sanitized sender label shown to the classifier.
const MAX_SENDER_CHARS: usize = 120;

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
enum PeerRelation {
    /// No peer-directed evidence.
    None,
    /// Peer evidence exists, but the bot may still be a semantic candidate.
    Evidence,
    /// The message is directed at another participant.
    Directed,
}

impl PeerRelation {
    /// Any peer-directed evidence exists.
    const fn evidence(self) -> bool {
        !matches!(self, Self::None)
    }

    /// The message is directed at another participant.
    const fn directed(self) -> bool {
        matches!(self, Self::Directed)
    }
}

/// Attention-derived stop and clarification signals.
struct AttentionSignals {
    /// Whether the text is a stop phrase in context.
    stop: bool,
    /// A same-speaker clarification follows a recent initiative reply.
    clarification: bool,
}

/// Prompt-derived evidence signals beyond explicit addressing.
struct PromptSignals {
    /// A third-person pronoun remark follows a recent bot turn.
    third_person_candidate: bool,
    /// A clear generic bot vocative with a second-person request.
    generic_request: bool,
}

/// Facts gathered once before deciding one routed message.
struct GateFacts<'msg> {
    /// Router settings for this chat.
    settings: ChatRouterSettings,
    /// Inbound Telegram message.
    message: &'msg Message,
    /// Resolved chat input.
    input: &'msg ResolvedChatInput,
    /// Sender id when Telegram supplied one.
    sender: Option<UserId>,
    /// Gate timestamp shared by all checks.
    now: time::Instant,
    /// Chat and verified topic scope shared by attention checks.
    scope: BranchScope,
    /// Whether the message is forwarded.
    forwarded: Forwarded,
    /// Attention-derived stop and clarification signals.
    attention: AttentionSignals,
    /// Relation to live branches in the message scope.
    followup: BranchRelation,
    /// Whether a peer reply continues the bot's last question to this sender.
    solicited_clarification: bool,
    /// Relation to another participant.
    peer: PeerRelation,
    /// Prompt-derived evidence signals.
    prompt: PromptSignals,
}

impl<'msg> GateFacts<'msg> {
    /// Collects bounded gate facts, including branch and clarification state.
    async fn new(
        chat: &ChatConfig,
        settings: ChatRouterSettings,
        message: &'msg Message,
        input: &'msg ResolvedChatInput,
        now: time::Instant,
    ) -> Self {
        let sender = message.from.as_ref().map(|user| user.id);
        let scope = BranchScope::from_message(message);
        let parent = message.reply_to_message();
        let explicit_bot_reply = if input.reply_target.is_bot()
            || (input.reply_target == ReplyTarget::None
                && parent.is_some_and(|reply| reply.from.as_ref().is_some_and(|user| user.is_bot)))
        {
            parent.map(|reply| reply.id)
        } else {
            None
        };
        let followup = if input.followup || explicit_bot_reply.is_some() {
            chat.branch_relation(scope, sender, message.id, explicit_bot_reply)
                .await
        } else {
            BranchRelation::Inactive
        };
        let unaddressed = input.address == AddressKind::None && !input.wake_name;
        let forwarded = if message.forward_origin().is_some() {
            Forwarded::Yes
        } else {
            Forwarded::No
        };
        let generic_request = !forwarded.is_forwarded()
            && !input.bot_mention.is_any()
            && directed_generic_bot_request(&input.prompt);
        let clarification = unaddressed
            && !forwarded.is_forwarded()
            && !input.bot_mention.is_any()
            && is_clear_clarification(&input.prompt)
            && chat.initiative_clarification_active(scope, sender).await;
        let third_person_candidate = unaddressed
            && third_person_reference(&input.prompt)
            && history_has_bot_turn(&input.router_history);
        let stop = is_stop_followup(&input.prompt)
            && (input.followup || input.prompt.split_whitespace().count() <= 7);
        let (peer, peer_vocative) = if unaddressed {
            peer_relation(input, third_person_candidate, generic_request)
        } else {
            (PeerRelation::None, false)
        };
        let solicited_clarification = followup.clarification()
            && unaddressed
            && !forwarded.is_forwarded()
            && !input.bot_mention.is_any()
            && !peer_vocative
            && is_directed_demonstrative_request(&input.prompt)
            && usable_peer_parent(message, input);
        Self {
            settings,
            message,
            input,
            sender,
            now,
            scope,
            forwarded,
            attention: AttentionSignals {
                stop,
                clarification,
            },
            followup,
            solicited_clarification,
            peer,
            prompt: PromptSignals {
                third_person_candidate,
                generic_request,
            },
        }
    }

    /// Whether the message is not addressed to the bot.
    fn unaddressed(&self) -> bool {
        self.input.address == AddressKind::None && !self.input.wake_name
    }

    /// Whether a stop phrase has direct or active-followup context.
    fn direct_stop_context(&self) -> bool {
        self.input.address != AddressKind::None
            || self.input.reply_target.is_bot()
            || self.followup.active()
    }

    /// Whether the message is a solicited continuation or recent clarification.
    fn solicited_followup(&self) -> bool {
        self.prompt.generic_request
            || self.attention.clarification
            || self.solicited_clarification
            || (self.followup.same()
                && (is_directed_request(&self.input.prompt)
                    || is_substantive_question(&self.input.prompt)
                    || is_choice_answer(&self.input.prompt)))
    }

    /// Whether an explicit nominative mention requests an immediate reply.
    fn clear_solicited(&self) -> bool {
        !self.forwarded.is_forwarded()
            && self.input.bot_mention.is_nominative()
            && is_directed_request(&self.input.prompt)
    }

    /// Logs and builds the final gate outcome.
    fn outcome(&self, stop: bool, decision: Decision, initiative: bool) -> GateOutcome {
        let outcome = GateOutcome {
            decision,
            initiative,
        };
        log_gate(
            self.message,
            self.settings,
            self.input,
            self.followup.active(),
            stop,
            outcome,
        );
        outcome
    }
}

/// Classifies another-participant evidence for one resolved message.
fn peer_relation(
    input: &ResolvedChatInput,
    third_person_candidate: bool,
    generic_request: bool,
) -> (PeerRelation, bool) {
    if input.address != AddressKind::None || input.wake_name {
        return (PeerRelation::None, false);
    }
    let other_vocative = if generic_request {
        generic_vocative_rest(&input.prompt).is_some_and(addresses_other)
    } else {
        addresses_other(&input.prompt)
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

/// Applies addressed-stop handling, caching the attention status it reads.
async fn stop_gate(
    chat: &ChatConfig,
    facts: &GateFacts<'_>,
    cached_status: &mut Option<AttentionStatus>,
) -> Option<GateOutcome> {
    if facts.attention.stop
        && facts.unaddressed()
        && !facts.peer.directed()
        && !facts.direct_stop_context()
    {
        *cached_status = Some(
            chat.attention_status(facts.message.chat.id, facts.sender, facts.now)
                .await,
        );
    }
    let in_context = facts.attention.stop
        && !facts.peer.directed()
        && (facts.direct_stop_context()
            || cached_status.is_some_and(|status| status.initiative_cooling));
    if !in_context {
        return None;
    }
    if facts.message.chat.is_private() {
        chat.clear_followup(facts.scope).await;
    } else {
        chat.record_stop_at(facts.scope, facts.sender, facts.now)
            .await;
    }
    Some(facts.outcome(true, Decision::Silent, false))
}

/// Applies peer-directed protection before classifier work.
async fn peer_gate(chat: &ChatConfig, facts: &GateFacts<'_>) -> Option<GateOutcome> {
    if !facts.peer.directed() || facts.solicited_clarification {
        return None;
    }
    let decision = if facts.followup.active() {
        Decision::Wait
    } else {
        Decision::Silent
    };
    if facts.followup.same() {
        chat.clear_followup_for(facts.scope, facts.sender).await;
    }
    Some(facts.outcome(false, decision, false))
}

/// Applies stop suppression and post-stop resume before classifier work.
///
/// # Errors
///
/// Returns an early gate outcome when the sender is suppressed or resumes.
async fn attention_precheck(
    chat: &ChatConfig,
    facts: &GateFacts<'_>,
    cached_status: Option<AttentionStatus>,
) -> Result<bool, GateOutcome> {
    if !facts.unaddressed() {
        return Ok(false);
    }
    let status = match cached_status {
        Some(status) => status,
        None => {
            chat.attention_status(facts.message.chat.id, facts.sender, facts.now)
                .await
        }
    };
    if status.stop_suppressed {
        let decision = if facts.followup.cross() {
            Decision::Wait
        } else {
            Decision::Silent
        };
        return Err(facts.outcome(false, decision, false));
    }
    if status.stop_resume_available
        && is_resume_request(&facts.input.prompt)
        && !facts.peer.evidence()
        && !facts.forwarded.is_forwarded()
    {
        chat.clear_stop_before(facts.message.chat.id, facts.sender, facts.now)
            .await;
        return Err(facts.outcome(false, Decision::Reply, false));
    }
    Ok(status.initiative_cooling)
}

/// Decides one candidate message and whether it claimed initiative.
pub(crate) async fn gate_outcome(
    router: &Router,
    settings: ChatRouterSettings,
    chat: &ChatConfig,
    message: &Message,
    input: &ResolvedChatInput,
) -> GateOutcome {
    if settings.mode == RouterMode::Off {
        return GateOutcome {
            decision: Decision::Reply,
            initiative: false,
        };
    }
    let now = time::Instant::now();
    let facts = GateFacts::new(chat, settings, message, input, now).await;
    let mut cached_status = None;
    if let Some(outcome) = stop_gate(chat, &facts, &mut cached_status).await {
        return outcome;
    }
    if (input.address != AddressKind::None || input.wake_name) && facts.sender.is_some() {
        chat.clear_stop_before(message.chat.id, facts.sender, now)
            .await;
    }
    if let Some(outcome) = peer_gate(chat, &facts).await {
        return outcome;
    }
    let initiative_cooling = match attention_precheck(chat, &facts, cached_status).await {
        Ok(cooling) => cooling,
        Err(outcome) => return outcome,
    };
    if facts.solicited_clarification {
        return facts.outcome(false, Decision::Reply, false);
    }
    if facts.followup.cross()
        && facts.unaddressed()
        && !input.bot_mention.is_any()
        && !facts.prompt.third_person_candidate
        && !facts.prompt.generic_request
        && !facts.attention.clarification
    {
        return facts.outcome(false, Decision::Wait, false);
    }
    if facts.unaddressed() && is_short_reaction(&input.prompt) {
        let decision = if facts.followup.cross() {
            Decision::Wait
        } else {
            if facts.followup.same() {
                chat.clear_followup_for(facts.scope, facts.sender).await;
            }
            Decision::Silent
        };
        return facts.outcome(false, decision, false);
    }
    let solicited_followup = facts.solicited_followup();
    let clear_solicited = facts.clear_solicited();
    if facts.unaddressed() && !solicited_followup && !clear_solicited && initiative_cooling {
        let decision = if facts.followup.cross() {
            Decision::Wait
        } else {
            Decision::Silent
        };
        return facts.outcome(false, decision, false);
    }
    if facts.unaddressed() && clear_solicited {
        return facts.outcome(false, Decision::Reply, false);
    }
    classify_gate(router, chat, &facts, input).await
}

/// Runs the classifier and applies the initiative and follow-up cleanup rules.
async fn classify_gate(
    router: &Router,
    chat: &ChatConfig,
    facts: &GateFacts<'_>,
    input: &ResolvedChatInput,
) -> GateOutcome {
    let message = facts.message;
    let sender_label = sender_label(message);
    let router_input = RouterInput {
        text: &input.prompt,
        address: input.address,
        followup: facts.followup.active() || facts.attention.clarification,
        stop: false,
        chat_kind: if message.chat.is_private() {
            ChatKind::Private
        } else {
            ChatKind::Group
        },
        forwarded: facts.forwarded,
        reply_context: input.reply_context.as_deref(),
        reply_target: input.reply_target,
        bot_mention: if facts.prompt.generic_request {
            BotMention::Middle
        } else {
            input.bot_mention
        },
        sender: &sender_label,
        wake_name: input.wake_name,
        history: &input.router_history,
    };
    let mut decision = router.decide(facts.settings, &router_input).await;
    let mut initiative = false;
    let substantive_question = is_substantive_question(&input.prompt);
    let solicited_followup = facts.solicited_followup();
    let clear_solicited = facts.clear_solicited();
    if facts.unaddressed() && matches!(decision, Decision::Reply | Decision::Sticker) {
        let mid_passing_mention = input.bot_mention.is_any()
            && !input.bot_mention.at_edge()
            && !substantive_question
            && !clear_solicited;
        if mid_passing_mention {
            decision = Decision::Silent;
        }
        if !mid_passing_mention && !solicited_followup && !clear_solicited {
            if chat
                .claim_initiative_at(message.chat.id, facts.sender, time::Instant::now())
                .await
            {
                initiative = true;
            } else {
                decision = Decision::Silent;
            }
        }
    }
    if facts.unaddressed() && !facts.followup.cross() {
        match decision {
            Decision::Silent if facts.followup.same() => {
                chat.clear_followup_for(facts.scope, facts.sender).await;
            }
            Decision::Wait if facts.followup.same() && facts.peer.evidence() => {
                chat.clear_followup_for(facts.scope, facts.sender).await;
            }
            Decision::Silent | Decision::Wait | Decision::Reply | Decision::Sticker => {}
        }
    }
    facts.outcome(false, decision, initiative)
}

/// Builds the bounded sanitized sender label.
fn sender_label(message: &Message) -> String {
    let label = message.from.as_ref().map_or_else(String::new, |user| {
        let first_name = sanitize_label_part(&user.first_name);
        let handle = user
            .username
            .as_deref()
            .map(sanitize_label_part)
            .filter(|name| !name.is_empty());
        match handle {
            Some(value) if !value.eq_ignore_ascii_case(first_name.trim()) => {
                format!("{first_name} (@{value})")
            }
            _ => first_name,
        }
    });
    label.chars().take(MAX_SENDER_CHARS).collect()
}

/// Sanitizes one part of a sender label for classifier input.
fn sanitize_label_part(value: &str) -> String {
    value.replace(['\n', '\r'], " ").trim().to_owned()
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
fn is_directed_request(text: &str) -> bool {
    lower_has_action_verb(text)
}

/// Whether the text is a clear request that may resume after a stop.
fn is_resume_request(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower_has_action_verb(&lower)
        && (lower.contains('?')
            || lower.contains("можешь")
            || lower.contains("можете")
            || lower.starts_with("а ")
            || lower.starts_with("и "))
}

/// Whether the text is a non-trivial question.
fn is_substantive_question(text: &str) -> bool {
    text.chars().filter(|ch| ch.is_alphanumeric()).count() >= 3 && expects_answer(text)
}

/// Whether the text is a short, unambiguous question about a recent reply.
fn is_clear_clarification(text: &str) -> bool {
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
fn is_choice_answer(text: &str) -> bool {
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
fn is_directed_demonstrative_request(text: &str) -> bool {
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
fn usable_peer_parent(message: &Message, input: &ResolvedChatInput) -> bool {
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
fn directed_generic_bot_request(text: &str) -> bool {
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
    let mention = if input.bot_mention.is_any() {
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

/// Emits the structured router decision log line.
fn log_gate(
    message: &Message,
    settings: ChatRouterSettings,
    input: &ResolvedChatInput,
    followup: bool,
    stop: bool,
    outcome: GateOutcome,
) {
    tracing::info!(
        chat_id = message.chat.id.0,
        msg_id = message.id.0,
        mode = ?settings.mode,
        address = ?input.address,
        followup,
        stop,
        wake_name = input.wake_name,
        initiative = outcome.initiative,
        decision = ?outcome.decision,
        "router decision"
    );
}
