use crate::addressing::{AddressKind, BotMention, ReplyTarget};
use crate::chat_attention::AttentionStatus;
use crate::chat_style::is_stop_followup;
use crate::prelude::{Message, UserId, time};
use crate::router::{
    ChatKind, Decision, Forwarded, GateOutcome, Router, RouterInput, addresses_other, clamp_state,
    expects_answer, has_question_or_request, is_short_reaction, lower_has_action_verb,
};
use crate::{ChatConfig, ChatRouterSettings, ResolvedChatInput, RouterMode};

/// Maximum characters of the sanitized sender label shown to the classifier.
const MAX_SENDER_CHARS: usize = 120;

/// How an unaddressed message relates to the active follow-up window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FollowupRelation {
    /// No live follow-up window.
    Inactive,
    /// The active window belongs to this sender.
    Same,
    /// The active window belongs to another sender.
    Cross,
    /// The active window has an unattributed speaker.
    Other,
}

impl FollowupRelation {
    /// Whether a follow-up window is active.
    const fn active(self) -> bool {
        !matches!(self, Self::Inactive)
    }

    /// The active window belongs to this sender.
    const fn same(self) -> bool {
        matches!(self, Self::Same)
    }

    /// The active window belongs to another sender.
    const fn cross(self) -> bool {
        matches!(self, Self::Cross)
    }
}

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
    /// Whether the message is forwarded.
    forwarded: Forwarded,
    /// Whether the text is a stop phrase in context.
    stop: bool,
    /// Relation to the active follow-up window.
    followup: FollowupRelation,
    /// Relation to another participant.
    peer: PeerRelation,
    /// A third-person pronoun remark follows a recent bot turn.
    third_person_candidate: bool,
}

impl<'msg> GateFacts<'msg> {
    /// Collects bounded gate facts, including the active follow-up speaker.
    async fn new(
        chat: &ChatConfig,
        settings: ChatRouterSettings,
        message: &'msg Message,
        input: &'msg ResolvedChatInput,
        now: time::Instant,
    ) -> Self {
        let sender = message.from.as_ref().map(|user| user.id);
        let followup = if input.followup {
            match chat.followup_speaker(message.chat.id).await {
                None => FollowupRelation::Inactive,
                Some(speaker) if speaker == sender => FollowupRelation::Same,
                Some(Some(_)) => FollowupRelation::Cross,
                Some(None) => FollowupRelation::Other,
            }
        } else {
            FollowupRelation::Inactive
        };
        let unaddressed = input.address == AddressKind::None && !input.wake_name;
        let third_person_candidate = unaddressed
            && third_person_reference(&input.prompt)
            && history_has_bot_turn(&input.router_history);
        let stop = is_stop_followup(&input.prompt)
            && (input.followup || input.prompt.split_whitespace().count() <= 7);
        let forwarded = if message.forward_origin().is_some() {
            Forwarded::Yes
        } else {
            Forwarded::No
        };
        let peer = if unaddressed {
            peer_relation(input, third_person_candidate)
        } else {
            PeerRelation::None
        };
        Self {
            settings,
            message,
            input,
            sender,
            now,
            forwarded,
            stop,
            followup,
            peer,
            third_person_candidate,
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
fn peer_relation(input: &ResolvedChatInput, third_person_candidate: bool) -> PeerRelation {
    if input.address != AddressKind::None || input.wake_name {
        return PeerRelation::None;
    }
    let other_vocative = addresses_other(&input.prompt);
    let evidence = input.reply_target.is_other() || input.reply_context.is_some() || other_vocative;
    if other_vocative || (!input.bot_mention.is_any() && !third_person_candidate && evidence) {
        PeerRelation::Directed
    } else if evidence {
        PeerRelation::Evidence
    } else {
        PeerRelation::None
    }
}

/// Applies addressed-stop handling, caching the attention status it reads.
async fn stop_gate(
    chat: &ChatConfig,
    facts: &GateFacts<'_>,
    cached_status: &mut Option<AttentionStatus>,
) -> Option<GateOutcome> {
    if facts.stop && facts.unaddressed() && !facts.peer.directed() && !facts.direct_stop_context() {
        *cached_status = Some(
            chat.attention_status(facts.message.chat.id, facts.sender, facts.now)
                .await,
        );
    }
    let in_context = facts.stop
        && !facts.peer.directed()
        && (facts.direct_stop_context()
            || cached_status.is_some_and(|status| status.initiative_cooling));
    if !in_context {
        return None;
    }
    if facts.message.chat.is_private() {
        chat.clear_followup(facts.message.chat.id).await;
    } else {
        chat.record_stop_at(facts.message.chat.id, facts.sender, facts.now)
            .await;
    }
    Some(facts.outcome(true, Decision::Silent, false))
}

/// Applies peer-directed protection before classifier work.
async fn peer_gate(chat: &ChatConfig, facts: &GateFacts<'_>) -> Option<GateOutcome> {
    if !facts.peer.directed() {
        return None;
    }
    let decision = if facts.followup.active() {
        Decision::Wait
    } else {
        Decision::Silent
    };
    if facts.followup.same() {
        chat.clear_followup_for(facts.message.chat.id, facts.sender)
            .await;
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
    if facts.followup.cross() && !input.bot_mention.is_any() && !facts.third_person_candidate {
        return facts.outcome(false, Decision::Wait, false);
    }
    if facts.unaddressed() && is_short_reaction(&input.prompt) {
        let decision = if facts.followup.cross() {
            Decision::Wait
        } else {
            if facts.followup.same() {
                chat.clear_followup_for(message.chat.id, facts.sender).await;
            }
            Decision::Silent
        };
        return facts.outcome(false, decision, false);
    }
    let directed_request = is_directed_request(&input.prompt);
    let substantive_question = is_substantive_question(&input.prompt);
    let solicited_followup = facts.followup.same()
        && (directed_request || substantive_question || is_choice_answer(&input.prompt));
    let clear_solicited =
        !facts.forwarded.is_forwarded() && input.bot_mention.is_nominative() && directed_request;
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
        followup: facts.followup.active(),
        stop: false,
        chat_kind: if message.chat.is_private() {
            ChatKind::Private
        } else {
            ChatKind::Group
        },
        forwarded: facts.forwarded,
        reply_context: input.reply_context.as_deref(),
        reply_target: input.reply_target,
        bot_mention: input.bot_mention,
        sender: &sender_label,
        wake_name: input.wake_name,
        history: &input.router_history,
    };
    let mut decision = router.decide(facts.settings, &router_input).await;
    let mut initiative = false;
    let directed_request = is_directed_request(&input.prompt);
    let substantive_question = is_substantive_question(&input.prompt);
    let solicited_followup = facts.followup.same()
        && (directed_request || substantive_question || is_choice_answer(&input.prompt));
    let clear_solicited =
        !facts.forwarded.is_forwarded() && input.bot_mention.is_nominative() && directed_request;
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
                chat.clear_followup_for(message.chat.id, facts.sender).await;
            }
            Decision::Wait if facts.followup.same() && facts.peer.evidence() => {
                chat.clear_followup_for(message.chat.id, facts.sender).await;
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

/// Whether the text is a standalone yes/no answer.
fn is_choice_answer(text: &str) -> bool {
    let normalized: String = text
        .to_lowercase()
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .collect();
    matches!(normalized.as_str(), "да" | "нет")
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
