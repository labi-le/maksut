//! Conversational chatter filter for proactive chat-history recall.
//!
//! Short vocative banter, flame, and conversational remarks (`ты где`,
//! `что скажешь`, `сосал?`, `нах пошел`) carry no substantive topic or history
//! cue; embedding them pulls random short rows from Qdrant above `0.25`.

use crate::addressing::BOT_NAME_FORMS;

/// Maximum substantive non-chatter words considered "short banter" when no
/// explicit history cue, author filter, or date filter is present.
const MAX_BANTER_WORDS: usize = 5;

/// Minimum character length of an uncommon content word that keeps a short
/// prompt eligible for recall without a question mark or history cue.
const MIN_SUBSTANTIVE_WORD_CHARS: usize = 4;

/// Words that signal an actual lookup into earlier chat messages.
const HISTORY_CUE_PREFIXES: &[&str] = &[
    "вчер",
    "позавчер",
    "раньш",
    "ране",
    "тогд",
    "давн",
    "прошл",
    "недавн",
    "помн",
    "вспомн",
    "писал",
    "скидыв",
    "кидал",
    "говор",
    "сказал",
    "обсужд",
    "спор",
    "обещ",
    "истори",
    "архив",
    "лог",
    "цитат",
    "ссылк",
    "скри",
    "фотк",
    "видео",
    "стикер",
    "файл",
    "пост",
    "тред",
    "ветк",
    "сообщ",
];

/// Conversational pronouns, particles, verbs, and short flame/banter stems
/// that carry no topic for historical retrieval on their own.
const CHATTER_WORDS: &[&str] = &[
    "а",
    "ну",
    "да",
    "не",
    "нет",
    "ни",
    "но",
    "же",
    "ли",
    "бы",
    "то",
    "уж",
    "вон",
    "вот",
    "тут",
    "там",
    "где",
    "куда",
    "откуда",
    "когда",
    "зачем",
    "почему",
    "хули",
    "нахуя",
    "чего",
    "че",
    "чо",
    "шо",
    "что",
    "кто",
    "как",
    "какой",
    "какая",
    "какие",
    "какого",
    "сколько",
    "чей",
    "чья",
    "чье",
    "это",
    "эту",
    "этот",
    "эти",
    "этих",
    "этим",
    "этого",
    "эта",
    "тоже",
    "даже",
    "просто",
    "только",
    "вообще",
    "короче",
    "кстати",
    "ладно",
    "ок",
    "окей",
    "понял",
    "ясно",
    "спасибо",
    "плиз",
    "пж",
    "привет",
    "ку",
    "здарова",
    "здорово",
    "алло",
    "але",
    "эй",
    "ау",
    "блин",
    "бля",
    "блять",
    "блядь",
    "сука",
    "нах",
    "нахуй",
    "нахер",
    "хер",
    "хуй",
    "хуйня",
    "хуйню",
    "хуйней",
    "пиздец",
    "пизда",
    "ебать",
    "ебало",
    "завали",
    "заткнись",
    "молчи",
    "отъебись",
    "иди",
    "пошел",
    "пошёл",
    "сосал",
    "соси",
    "лох",
    "чмо",
    "даун",
    "дебил",
    "клоун",
    "бот",
    "ботик",
    "робот",
    "нейронка",
    "иишка",
    "жестянка",
    "цундерка",
    "кент",
    "кентуха",
    "брат",
    "бро",
    "чел",
    "мужик",
    "малыш",
    "сладкий",
    "зайка",
    "пупсик",
    "я",
    "меня",
    "мне",
    "мной",
    "ты",
    "тебя",
    "тебе",
    "тобой",
    "вы",
    "вас",
    "вам",
    "вами",
    "мы",
    "нас",
    "нам",
    "нами",
    "он",
    "она",
    "оно",
    "они",
    "его",
    "ему",
    "ей",
    "им",
    "их",
    "ними",
    "себя",
    "себе",
    "собой",
    "мой",
    "моя",
    "мое",
    "моё",
    "мои",
    "твой",
    "твоя",
    "твое",
    "твоё",
    "твои",
    "свой",
    "своя",
    "свои",
    "наш",
    "ваш",
    "все",
    "всё",
    "всем",
    "всех",
    "сам",
    "сама",
    "сами",
    "такой",
    "такая",
    "такое",
    "такие",
    "так",
    "тут",
    "здесь",
    "сейчас",
    "щас",
    "ща",
    "сегодня",
    "опять",
    "снова",
    "уже",
    "еще",
    "ещё",
    "или",
    "и",
    "в",
    "во",
    "на",
    "за",
    "по",
    "из",
    "от",
    "до",
    "со",
    "с",
    "у",
    "к",
    "ко",
    "о",
    "об",
    "про",
    "для",
    "без",
    "под",
    "над",
    "при",
    "через",
    "между",
    "есть",
    "был",
    "была",
    "были",
    "было",
    "будет",
    "будешь",
    "буду",
    "можешь",
    "можете",
    "могу",
    "надо",
    "нужно",
    "хочу",
    "хочешь",
    "думаешь",
    "считаешь",
    "знаешь",
    "скажи",
    "скажешь",
    "ответь",
    "ответишь",
    "сделай",
    "глянь",
    "посмотри",
    "чекни",
    "поясни",
    "объясни",
    "расскажи",
    "помоги",
    "давай",
    "делаешь",
    "несешь",
    "несёшь",
    "пишешь",
    "гонишь",
    "лепишь",
    "выдумал",
    "несете",
    "спишь",
    "живой",
    "жив",
    "норм",
    "нормально",
    "хорошо",
    "плохо",
    "реально",
    "серьезно",
    "серьёзно",
    "правда",
    "точно",
];

/// Collapses consecutive duplicate characters so stretched names (`максууут`) match.
fn fold_repeats(word: &str) -> String {
    let mut folded = String::with_capacity(word.len());
    let mut previous = None;
    for ch in word.chars() {
        if previous != Some(ch) {
            folded.push(ch);
            previous = Some(ch);
        }
    }
    folded
}

/// Whether `word` is a bot self-name form (`максут`, `максутик`, `maksut`, ...).
pub(crate) fn is_bot_self_name(word: &str) -> bool {
    let folded = fold_repeats(word);
    BOT_NAME_FORMS.contains(&folded.as_str())
}

/// Whether a planned query with no explicit author/date filter is pure short
/// conversational banter or flame rather than a topical/historical query.
pub(crate) fn is_low_signal_query(query: &str, has_author: bool, has_date: bool) -> bool {
    if has_author || has_date {
        return false;
    }
    let mut total_words = 0_usize;
    let mut topic_words = 0_usize;
    for raw in query.split(|ch: char| !ch.is_alphanumeric()) {
        if raw.is_empty() {
            continue;
        }
        let word = raw.to_lowercase();
        if is_bot_self_name(&word) {
            continue;
        }
        total_words = total_words.saturating_add(1);
        if HISTORY_CUE_PREFIXES
            .iter()
            .any(|prefix| word.starts_with(prefix))
        {
            return false;
        }
        if total_words > MAX_BANTER_WORDS {
            return false;
        }
        let has_digit = word.chars().any(|ch| ch.is_ascii_digit());
        let is_chatter = CHATTER_WORDS.contains(&word.as_str());
        if !is_chatter && (has_digit || word.chars().count() >= MIN_SUBSTANTIVE_WORD_CHARS) {
            topic_words = topic_words.saturating_add(1);
        }
    }
    topic_words == 0
}
