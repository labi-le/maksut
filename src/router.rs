use crate::addressing::{AddressKind, addresses_other_participant};
use crate::chat_style::is_stop_followup;
use crate::jev::JevClient;
use crate::prelude::*;
use crate::{ChatRouterSettings, RouterMode, RouterSettings, parse_http_endpoint};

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

/// Everything the decision may look at.
///
/// The caller supplies bounded history; the router itself does no database
/// reads and stays O(1) plus one bounded HTTP call.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent routing facts read as named flags at the decision boundary"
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
    /// The chat is private.
    pub private: bool,
    /// The message is forwarded.
    pub forwarded: bool,
    /// Text of the message being replied to, if any.
    pub reply_context: Option<&'text str>,
    /// The message is only a bot name, a wake word.
    pub wake_name: bool,
    /// Recent chat messages for the classifier, oldest first.
    pub history: &'text str,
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

    /// Decides one candidate message for this chat.
    pub(crate) async fn gate(
        &self,
        settings: ChatRouterSettings,
        chat: &crate::ChatConfig,
        message: &Message,
        input: &crate::ResolvedChatInput,
    ) -> Decision {
        let stop = is_stop_followup(&input.prompt)
            && (input.followup || input.prompt.split_whitespace().count() <= 7);
        let sender_id = message.from.as_ref().map(|user| user.id);
        let active_speaker = if settings.mode != RouterMode::Off && input.followup {
            chat.followup_speaker(message.chat.id).await
        } else {
            None
        };
        let cross_speaker_followup = settings.mode != RouterMode::Off
            && input.followup
            && input.address == AddressKind::None
            && !input.wake_name
            && active_speaker.is_some_and(|sp| sp.is_some() && sp != sender_id);
        let decision = if !stop
            && cross_speaker_followup
            && (input.reply_context.is_some()
                || addresses_other(&input.prompt)
                || !expects_answer(&input.prompt))
        {
            Decision::Wait
        } else if settings.mode != RouterMode::Off
            && !stop
            && input.address == AddressKind::None
            && is_short_reaction(&input.prompt)
        {
            Decision::Silent
        } else {
            self.decide(
                settings,
                &RouterInput {
                    text: &input.prompt,
                    address: input.address,
                    followup: input.followup,
                    stop,
                    private: message.chat.is_private(),
                    forwarded: message.forward_origin().is_some(),
                    reply_context: input.reply_context.as_deref(),
                    wake_name: input.wake_name,
                    history: &input.router_history,
                },
            )
            .await
        };
        if settings.mode != RouterMode::Off {
            tracing::info!(
                chat_id = message.chat.id.0,
                msg_id = message.id.0,
                mode = ?settings.mode,
                address = ?input.address,
                followup = input.followup,
                stop,
                wake_name = input.wake_name,
                decision = ?decision,
                "router decision"
            );
        }
        let unaddressed_peer_turn = input.address == AddressKind::None
            && !cross_speaker_followup
            && (input.reply_context.is_some() || addresses_other(&input.prompt));
        if (decision == Decision::Silent && (!cross_speaker_followup || stop))
            || (decision == Decision::Wait && unaddressed_peer_turn)
        {
            chat.clear_followup(message.chat.id).await;
        }
        decision
    }

    /// Applies stop, address, followup, and classifier rules in order.
    pub(crate) async fn decide(
        &self,
        settings: ChatRouterSettings,
        input: &RouterInput<'_>,
    ) -> Decision {
        if input.stop {
            // `off` keeps the historical path, where stop phrases are handled
            // after the model turn; `jev` closes the window at once.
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
        if !addressed && input.followup && matches!(rules, Decision::Reply | Decision::Silent) {
            return rules;
        }
        if !addressed && input.followup && (input.reply_context.is_some() || addresses_other(text))
        {
            return Decision::Wait;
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
    if input.reply_context.is_some() || addresses_other(text) {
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
    проресерч заресерч ресерч ресерчн загугл погугл нагугл";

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
fn lower_has_action_verb(text: &str) -> bool {
    text.to_lowercase()
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .any(is_request_verb)
}

/// Whether the text is addressed to another participant.
fn addresses_other(text: &str) -> bool {
    addresses_other_participant(text, expects_answer(text))
}

/// Whether the text asks for or continues a question.
fn expects_answer(text: &str) -> bool {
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
fn has_question_or_request(lower: &str) -> bool {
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

/// Whether an unaddressed message has the shape that can wake the bot.
pub(crate) fn ambient_question(text: &str, forwarded: bool, has_reply: bool) -> bool {
    let lower = text.to_lowercase();
    !has_reply
        && !forwarded
        && !addresses_other(text)
        && !is_short_reaction(text)
        && !lower.starts_with("[переслано]")
        && (has_question_or_request(&lower)
            || lower.split(|ch: char| !ch.is_alphanumeric()).any(|word| {
                ["бот", "нейронк", "иишк"]
                    .iter()
                    .any(|stem| word.starts_with(stem))
            }))
}

/// Whether the router's ambient wake rule applies to one input.
fn can_wake_ambient(input: &RouterInput<'_>, text: &str) -> bool {
    ambient_question(text, input.forwarded, input.reply_context.is_some())
}

/// Whether the router needs the bounded recent history for this input.
pub(crate) fn history_needed(input: &crate::ResolvedChatInput, forwarded: bool) -> bool {
    input.address == AddressKind::None
        && (input.wake_name
            || (!input.followup
                && ambient_question(&input.prompt, forwarded, input.reply_context.is_some())))
}

/// Whether the recent packet holds a question or a bot turn.
fn history_expects_answer(history: &str) -> bool {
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

/// Acknowledgements that need no reply.
const REACTIONS: &str = "спасибо\nспс\nсяп\nблагодарю\nот души\nне в бровь а в глаз\nахах\nахаха\n\
    хаха\nхахаха\nхех\nлол\nржу\nсмешно\nкруто\nкласс\nтоп\nок\nокей\nоки\nхорошо\nпонял\n\
    понял тебя\nпоняла\nпонятно\nясненько\nпринял\nуслышал\nясно\nладно\nлан\nугу\nага\nну да\n\
    молодец\nбраво\nзачёт\nзачет\nпиздато\nкайф\nнорм\nнормально\nпо факту\nпо факту же\nбаза\n\
    жиза\nбывает\nвсе верно\nвсё верно\nлогично\nсогласен\nсогласна\nименно\nточно\nбля\nблять\n\
    блядь\nпизда\nпиздец\nпиздос\nсука\nебать\nахуеть\nохуеть\nнихуя\nнихера\nжесть\nкапец\n\
    треш\nтрэш\nкринж";
/// Whether the text is a short acknowledgement rather than a request.
fn is_short_reaction(text: &str) -> bool {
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
/// Renders the classifier prompt for one candidate message.
fn jev_state(input: &RouterInput<'_>) -> String {
    let chat = if input.private {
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
    let message = clamp_state(input.text.trim());
    let mut state = format!(
        "чат: {chat}\nобращение: {address}\nокно продолжения: {followup}\nимя отдельным сообщением: {wake_name}"
    );
    if !input.history.is_empty() {
        state.push_str("\nпоследние сообщения:\n");
        state.push_str(&clamp_state(input.history));
    }
    state.push_str("\nсообщение: ");
    state.push_str(&message);
    if let Some(context) = input.reply_context {
        state.push_str("\nконтекст ответа: ");
        state.push_str(&clamp_state(context));
    }
    state
}
