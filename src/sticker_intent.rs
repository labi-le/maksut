//! Sticker request intent and third-party target detection.

/// Action markers for a pure sticker ask, including terse request forms.
const STICKER_ACTIONS: &[&str] = &[
    "скинь",
    "покажи",
    "добавь",
    "кинь",
    "найд",
    "найт",
    "отправь",
    "пришли",
    "давай",
    "ответ",
    "просто",
    "только",
];

/// Verb stems that search chat history for an old message.
const STICKER_SEARCH_VERBS: &[&str] = &["найд", "найт", "поищ", "отыщ", "ищ"];

/// Verb stems that select an already found message.
const STICKER_SELECT_VERBS: &[&str] = &["выбер", "выбир", "выбра"];

/// Nouns that name the old chat message selected as the reply target.
const STICKER_MESSAGE_NOUNS: &[&str] = &["сообщ", "пост", "репла", "коммент", "мессаг", "оригинал"];

/// Tool that searches this chat's history for old messages.
const CHAT_SEARCH_TOOL: &str = "chat_search";

/// Tool that selects one found message as the reply target.
const SELECT_REPLY_TARGET_TOOL: &str = "select_reply_target";

/// Sentinel emitted in place of each removed non-empty quote.
const QUOTE_MARKER: &str = "\u{0}";

/// Clause separators for the sticker-only check.
const CLAUSE_SEPARATORS: [char; 7] = ['.', '!', ';', ',', ':', '\n', '—'];

/// Words that split a segment into clauses.
const CONJUNCTIONS: &[&str] = &["и", "а", "но", "плюс", "потом", "затем", "также"];

/// The classification saw an explicit sticker noun.
const STATE_SEEN_STICKER: u8 = 1;
/// At least one clause disallowed sticker-only intent.
const STATE_ONLY_FAILED: u8 = 1 << 1;
/// At least one clause disallowed bare-sticker intent.
const STATE_BARE_FAILED: u8 = 1 << 2;
/// The request targets another message or participant.
const STATE_TARGET: u8 = 1 << 3;
/// The request explicitly searches or selects an old chat message.
const STATE_SEARCHES_HISTORY: u8 = 1 << 4;

/// Intent flag for sticker-only requests.
const INTENT_ONLY: u8 = 1;
/// Intent flag for third-party target requests.
const INTENT_TARGET: u8 = 1 << 1;
/// Intent flag for bare standalone sticker requests.
const INTENT_BARE: u8 = 1 << 2;
/// Intent flag for explicit chat history search/selection requests.
const INTENT_SEARCHES_HISTORY: u8 = 1 << 3;
/// Intent flag for a non-negated sticker action and noun.
const INTENT_REQUEST: u8 = 1 << 4;

/// Normalized sticker request classification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StickerIntent {
    /// Packed intent flags.
    flags: u8,
}

impl StickerIntent {
    /// Whether the message asks only for a sticker.
    pub(crate) const fn is_only(self) -> bool {
        self.flags & INTENT_ONLY != 0
    }

    /// Whether the request explicitly targets another message or participant.
    pub(crate) const fn has_target(self) -> bool {
        self.flags & INTENT_TARGET != 0
    }

    /// Whether the request is a bare standalone sticker ask.
    pub(crate) const fn is_bare(self) -> bool {
        self.flags & INTENT_BARE != 0
    }

    /// Whether the request explicitly searches or selects an old chat message.
    pub(crate) const fn searches_history(self) -> bool {
        self.flags & INTENT_SEARCHES_HISTORY != 0
    }

    /// Whether the message contains a non-negated sticker action and noun.
    pub(crate) const fn has_request(self) -> bool {
        self.flags & INTENT_REQUEST != 0
    }
}

/// Classifies one sticker request from a single normalized pass.
pub(crate) fn classify_sticker_request(text: &str) -> StickerIntent {
    if !contains_sticker_stem(text) {
        return StickerIntent::default();
    }
    let lowered = lowercase_unquoted(text);
    let mut has_noun = false;
    let mut has_action = false;
    let mut negated = false;
    let mut state = 0_u8;
    for segment in lowered.split(CLAUSE_SEPARATORS) {
        let mut flags = ClauseFlags::default();
        let mut previous = "";
        for word in segment.split_whitespace() {
            let bare = word_stem(word);
            has_noun |= is_sticker_noun(bare);
            has_action |= STICKER_ACTIONS.iter().any(|action| bare.contains(action));
            negated |= matches!(
                bare,
                "не" | "нет" | "нельзя" | "перестань" | "перестал" | "перестаньте" | "хватит"
            );
            if CONJUNCTIONS.contains(&bare) {
                if flags.words > 0 {
                    finish_clause(&flags, &mut state);
                }
                flags = ClauseFlags::default();
                previous = "";
                continue;
            }
            flags.push(word, bare, previous);
            if word != QUOTE_MARKER {
                previous = bare;
            }
        }
        if flags.words > 0 {
            finish_clause(&flags, &mut state);
        }
    }
    if !(has_noun && has_action && !negated) {
        return StickerIntent::default();
    }
    let only =
        !lowered.contains('?') && state & STATE_SEEN_STICKER != 0 && state & STATE_ONLY_FAILED == 0;
    let target = state & STATE_TARGET != 0;
    let bare = only && !target && state & STATE_BARE_FAILED == 0;
    let searches_history = state & STATE_SEARCHES_HISTORY != 0;
    let mut flags = INTENT_REQUEST;
    if only {
        flags |= INTENT_ONLY;
    }
    if target {
        flags |= INTENT_TARGET;
    }
    if bare {
        flags |= INTENT_BARE;
    }
    if searches_history {
        flags |= INTENT_SEARCHES_HISTORY;
    }
    StickerIntent { flags }
}

/// Folds one completed clause into the aggregate intent state.
const fn finish_clause(flags: &ClauseFlags, state: &mut u8) {
    let seen_sticker = *state & STATE_SEEN_STICKER != 0;
    let sticker = flags.has(ClauseFlags::STICKER);
    let workflow = flags.workflow_target();
    let only_allowed = sticker || workflow || (!seen_sticker && flags.words <= 1);
    if !only_allowed {
        *state |= STATE_ONLY_FAILED;
    }
    let bare_allowed = !flags.has(ClauseFlags::UNEXPECTED) || (!seen_sticker && flags.words == 1);
    if !bare_allowed {
        *state |= STATE_BARE_FAILED;
    }
    if sticker {
        *state |= STATE_SEEN_STICKER;
    }
    if flags.targets_other() {
        *state |= STATE_TARGET;
    }
    if workflow {
        *state |= STATE_SEARCHES_HISTORY;
    }
}

/// Features of one clause split from the normalized message.
#[derive(Default)]
struct ClauseFlags {
    /// Words outside removed quotes.
    words: usize,
    /// Packed clause feature bits.
    flags: u16,
}

impl ClauseFlags {
    /// Explicit sticker noun.
    const STICKER: u16 = 1;
    /// Sticker noun or request action.
    const ACTION: u16 = 1 << 1;
    /// Chat history search or selection verb.
    const HISTORY_VERB: u16 = 1 << 2;
    /// Old-message noun.
    const MESSAGE: u16 = 1 << 3;
    /// Pronoun pointing at a message or participant.
    const POINTER: u16 = 1 << 4;
    /// Quoted message, author handle or date qualifier.
    const QUALIFIER: u16 = 1 << 5;
    /// Explicit chat search or reply-target tool name.
    const TOOL: u16 = 1 << 6;
    /// Dative recipient or `на него`-style target.
    const DATIVE: u16 = 1 << 7;
    /// Word outside the standalone sticker vocabulary.
    const UNEXPECTED: u16 = 1 << 8;

    /// Whether any of the requested feature bits is present.
    const fn has(&self, flag: u16) -> bool {
        self.flags & flag != 0
    }

    /// Whether the clause searches for or selects an old message.
    const fn workflow_target(&self) -> bool {
        self.has(Self::TOOL)
            || (self.has(Self::HISTORY_VERB)
                && (self.has(Self::MESSAGE)
                    || (!self.has(Self::STICKER)
                        && (self.has(Self::POINTER) || self.has(Self::QUALIFIER)))))
    }

    /// Whether the clause names or points at another message or participant.
    const fn targets_other(&self) -> bool {
        self.has(Self::DATIVE)
            || self.workflow_target()
            || (self.has(Self::MESSAGE) && self.has(Self::POINTER) && self.has(Self::ACTION))
    }

    /// Adds one non-conjunction word to this clause.
    fn push(&mut self, raw: &str, bare: &str, previous: &str) {
        if raw == QUOTE_MARKER {
            self.flags |= Self::QUALIFIER;
            return;
        }
        self.words = self.words.saturating_add(1);
        let sticker = is_sticker_noun(bare);
        if sticker {
            self.flags |= Self::STICKER;
        }
        if sticker || STICKER_ACTIONS.iter().any(|action| bare.contains(action)) {
            self.flags |= Self::ACTION;
        }
        if STICKER_SEARCH_VERBS.iter().any(|verb| bare.contains(verb))
            || STICKER_SELECT_VERBS.iter().any(|verb| bare.contains(verb))
        {
            self.flags |= Self::HISTORY_VERB;
        }
        if STICKER_MESSAGE_NOUNS.iter().any(|noun| bare.contains(noun)) {
            self.flags |= Self::MESSAGE;
        }
        if is_pointer(bare) {
            self.flags |= Self::POINTER;
        }
        if is_author(raw, bare, previous) || is_date_word(bare) {
            self.flags |= Self::QUALIFIER;
        }
        if bare == CHAT_SEARCH_TOOL || bare == SELECT_REPLY_TARGET_TOOL {
            self.flags |= Self::TOOL;
        }
        if is_dative_target(bare, previous)
            || (previous == "на" && matches!(bare, "него" | "неё" | "нее" | "них"))
        {
            self.flags |= Self::DATIVE;
        }
        if !is_bare_word(bare) {
            self.flags |= Self::UNEXPECTED;
        }
    }
}

/// Whether a word is a third-person recipient pronoun for the target.
fn is_dative_target(word: &str, previous: &str) -> bool {
    match word {
        "ему" | "им" | "нему" => true,
        "ей" | "ней" | "ним" => !matches!(
            previous,
            "с" | "со" | "за" | "над" | "под" | "перед" | "между"
        ),
        _ => false,
    }
}

/// Whether a word points at a message or participant.
fn is_pointer(word: &str) -> bool {
    matches!(
        word,
        "его"
            | "её"
            | "ее"
            | "их"
            | "него"
            | "неё"
            | "нее"
            | "них"
            | "то"
            | "тот"
            | "та"
            | "тому"
            | "той"
            | "это"
            | "этот"
            | "эта"
    )
}

/// Whether a word identifies an author by handle or preposition phrase.
fn is_author(raw: &str, bare: &str, previous: &str) -> bool {
    if raw.starts_with('@') && bare.len() > 1 {
        return true;
    }
    matches!(previous, "у" | "от")
        && bare.len() >= 3
        && bare.chars().any(char::is_alphabetic)
        && !matches!(
            bare,
            "меня"
                | "тебя"
                | "него"
                | "нее"
                | "неё"
                | "нас"
                | "вас"
                | "них"
                | "себя"
                | "этого"
                | "того"
        )
}

/// Whether a word supplies an author or date style history-search qualifier.
fn is_date_word(word: &str) -> bool {
    is_month_word(word) || matches!(word, "вчера" | "позавчера") || is_numeric_date(word)
}

/// Whether a word is a Russian month name form.
fn is_month_word(word: &str) -> bool {
    const STEMS: &[&str] = &[
        "январ",
        "феврал",
        "март",
        "апрел",
        "июн",
        "июл",
        "август",
        "сентябр",
        "октябр",
        "ноябр",
        "декабр",
    ];
    if matches!(word, "май" | "мая" | "маю" | "маем" | "мае" | "маи") {
        return true;
    }
    STEMS.iter().any(|stem| {
        word.strip_prefix(stem).is_some_and(|ending| {
            matches!(
                ending,
                "" | "ь" | "я" | "е" | "ю" | "ем" | "и" | "а" | "у" | "ом" | "ы"
            )
        })
    })
}

/// Whether a word is a numeric date with slash, dot or hyphen separators.
fn is_numeric_date(word: &str) -> bool {
    let (separator, minimum_parts) = if word.contains('/') {
        ('/', 2)
    } else if word.contains('.') {
        ('.', 2)
    } else if word.contains('-') {
        ('-', 3)
    } else {
        return false;
    };
    let mut parts = 0_usize;
    for part in word.split(separator) {
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }
        parts = parts.saturating_add(1);
    }
    parts >= minimum_parts
}

/// Whether a word is an explicit sticker noun, excluding pack names.
fn is_sticker_noun(word: &str) -> bool {
    word.strip_prefix("стикер").is_some_and(|ending| {
        matches!(
            ending,
            "" | "а" | "у" | "ом" | "е" | "ы" | "ов" | "ам" | "ами" | "ах"
        )
    })
}

/// Whether a word belongs to a bare sticker request without a recipient.
fn is_bare_word(word: &str) -> bool {
    is_sticker_noun(word)
        || STICKER_ACTIONS.iter().any(|action| word.contains(action))
        || matches!(
            word,
            "без"
                | "текста"
                | "подписи"
                | "слов"
                | "комментариев"
                | "мне"
                | "пожалуйста"
                | "сейчас"
        )
}

/// Trims surrounding punctuation from one whitespace-separated word.
fn word_stem(word: &str) -> &str {
    word.trim_matches(|ch: char| !ch.is_alphanumeric())
}

/// Cheap allocation-free prefilter for a Cyrillic `стикер` stem.
fn contains_sticker_stem(text: &str) -> bool {
    text.split(|ch: char| !ch.is_alphanumeric()).any(|word| {
        let mut letters = word.chars();
        let Some(first) = letters.next() else {
            return false;
        };
        if !matches!(first, 'с' | 'С') {
            return false;
        }
        "тикер".chars().all(|stem| {
            letters
                .next()
                .is_some_and(|letter| letter.to_lowercase().eq(stem.to_lowercase()))
        })
    })
}

/// Lowercases text outside quotes and replaces each non-empty quote with a marker.
fn lowercase_unquoted(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut closing = None;
    let mut quoted = false;
    let mut previous_digit = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(quote) = closing {
            if ch == quote {
                closing = None;
                if quoted {
                    output.push(' ');
                    output.push_str(QUOTE_MARKER);
                    output.push(' ');
                    quoted = false;
                }
            } else {
                quoted |= !ch.is_whitespace();
            }
            continue;
        }
        match ch {
            '"' => {
                closing = Some('"');
                previous_digit = false;
            }
            '«' => {
                closing = Some('»');
                previous_digit = false;
            }
            '“' => {
                closing = Some('”');
                previous_digit = false;
            }
            '`' => {
                closing = Some('`');
                previous_digit = false;
            }
            '.' if previous_digit && chars.peek().is_some_and(char::is_ascii_digit) => {
                output.push('/');
                previous_digit = false;
            }
            _ => {
                output.extend(ch.to_lowercase());
                previous_digit = ch.is_ascii_digit();
            }
        }
    }
    output
}
