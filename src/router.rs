use crate::addressing::{AddressKind, BotMention, ReplyTarget, addresses_other_participant};
use crate::jev::JevClient;
use crate::prelude::*;
pub(crate) use crate::router_gate::{ambient_question, history_needed};
use crate::router_gate::{
    gate_outcome as run_gate_outcome, history_expects_answer, history_has_bot_turn, jev_state,
    third_person_reference,
};
use crate::{
    ChatConfig, ChatRouterSettings, ResolvedChatInput, RouterMode, RouterSettings,
    parse_http_endpoint,
};

/// What the router does with one candidate message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Say nothing.
    Silent,
    /// Hold the message until the addressed participant replies.
    Wait,
    /// Answer the message.
    Reply,
    /// Answer with a sticker.
    Sticker,
}

/// Whether the routing happens in a private or group chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatKind {
    /// A group or supergroup chat.
    Group,
    /// A one-to-one private chat.
    Private,
}

impl ChatKind {
    /// Whether this is a private chat.
    pub(crate) const fn is_private(self) -> bool {
        matches!(self, Self::Private)
    }
}

/// Whether the message was forwarded from another chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Forwarded {
    /// The message is not forwarded.
    No,
    /// The message is forwarded.
    Yes,
}

impl Forwarded {
    /// Whether the message is forwarded.
    pub(crate) const fn is_forwarded(self) -> bool {
        matches!(self, Self::Yes)
    }
}

/// Everything the decision may look at.
///
/// The caller supplies bounded history; the router itself does no database
/// reads and stays O(1) plus one bounded HTTP call.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag enables an independent routing signal"
)]
pub(crate) struct RouterInput<'text> {
    /// The candidate message text.
    pub text: &'text str,
    /// How the message addresses the bot.
    pub address: AddressKind,
    /// The message continues the bot's previous reply.
    pub followup: bool,
    /// The message is a stop phrase.
    pub stop: bool,
    /// Whether the chat is private or a group.
    pub chat_kind: ChatKind,
    /// Whether the message is forwarded.
    pub forwarded: Forwarded,
    /// Text of the message being replied to, if any.
    pub reply_context: Option<&'text str>,
    /// Who the Telegram reply targets.
    pub reply_target: ReplyTarget,
    /// How the message mentions the bot by name.
    pub bot_mention: BotMention,
    /// The message addresses the bot through a generic vocative.
    pub generic_address: bool,
    /// The sender's bounded display label.
    pub sender: &'text str,
    /// The message is only a bot name, a wake word.
    pub wake_name: bool,
    /// Recent chat messages for the classifier, oldest first.
    pub history: &'text str,
}

/// Router decision plus whether it claimed an unsolicited intervention.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GateOutcome {
    /// Resulting router decision.
    pub decision: Decision,
    /// Whether an unsolicited intervention slot was claimed.
    pub initiative: bool,
}
/// The jev client is built whenever its credentials exist, not only when the
/// global mode is `jev`: a single chat can turn the router on while every other
/// chat keeps the historical path.
#[derive(Clone, Default)]
pub(crate) struct Router {
    /// Jev classifier client, when credentials are configured.
    jev: Option<JevClient>,
    /// Concurrency limit shared by jev calls.
    jev_slots: Option<Arc<Semaphore>>,
}

impl Router {
    /// Applies stop, attention, peer, and classifier rules to one message.
    pub(crate) async fn gate_outcome(
        &self,
        settings: ChatRouterSettings,
        chat: &ChatConfig,
        message: &Message,
        input: &ResolvedChatInput,
    ) -> GateOutcome {
        run_gate_outcome(self, settings, chat, message, input).await
    }

    /// Builds a router from an optional classifier and its semaphore.
    pub(crate) const fn new(jev: Option<JevClient>, jev_slots: Option<Arc<Semaphore>>) -> Self {
        Self { jev, jev_slots }
    }

    /// Builds the router from global settings.
    ///
    /// # Errors
    ///
    /// Returns the reason when the global mode is `jev` but credentials or the
    /// endpoint are invalid.
    pub(crate) fn from_config(settings: &RouterSettings) -> Result<Self, String> {
        match Self::client(settings) {
            Ok(router) => Ok(router),
            // A globally enabled router that cannot run is an operator error.
            Err(reason) if settings.mode == RouterMode::Jev => Err(reason),
            Err(reason) => {
                tracing::warn!(
                    reason = %reason,
                    "per-chat jev router unavailable; JEV_API_KEY and router.jev_url enable it"
                );
                Ok(Self::default())
            }
        }
    }

    /// Builds a client from configured credentials.
    ///
    /// # Errors
    ///
    /// Returns the reason when the API key, endpoint, or client setup is
    /// invalid.
    fn client(settings: &RouterSettings) -> Result<Self, String> {
        let (key, url) = jev_endpoint(settings)?;
        let client = JevClient::new(
            url,
            key,
            settings.jev_model.clone(),
            Duration::from_millis(settings.jev_timeout_ms),
            settings.jev_max_response_bytes,
        )?;
        Ok(Self::new(
            Some(client),
            Some(Arc::new(Semaphore::new(settings.jev_concurrency))),
        ))
    }

    /// Applies stop, address, followup, and classifier rules in order.
    pub(crate) async fn decide(
        &self,
        settings: ChatRouterSettings,
        input: &RouterInput<'_>,
    ) -> Decision {
        if input.stop {
            return match settings.mode {
                RouterMode::Off => Decision::Reply,
                RouterMode::Jev => Decision::Silent,
            };
        }
        let addressed = input.address == AddressKind::Explicit
            || (input.address == AddressKind::Named && !input.text.trim().is_empty());
        if settings.mode == RouterMode::Off {
            return Decision::Reply;
        }
        let text = input.text.trim();
        if addressed && (text.is_empty() || expects_answer(text) || text.chars().count() > 140) {
            return Decision::Reply;
        }
        if text.is_empty() {
            return Decision::Silent;
        }
        let rules = decide_rules(input);
        if input.wake_name {
            return self.decide_wake(input, settings, rules, text).await;
        }
        if !addressed && is_short_reaction(text) {
            return Decision::Silent;
        }
        if !addressed
            && !input.bot_mention.is_any()
            && !input.generic_address
            && (input.reply_target.is_other()
                || input.reply_context.is_some()
                || addresses_other(text))
        {
            return if input.followup {
                Decision::Wait
            } else {
                Decision::Silent
            };
        }
        if !addressed && !input.followup && !can_wake_ambient(input, text) {
            return Decision::Silent;
        }
        let decision = self
            .classify_with_slots(input, settings, rules, addressed, text)
            .await;
        tracing::debug!(
            mode = ?settings.mode,
            decision = ?decision,
            followup = input.followup,
            address = ?input.address,
            wake_name = input.wake_name,
            text_len = input.text.chars().count(),
            "router decision"
        );
        decision
    }

    /// Runs the classifier under the shared cap, falling back to `rules` when saturated.
    async fn classify_with_slots(
        &self,
        input: &RouterInput<'_>,
        settings: ChatRouterSettings,
        rules: Decision,
        addressed: bool,
        text: &str,
    ) -> Decision {
        match &self.jev_slots {
            Some(slots) => match slots.try_acquire() {
                Ok(_permit) => {
                    self.classify_jev(input, settings, rules, addressed, text)
                        .await
                }
                Err(_) => rules,
            },
            None => {
                self.classify_jev(input, settings, rules, addressed, text)
                    .await
            }
        }
    }

    /// Resolves a bare wake name; a recent question or bot turn replies without the classifier.
    async fn decide_wake(
        &self,
        input: &RouterInput<'_>,
        settings: ChatRouterSettings,
        rules: Decision,
        text: &str,
    ) -> Decision {
        let history_wake = history_expects_answer(input.history);
        let decision = if history_wake {
            Decision::Reply
        } else {
            let classified = self
                .classify_with_slots(input, settings, rules, false, text)
                .await;
            match classified {
                Decision::Silent => Decision::Silent,
                Decision::Reply | Decision::Wait | Decision::Sticker => Decision::Reply,
            }
        };
        tracing::debug!(
            mode = ?settings.mode,
            decision = ?decision,
            followup = input.followup,
            wake_name = input.wake_name,
            history_wake,
            text_len = input.text.chars().count(),
            "router decision"
        );
        decision
    }

    /// Classifies the message with jev, folding its answer into `rules`.
    async fn classify_jev(
        &self,
        input: &RouterInput<'_>,
        settings: ChatRouterSettings,
        rules: Decision,
        addressed: bool,
        text: &str,
    ) -> Decision {
        match &self.jev {
            Some(client) => match client
                .decide(&jev_state(input), settings.min_confidence)
                .await
            {
                Some(Decision::Sticker) if !input.followup || !lower_has_action_verb(text) => {
                    Decision::Sticker
                }
                Some(Decision::Sticker) => Decision::Reply,
                Some(_) if addressed => Decision::Reply,
                Some(Decision::Silent) if input.followup && rules == Decision::Wait => {
                    Decision::Wait
                }
                Some(decision) => decision,
                None => rules,
            },
            None => rules,
        }
    }
}

/// Credentials the jev client needs, or the reason per-chat `jev` cannot be
/// enabled on this deployment.
///
/// # Errors
///
/// Returns the reason when `JEV_API_KEY` is missing or the endpoint is invalid.
fn jev_endpoint(settings: &RouterSettings) -> Result<(String, Url), String> {
    let key = env::var("JEV_API_KEY")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "JEV_API_KEY is required for the jev router".to_owned())?;
    let url = parse_http_endpoint(&settings.jev_url, "router.jev_url")?;
    Ok((key, url))
}

/// Whether a per-chat `router_mode = "jev"` can work right now. The owner tool
/// and the web settings page refuse to store a mode that would only fall back
/// to the rules table.
pub(crate) fn jev_available() -> bool {
    jev_endpoint(&config().router).is_ok()
}

/// The deterministic table. A bare wake name is the only unaddressed message
/// it answers; everything else must be addressed.
pub(crate) fn decide_rules(input: &RouterInput<'_>) -> Decision {
    if input.stop {
        return Decision::Silent;
    }
    if input.wake_name {
        return Decision::Reply;
    }
    match input.address {
        AddressKind::Explicit => return Decision::Reply,
        AddressKind::Named if !input.text.trim().is_empty() => return Decision::Reply,
        AddressKind::Named => return Decision::Silent,
        AddressKind::None => {}
    }
    if !input.followup {
        return Decision::Silent;
    }
    let text = input.text.trim();
    if text.is_empty() || is_short_reaction(text) {
        return Decision::Silent;
    }
    if input.reply_target.is_other() || input.reply_context.is_some() || addresses_other(text) {
        return Decision::Wait;
    }
    if expects_answer(text) {
        Decision::Reply
    } else {
        Decision::Wait
    }
}

/// Russian question words that mark a request for an answer.
const QUESTION_WORDS: &str = "что че чё чо кто как где когда почему зачем хули нахуя \
    какой какая какие каков сколько скок куда откуда чей чья разве неужели еще ещё \
    алло ало але алё ау што";

/// Imperative verb stems used to detect requests.
const REQUEST_STEMS: &str = "скаж расскаж найд покаж объясн провер сдела напиш перевед \
    посчита помог пришл скин поищ обнов запус постав удал исправ добав сравн cравн подскаж \
    дай напомн нарису состав придум предлож попробу кинь глян оформ созда запиш сохран запомн \
    забуд извин выбер прочит откро разбер поясн изуч посмотри чекн оцен проанализир \
    проресерч заресерч ресерч ресерчн загугл погугл нагугл продолж присыл";

/// Whether the word is an imperative request verb rather than a past-tense form.
fn is_request_verb(w: &str) -> bool {
    const NON_REQUEST_SUFFIXES: &str = "ал ала ало али ял яла яло яли ил ила ило или ул ула уло \
        ули ел ела ело ели аюсь яюсь уюсь юсь тся ться лся лась лось лись";
    let Some(tail) = REQUEST_STEMS
        .split_ascii_whitespace()
        .find_map(|stem| w.strip_prefix(stem))
    else {
        return false;
    };
    !(tail.starts_with('л')
        || NON_REQUEST_SUFFIXES
            .split_ascii_whitespace()
            .any(|suffix| tail.ends_with(suffix)))
}

/// Whether any word of the text is an imperative request verb.
pub(crate) fn lower_has_action_verb(text: &str) -> bool {
    text.to_lowercase()
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .any(is_request_verb)
}

/// Whether the text is addressed to another participant.
pub(crate) fn addresses_other(text: &str) -> bool {
    addresses_other_participant(text, expects_answer(text))
}

/// Whether the text asks for or continues a question.
pub(crate) fn expects_answer(text: &str) -> bool {
    const FOLLOWUP_PREFIXES: &str = "а если \nа про \nа по \nа насчет \nа насчёт \nа без \nа с \n\
        а не \nа давай\nа может\nа щас\nа сейчас\nа теперь\nа тут\nа там\nа ты\nа эту\nа этот\n\
        а это\nа вот \nа другой\nа другая\nа другое\nа другие\nа еще \nа ещё \nи эту\nи этот\n\
        и это\nи вот \nвот эту\nвот этот\nне хочешь\nможет \nдавай ";
    const FOLLOWUP_PHRASES: &str = "твои мысли\nче думаешь\nчё думаешь\nчто думаешь\nкак думаешь\n\
        а не лучше\nа не проще\nа не хочешь\nне лучше ли";
    if text.contains('?') {
        return true;
    }
    let lower = text.to_lowercase();
    if FOLLOWUP_PREFIXES
        .lines()
        .any(|prefix| lower.starts_with(prefix))
        || FOLLOWUP_PHRASES
            .lines()
            .any(|phrase| lower.contains(phrase))
        || is_conjunction_followup(&lower)
    {
        return true;
    }
    has_question_or_request(&lower)
}

/// Whether the text is a short conjunction continuation of the previous turn.
fn is_conjunction_followup(lower: &str) -> bool {
    let Some(rest) = lower
        .strip_prefix("а ")
        .or_else(|| lower.strip_prefix("и "))
    else {
        return false;
    };
    let mut words = rest
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|w| !w.is_empty());
    let Some(first) = words.next() else {
        return false;
    };
    !matches!(
        first,
        "я" | "мы" | "он" | "она" | "они" | "то" | "ну" | "да" | "нет"
    ) && words.count() < 5
}

/// Whether the text contains a question word or a request verb.
pub(crate) fn has_question_or_request(lower: &str) -> bool {
    lower.contains('?')
        || lower
            .split(|ch: char| !ch.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .any(|word| {
                QUESTION_WORDS
                    .split_ascii_whitespace()
                    .any(|question_word| question_word == word)
                    || is_request_verb(word)
            })
}

/// Whether the router's ambient wake rule applies to one input.
fn can_wake_ambient(input: &RouterInput<'_>, text: &str) -> bool {
    if input.forwarded.is_forwarded() {
        return false;
    }
    input.bot_mention.is_any()
        || input.generic_address
        || (third_person_reference(text) && history_has_bot_turn(input.history))
        || ambient_question(
            text,
            input.forwarded.is_forwarded(),
            input.reply_target.is_some() || input.reply_context.is_some(),
            input.bot_mention,
        )
}

/// Acknowledgements that need no reply.
const REACTIONS: &str = "спасибо\nспс\nсяп\nблагодарю\nот души\nне в бровь а в глаз\nахах\nахаха\n\
    хаха\nхахаха\nхех\nлол\nржу\nсмешно\nкруто\nкласс\nтоп\nок\nокей\nоки\nхорошо\nпонял\n\
    понял тебя\nпоняла\nпонятно\nясненько\nпринял\nуслышал\nясно\nладно\nлан\nугу\nага\nну да\n\
    молодец\nбраво\nзачёт\nзачет\nпиздато\nкайф\nнорм\nнормально\nпо факту\nпо факту же\nбаза\n\
    жиза\nбывает\nвсе верно\nвсё верно\nлогично\nсогласен\nсогласна\nименно\nточно\nбля\nблять\n\
    блядь\nпизда\nпиздец\nпиздос\nсука\nебать\nахуеть\nохуеть\nнихуя\nнихера\nжесть\nкапец\n\
    треш\nтрэш\nкринж";
/// Whether the text is a short acknowledgement rather than a request.
pub(crate) fn is_short_reaction(text: &str) -> bool {
    if text.chars().count() > 48 {
        return false;
    }
    let lower = text.to_lowercase();
    let (mut normalized, mut first, mut count) = (String::with_capacity(lower.len()), "", 0_usize);
    for word in lower
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        if count > 0 {
            normalized.push(' ');
        } else {
            first = word;
        }
        normalized.push_str(word);
        count = count.saturating_add(1);
    }
    if count == 0 {
        return text.chars().all(|ch| !ch.is_alphanumeric());
    }
    REACTIONS.lines().any(|reaction| reaction == normalized)
        || normalized.starts_with("ахах")
        || normalized.starts_with("хаха")
        || (count <= 5 && matches!(first, "спасибо" | "благодарю" | "спс") && !expects_answer(text))
}
/// Maximum characters of chat state shown to the classifier.
const MAX_STATE_CHARS: usize = 2000;

/// Bounds what the tiny classifier sees; the router and the reasoning judge
/// share one cap so an enormous message cannot inflate a classification call.
pub(crate) fn clamp_state(value: &str) -> String {
    value.chars().take(MAX_STATE_CHARS).collect()
}
