use crate::addressing::{AddressKind, ReplyTarget};
use crate::chat_attention::{AttentionStatus, BranchRelation, BranchScope};
use crate::chat_style::is_stop_followup;
use crate::prelude::{Message, UserId, time};
use crate::router::{
    ChatKind, Decision, Forwarded, GateOutcome, Router, RouterInput, is_short_reaction,
};
use crate::{ChatConfig, ChatRouterSettings, ResolvedChatInput, RouterMode};

mod heuristics;
use heuristics::{
    PeerRelation, directed_generic_bot_request, is_bare_peer_ping, is_choice_answer,
    is_clear_clarification, is_directed_demonstrative_request, is_directed_request,
    is_substantive_question, peer_relation, usable_peer_parent,
};
pub(crate) use heuristics::{
    ambient_question, history_expects_answer, history_has_bot_turn, history_needed, jev_state,
    third_person_reference,
};

/// Maximum characters of the sanitized sender label shown to the classifier.
const MAX_SENDER_CHARS: usize = 120;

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
    /// Relation to live speaker exchanges in the message scope.
    followup: BranchRelation,
    /// Whether a peer reply continues the bot's last question to this sender.
    solicited_clarification: bool,
    /// Relation to another participant.
    peer: PeerRelation,
    /// Prompt-derived evidence signals.
    prompt: PromptSignals,
}

impl<'msg> GateFacts<'msg> {
    /// Collects bounded gate facts, including exchange and clarification state.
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
            chat.branch_relation(scope, sender, explicit_bot_reply)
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
        let bare_peer_ping = !message.chat.is_private()
            && unaddressed
            && !forwarded.is_forwarded()
            && explicit_bot_reply.is_none()
            && !input.bot_mention.is_any()
            && is_bare_peer_ping(&input.prompt);
        let split_peer_ping = if bare_peer_ping {
            chat.record_peer_ping_at(scope, sender, now).await;
            false
        } else if !message.chat.is_private() && unaddressed {
            chat.take_peer_ping_at(scope, sender, now).await
        } else {
            if !message.chat.is_private() {
                chat.clear_peer_ping(scope, sender).await;
            }
            false
        };
        let (peer, peer_vocative) = if unaddressed {
            peer_relation(
                input,
                third_person_candidate,
                generic_request,
                split_peer_ping,
            )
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

/// Applies stop suppression before classifier work.
///
/// # Errors
///
/// Returns an early gate outcome when the sender is suppressed.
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
        bot_mention: input.bot_mention,
        generic_address: facts.prompt.generic_request,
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
