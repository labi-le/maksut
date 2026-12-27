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

/// Verbs that select an old chat message as the reply target.
const STICKER_TARGET_VERBS: &[&str] = &[
    "найд",
    "найт",
    "поищ",
    "отыщ",
    "ищ",
    "выбер",
    "выбир",
    "выбра",
];

/// Nouns that name the old chat message selected as the reply target.
const STICKER_MESSAGE_NOUNS: &[&str] = &["сообщ", "пост", "репла", "коммент", "мессаг"];

/// Clause separators for the sticker-only check.
const CLAUSE_SEPARATORS: [char; 7] = ['.', '!', ';', ',', ':', '\n', '—'];

/// Words that split a segment into clauses.
const CONJUNCTIONS: &[&str] = &["и", "а", "но", "плюс", "потом", "затем", "также"];

/// Normalized sticker request classification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StickerIntent {
    /// Whether the message asks only for a sticker.
    only: bool,
    /// Whether the request explicitly targets another message or participant.
    target: bool,
}

impl StickerIntent {
    /// Whether the message asks only for a sticker.
    pub(crate) const fn is_only(self) -> bool {
        self.only
    }

    /// Whether the request explicitly targets another message or participant.
    pub(crate) const fn has_target(self) -> bool {
        self.target
    }
}

/// Classifies one sticker request from a single normalized pass.
pub(crate) fn classify_sticker_request(text: &str) -> StickerIntent {
    let lowered = lowercase_unquoted(text);
    if !sticker_action_and_noun(&lowered) {
        return StickerIntent::default();
    }
    StickerIntent {
        only: !lowered.contains('?') && sticker_only_lowered(&lowered),
        target: sticker_target_lowered(&lowered),
    }
}

/// Whether the normalized message asks only for a sticker.
fn sticker_only_lowered(lowered: &str) -> bool {
    let mut seen_sticker = false;
    for segment in lowered.split(CLAUSE_SEPARATORS) {
        let mut words = 0_usize;
        let mut sticker = false;
        let mut target_verb = false;
        let mut target_noun = false;
        for word in segment.split_whitespace() {
            let bare = word.trim_matches(|ch: char| !ch.is_alphanumeric());
            if CONJUNCTIONS.contains(&bare) {
                if words > 0
                    && !sticker_clause_ok(
                        words,
                        sticker,
                        target_verb && target_noun,
                        &mut seen_sticker,
                    )
                {
                    return false;
                }
                words = 0;
                sticker = false;
                target_verb = false;
                target_noun = false;
                continue;
            }
            words = words.saturating_add(1);
            sticker |= is_sticker_noun(bare);
            target_verb |= STICKER_TARGET_VERBS.iter().any(|verb| bare.contains(verb));
            target_noun |= STICKER_MESSAGE_NOUNS.iter().any(|noun| bare.contains(noun));
        }
        if words > 0
            && !sticker_clause_ok(
                words,
                sticker,
                target_verb && target_noun,
                &mut seen_sticker,
            )
        {
            return false;
        }
    }
    seen_sticker
}

/// Whether the normalized request explicitly targets another message or participant.
fn sticker_target_lowered(lowered: &str) -> bool {
    for segment in lowered.split(CLAUSE_SEPARATORS) {
        let mut previous = "";
        let mut message = false;
        let mut search = false;
        let mut pointer = false;
        let mut sticker = false;
        for word in segment.split_whitespace() {
            let bare = word.trim_matches(|ch: char| !ch.is_alphanumeric());
            if CONJUNCTIONS.contains(&bare) {
                if message && (search || (pointer && sticker)) {
                    return true;
                }
                previous = "";
                message = false;
                search = false;
                pointer = false;
                sticker = false;
                continue;
            }
            if is_dative_target(bare, previous) {
                return true;
            }
            if previous == "на" && matches!(bare, "него" | "неё" | "нее" | "них") {
                return true;
            }
            message |= STICKER_MESSAGE_NOUNS.iter().any(|noun| bare.contains(noun));
            search |= STICKER_TARGET_VERBS.iter().any(|verb| bare.contains(verb));
            pointer |= matches!(
                bare,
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
            );
            sticker |=
                is_sticker_noun(bare) || STICKER_ACTIONS.iter().any(|action| bare.contains(action));
            previous = bare;
        }
        if message && (search || (pointer && sticker)) {
            return true;
        }
    }
    false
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

/// Whether the message has an explicit sticker noun and a request action.
fn sticker_action_and_noun(lowered: &str) -> bool {
    let mut has_noun = false;
    let mut has_action = false;
    let mut negated = false;
    for word in lowered.split_whitespace() {
        let bare = word.trim_matches(|ch: char| !ch.is_alphanumeric());
        has_noun |= is_sticker_noun(bare);
        has_action |= STICKER_ACTIONS.iter().any(|action| bare.contains(action));
        negated |= matches!(
            bare,
            "не" | "нет" | "нельзя" | "перестань" | "перестал" | "перестаньте" | "хватит"
        );
    }
    has_noun && has_action && !negated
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

/// Whether a clause is the sticker ask, its target selection, or leading address.
const fn sticker_clause_ok(
    words: usize,
    sticker: bool,
    target: bool,
    seen_sticker: &mut bool,
) -> bool {
    let allowed = sticker || target || (!*seen_sticker && words <= 1);
    *seen_sticker |= sticker;
    allowed
}

/// Lowercases text outside quoted segments in one allocation.
fn lowercase_unquoted(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut closing = None;
    for ch in text.chars() {
        if let Some(quote) = closing {
            if ch == quote {
                closing = None;
            }
            continue;
        }
        match ch {
            '"' => closing = Some('"'),
            '«' => closing = Some('»'),
            '“' => closing = Some('”'),
            '`' => closing = Some('`'),
            _ => output.extend(ch.to_lowercase()),
        }
    }
    output
}
