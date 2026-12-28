//! Deterministic recipient resolution for explicit sticker requests.

use crate::chat_recall_plan::{RecallAuthor, load_recall_authors};
use crate::*;

/// Resolved recipient of one explicit sticker request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Recipient {
    /// No named recipient was stated.
    #[default]
    Unspecified,
    /// Explicitly named recipient matched one current-chat author.
    Author(i64),
    /// A named recipient was stated but cannot be verified uniquely.
    Unclear,
}

/// One folded prompt token.
struct Token {
    /// Lowercase token text with `ё` folded to `е`.
    word: String,
    /// Whether the token starts uppercase.
    capitalized: bool,
    /// Lowercase username without `@`.
    handle: Option<String>,
    /// Clause index split on strong punctuation.
    clause: usize,
}

/// Grammatical slot occupied by a recipient token.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// Dative recipient form.
    Dative,
    /// Genitive form after `для` or a message noun.
    Genitive,
}

/// Function words and pronouns that never name a recipient.
const SKIP: &str = "а и ну да но или либо же не ни как так вот уже еще тоже также только лишь ведь даже просто пожалуйста можно нужно надо ок ладно хорошо срочно быстро сейчас потом тут там мне меня тебе тебя его ему её ее ей их им нас нам вас вам них ним ними ней него нее себе себя кому чему нему этому тому всему самому кого чего кем чем кто что почему зачем потому поэтому короче вообще кстати значит вроде наверное кажется реально типа спасибо привет смотри слушай скажи расскажи объясни покажи ответь подожди постой смотрите слушайте скажите расскажите почти более менее сразу вместе если где вполне больше меньше выше ниже раньше позже дальше везде туда сюда эту нашу вашу ночью каждому любому какому такому другому своему моему твоему нашему вашему никому некому";

/// Prepositions that bind a following name outside the recipient slot.
const PREPS: &str = "про о об обо от ото у с со из изо без по при над под перед за в во на до после около возле вместо кроме между через ради благодаря согласно вопреки против среди вокруг вдоль поперек внутри вне мимо напротив для к ко";

/// Imperative roots of sticker-sending actions.
const ACTIONS: &str = "отправь отправля отправить скинь скинуть скидай скидывай кинь кинуть пришли прислать пошли покажи ответь ответить дай давай передай подари нарисуй сгенер сделай";

/// Maximum tokens between a recipient and a following action.
const MAX_BEFORE_ACTION: usize = 4;

/// Maximum explicit recipient slots accepted for one request.
const MAX_CANDIDATES: usize = 4;

/// Whether a token equals an entry in a whitespace-separated list.
fn has_word(list: &str, word: &str) -> bool {
    list.split_whitespace().any(|item| item == word)
}

/// Whether a word starts with a sticker-request action root.
fn is_action(word: &str) -> bool {
    ACTIONS
        .split_whitespace()
        .any(|root| word.starts_with(root))
}

/// Whether a word names a sticker or sticker pack.
fn is_sticker_noun(word: &str) -> bool {
    word.starts_with("стикер") || matches!(word, "стик" | "стики" | "пак" | "паки" | "паков")
}

/// Whether a word names a chat message whose author can be constrained.
fn is_message_noun(word: &str) -> bool {
    word.starts_with("сообщени") || matches!(word, "пост" | "поста")
}

/// Whether a word anchors or links a recipient slot.
fn attracts(word: &str) -> bool {
    is_action(word) || is_sticker_noun(word)
}

/// Whether a word joins recipient list items.
fn is_connector(word: &str) -> bool {
    matches!(word, "и" | "или" | "либо")
}

/// Whether a word can never occupy a recipient slot.
fn ignored(word: &str) -> bool {
    has_word(SKIP, word) || has_word(PREPS, word) || attracts(word)
}

/// Returns the paired closing quote for an opening quote character.
const fn quote_end(character: char) -> Option<char> {
    match character {
        '«' => Some('»'),
        '“' => Some('”'),
        '„' => Some('“'),
        '"' => Some('"'),
        '`' => Some('`'),
        _ => None,
    }
}

/// Builds one token from a raw unquoted word.
fn make_token(raw: &str, clause: usize) -> Option<Token> {
    if let Some(rest) = raw.strip_prefix('@') {
        let valid = !rest.is_empty()
            && rest
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_');
        return valid.then(|| Token {
            word: folded_lower(raw),
            capitalized: false,
            handle: Some(rest.to_ascii_lowercase()),
            clause,
        });
    }
    Some(Token {
        word: folded_lower(raw),
        capitalized: raw.chars().next().is_some_and(char::is_uppercase),
        handle: None,
        clause,
    })
}

/// Splits unquoted text into folded tokens tagged by clause.
fn tokenize(text: &str) -> Vec<Token> {
    let mut closing: Option<char> = None;
    let cleaned: String = text
        .chars()
        .map(|character| {
            if let Some(end) = closing {
                closing = (character != end).then_some(end);
                return ' ';
            }
            if let Some(end) = quote_end(character) {
                closing = Some(end);
                return ' ';
            }
            if matches!(character, '»' | '”') {
                ' '
            } else {
                character
            }
        })
        .collect();
    cleaned
        .split(['.', '!', '?', ';', '\n'])
        .enumerate()
        .flat_map(|(clause, sentence)| {
            sentence
                .split(|character: char| {
                    !(character.is_alphanumeric() || character == '_' || character == '@')
                })
                .filter(|raw| !raw.is_empty())
                .filter_map(move |raw| make_token(raw, clause))
        })
        .collect()
}

/// Folds `ё` to `е`.
const fn fold_yo(character: char) -> char {
    if character == 'ё' { 'е' } else { character }
}

/// Iterates lowercase characters with `ё` folded to `е`.
fn folded_chars(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().flat_map(char::to_lowercase).map(fold_yo)
}

/// Returns the folded lowercase character at a reverse offset.
fn folded_last(text: &str, skip: usize) -> Option<char> {
    text.chars()
        .rev()
        .filter_map(|character| character.to_lowercase().next())
        .map(fold_yo)
        .nth(skip)
}

/// Builds lowercase folded text for storage in a token.
fn folded_lower(text: &str) -> String {
    folded_chars(text).collect()
}

/// One detected recipient slot paired with whether an unmatched token fails closed.
#[derive(Clone, Copy)]
struct Candidate {
    /// Index into the token slice.
    index: usize,
    /// Expected grammatical case.
    slot: Slot,
    /// True for handles, capitalized names, `для`, or explicit message-author slots.
    strict: bool,
}

/// Collects at most four high-confidence recipient slots.
fn candidate_slots(tokens: &[Token]) -> Option<Vec<Candidate>> {
    let mut candidates: Vec<Candidate> = Vec::with_capacity(MAX_CANDIDATES);
    let mut previous_slot: Option<(Slot, usize, bool)> = None;
    let mut prior_slot: Option<(Slot, usize, bool)> = None;
    for (index, token) in tokens.iter().enumerate() {
        let clause = token.clause;
        let previous = index
            .checked_sub(1)
            .and_then(|position| tokens.get(position))
            .filter(|candidate| candidate.clause == clause);
        let next = index
            .checked_add(1)
            .and_then(|position| tokens.get(position))
            .filter(|candidate| candidate.clause == clause);
        let previous_same = previous_slot
            .filter(|(_, slot_clause, _)| *slot_clause == clause)
            .map(|(kind, _, _)| kind);
        let prior_same = prior_slot
            .filter(|(_, slot_clause, _)| *slot_clause == clause)
            .map(|(kind, _, strict)| (kind, strict));
        let prior_kind = prior_same.map(|(kind, _)| kind);
        // «сообщение от 21 ноября» gives a date, not a second recipient.
        let after_message_prep = !token.word.bytes().all(|byte| byte.is_ascii_digit())
            && previous.is_some_and(|candidate| candidate.word == "от")
            && index
                .checked_sub(2)
                .and_then(|position| tokens.get(position))
                .is_some_and(|candidate| {
                    candidate.clause == clause && is_message_noun(&candidate.word)
                });
        let message_author = previous.is_some_and(|candidate| is_message_noun(&candidate.word))
            || after_message_prep
            || (token.handle.is_some()
                && previous.is_some_and(|candidate| candidate.word == "у")
                && tokens.iter().take(index).rev().take(3).any(|word| {
                    word.clause == clause
                        && matches!(word.word.as_str(), "найди" | "поищи" | "отыщи")
                }));
        let explicit_prep = previous.is_some_and(|candidate| candidate.word == "для");
        let slot = if token.handle.is_some() {
            handle_slot(previous, next, previous_same, prior_kind, message_author).or_else(|| {
                if previous.is_some_and(|word| has_word(PREPS, &word.word)) {
                    return None;
                }
                tokens
                    .iter()
                    .skip(index.saturating_add(1))
                    .take(MAX_BEFORE_ACTION)
                    .take_while(|word| word.clause == clause)
                    .any(|word| is_action(&word.word))
                    .then_some(Slot::Dative)
            })
        } else if ignored(&token.word) {
            None
        } else {
            let direct = direct_dative(tokens, index, clause, token, previous, next);
            normal_slot(
                token,
                previous,
                previous_same,
                prior_kind,
                message_author,
                direct,
            )
        };
        let inherited_strict = previous.is_some_and(|candidate| is_connector(&candidate.word))
            && prior_same.is_some_and(|(_, strict)| strict);
        let strict = token.handle.is_some()
            || token.capitalized
            || explicit_prep
            || message_author
            || inherited_strict;
        if let Some(kind) = slot {
            if candidates.len() == MAX_CANDIDATES {
                return None;
            }
            candidates.push(Candidate {
                index,
                slot: kind,
                strict,
            });
        }
        prior_slot = previous_slot;
        previous_slot = slot.map(|kind| (kind, clause, strict));
    }
    Some(candidates)
}

/// Computes a handle recipient slot from surrounding context.
fn handle_slot(
    previous: Option<&Token>,
    next: Option<&Token>,
    previous_same: Option<Slot>,
    prior_same: Option<Slot>,
    message_author: bool,
) -> Option<Slot> {
    if previous.is_some_and(|candidate| candidate.word == "для") || message_author {
        Some(Slot::Genitive)
    } else if previous.is_some_and(|candidate| has_word(PREPS, &candidate.word)) {
        None
    } else if let Some(inherited) = previous_same {
        Some(inherited)
    } else if previous.is_some_and(|candidate| is_connector(&candidate.word))
        && let Some(inherited) = prior_same
    {
        Some(inherited)
    } else if previous.is_some_and(|candidate| attracts(&candidate.word))
        || next.is_some_and(|candidate| attracts(&candidate.word))
    {
        Some(Slot::Dative)
    } else {
        None
    }
}

/// Whether a token is a directly attracted dative recipient.
fn direct_dative(
    tokens: &[Token],
    index: usize,
    clause: usize,
    token: &Token,
    previous: Option<&Token>,
    next: Option<&Token>,
) -> bool {
    if !dative_like(&token.word, token.capitalized) {
        return false;
    }
    if previous.is_some_and(|candidate| attracts(&candidate.word)) {
        return true;
    }
    if !token.capitalized && token.word.ends_with('и') {
        return false;
    }
    next.is_some_and(|candidate| attracts(&candidate.word))
        || tokens
            .iter()
            .skip(index.saturating_add(1))
            .take(MAX_BEFORE_ACTION)
            .take_while(|candidate| candidate.clause == clause)
            .any(|candidate| is_action(&candidate.word))
}

/// Computes a name recipient slot from surrounding context.
fn normal_slot(
    token: &Token,
    previous: Option<&Token>,
    previous_same: Option<Slot>,
    prior_same: Option<Slot>,
    message_author: bool,
    direct: bool,
) -> Option<Slot> {
    if previous.is_some_and(|candidate| candidate.word == "для") || message_author {
        Some(Slot::Genitive)
    } else if previous.is_some_and(|candidate| has_word(PREPS, &candidate.word)) {
        None
    } else if let Some(inherited) = previous_same.and_then(|kind| inherited_slot(kind, token)) {
        Some(inherited)
    } else if previous.is_some_and(|candidate| is_connector(&candidate.word))
        && let Some(inherited) = prior_same.and_then(|kind| inherited_slot(kind, token))
    {
        Some(inherited)
    } else if direct {
        Some(Slot::Dative)
    } else {
        None
    }
}

/// Extends a recipient slot through adjacent name words or list items.
fn inherited_slot(slot: Slot, token: &Token) -> Option<Slot> {
    let name_word = token.capitalized
        || token
            .word
            .chars()
            .next_back()
            .is_some_and(|character| "аяыиь".contains(character));
    match slot {
        Slot::Genitive => name_word.then_some(Slot::Genitive),
        Slot::Dative => (dative_like(&token.word, token.capitalized)
            && (token.capitalized || !token.word.ends_with('и')))
        .then_some(Slot::Dative),
    }
}

/// Whether a token has a dative name shape rather than a neuter or adjective ending.
fn dative_like(word: &str, capitalized: bool) -> bool {
    if word.chars().count() < 2 {
        return false;
    }
    let Some(last) = word.chars().next_back() else {
        return false;
    };
    matches!(last, 'у' | 'ю' | 'е' | 'и')
        && (capitalized
            || !["ие", "ое", "ае", "яе", "ее", "ые", "ую", "юю", "ою"]
                .iter()
                .any(|ending| word.ends_with(*ending)))
}

/// Whether a token stem equals a folded name word with a trailing suffix removed.
fn matches_stripped(token_word: &str, name_word: &str, strip: usize, ending: &str) -> bool {
    let Some(token_stem) = token_word.strip_suffix(ending) else {
        return false;
    };
    let keep = folded_chars(name_word).count().saturating_sub(strip);
    folded_chars(name_word)
        .take(keep)
        .eq(folded_chars(token_stem))
}

/// Whether one author name word matches a token in the requested case.
fn matches_name_form(token_word: &str, name_word: &str, slot: Slot) -> bool {
    let Some(last) = folded_last(name_word, 0) else {
        return false;
    };
    if !folded_chars(name_word).any(|character| ('\u{0400}'..='\u{04FF}').contains(&character)) {
        return folded_chars(token_word).eq(folded_chars(name_word));
    }
    let previous = folded_last(name_word, 1);
    let iya = last == 'я' && previous == Some('и');
    let sibilant = matches!(previous, Some('г' | 'к' | 'х' | 'ж' | 'ч' | 'ш' | 'щ'));
    let (strip, endings): (usize, &[&str]) = match (slot, last) {
        (Slot::Dative | Slot::Genitive, 'я') if iya => (2, &["ии"]),
        (Slot::Dative | Slot::Genitive, 'о' | 'е' | 'и' | 'у' | 'ю' | 'ы' | 'э') => {
            (0, &[""])
        }
        (Slot::Dative, 'й') => (1, &["ю"]),
        (Slot::Dative, 'ь') => (1, &["ю", "и"]),
        (Slot::Dative, 'а' | 'я') => (1, &["е"]),
        (Slot::Dative, 'л') if previous == Some('е') => (2, &["лу"]),
        (Slot::Dative, _) => (0, &["у"]),
        (Slot::Genitive, 'й') => (1, &["я"]),
        (Slot::Genitive, 'ь') => (1, &["я", "и"]),
        (Slot::Genitive, 'а') => {
            if sibilant {
                (1, &["и"])
            } else {
                (1, &["ы"])
            }
        }
        (Slot::Genitive, 'я') => (1, &["и"]),
        (Slot::Genitive, 'л') if previous == Some('е') => (2, &["ла"]),
        (Slot::Genitive, _) => (0, &["а"]),
    };
    endings
        .iter()
        .any(|ending| matches_stripped(token_word, name_word, strip, ending))
}

/// Whether an author matches one candidate slot.
fn author_matches(author: &RecallAuthor, candidate: Candidate, tokens: &[Token]) -> bool {
    let Some(token) = tokens.get(candidate.index) else {
        return false;
    };
    token.handle.as_deref().map_or_else(
        || {
            author
                .name
                .split(|character: char| !character.is_alphanumeric())
                .filter(|word| word.chars().count() >= 2)
                .any(|word| matches_name_form(&token.word, word, candidate.slot))
        },
        |handle| {
            author
                .handle
                .as_deref()
                .is_some_and(|value| value.trim_start_matches('@').eq_ignore_ascii_case(handle))
        },
    )
}

/// Resolves the named recipient of one explicit sticker request.
pub(crate) async fn resolve(
    pool: &SqlitePool,
    chat_id: ChatId,
    current_message_id: i32,
    prompt: &str,
) -> Recipient {
    let tokens = tokenize(prompt);
    let Some(mut candidates) = candidate_slots(&tokens) else {
        return Recipient::Unclear;
    };
    if candidates.is_empty() {
        return Recipient::Unspecified;
    }
    let fallback = if candidates.iter().any(|item| item.strict) {
        Recipient::Unclear
    } else {
        Recipient::Unspecified
    };
    let Ok(lookup) = load_recall_authors(pool, chat_id, current_message_id).await else {
        tracing::warn!("sticker recipient lookup failed");
        return fallback;
    };
    if !lookup.complete {
        return fallback;
    }
    // Keep strict slots; drop lowercase dative words that match no chat author.
    let authors = &lookup.authors;
    candidates.retain(|&item| {
        item.strict
            || authors
                .iter()
                .any(|author| author_matches(author, item, &tokens))
    });
    if candidates.is_empty() {
        return Recipient::Unspecified;
    }
    let mut selected: Option<i64> = None;
    for author in authors {
        if !candidates
            .iter()
            .all(|&item| author_matches(author, item, &tokens))
        {
            continue;
        }
        if selected.is_some_and(|existing| existing != author.id) {
            return Recipient::Unclear;
        }
        selected = Some(author.id);
    }
    selected.map_or(Recipient::Unclear, Recipient::Author)
}
