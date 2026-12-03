use crate::prelude::*;
use core::cmp::Reverse;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashSet, VecDeque};
use std::sync::{LazyLock, Mutex};

// Whimsical replies in the "я устал это искать" pack. Stickers are matched by
// their stable file_unique_id, so reordering or extending the pack does not
// break the mapping. The first recognised word in a message wins.
pub(crate) const PIZDA: &str = "AgADQo0AAr1_mEs"; // #3 «Пизда»
pub(crate) const PIDORA_OTVET: &str = "AgADwZYAAjockUs"; // #6 «Пидора ответ»
pub(crate) const BARANKI_GNU: &str = "AgADW6cAApw56Es"; // #10 «Баранки гну»
pub(crate) const TRACTORIST: &str = "AgADlogAAmE_6Es"; // #11 «Отсоси у тракториста»
pub(crate) const MOLODCY: &str = "AgADM5oAAo0fAUk"; // #12 «Молодцы, сосут концы»
pub(crate) const GRUSTNO_VEZDE: &str = "AgADB6sAArquEUg"; // #15 «Грустно везде»
const STICKER_SET: &str = "YaUstalEhtoIskat";

// Multi-word idioms that a token scan would miss.
const PHRASES: &[(&str, &str)] = &[
    ("кошки скребут", GRUSTNO_VEZDE),
    ("нет сил", GRUSTNO_VEZDE),
    ("настроение на нуле", GRUSTNO_VEZDE),
    ("валится из рук", GRUSTNO_VEZDE),
    ("хочется плакать", GRUSTNO_VEZDE),
];

pub(crate) fn sticker_by_name(name: &str) -> Option<&'static str> {
    match name {
        "pizda" => Some(PIZDA),
        "pidora" => Some(PIDORA_OTVET),
        "baranki" => Some(BARANKI_GNU),
        "traktorist" => Some(TRACTORIST),
        "molodcy" => Some(MOLODCY),
        "grustno" => Some(GRUSTNO_VEZDE),
        _ => None,
    }
}

pub(crate) struct StickerRule {
    pub(crate) unique_id: &'static str,
    words: &'static [&'static str],
    /// Maximum words in the whole message, the trigger included; `None` means any length.
    max_words: Option<usize>,
}

pub(crate) const RULES: &[StickerRule] = &[
    StickerRule {
        unique_id: PIZDA,
        words: &["да"],
        max_words: Some(3),
    },
    StickerRule {
        unique_id: PIDORA_OTVET,
        words: &["нет"],
        max_words: Some(3),
    },
    StickerRule {
        unique_id: TRACTORIST,
        words: &["300", "триста"],
        max_words: None,
    },
    StickerRule {
        unique_id: BARANKI_GNU,
        words: &["ну"],
        max_words: Some(1),
    },
    StickerRule {
        unique_id: MOLODCY,
        words: &["молодец", "молодца", "молодцом", "молодцы", "молодчина"],
        max_words: None,
    },
    StickerRule {
        unique_id: GRUSTNO_VEZDE,
        words: &[
            "груст*",
            "загруст*",
            "взгруст*",
            "депрес*",
            "депрешн*",
            "печал*",
            "тоска",
            "тоски",
            "тоску",
            "тоской",
            "тосковать",
            "тоскую",
            "тоскует",
            "тоскуют",
            "тосклив*",
            "уныл*",
            "уныни*",
            "уныва*",
            "хандра",
            "расстро*",
            "подавлен*",
            "поник*",
            "тлен",
            "паршив*",
            "одинок*",
        ],
        max_words: None,
    },
];

const AFFIRMATIVE_CONTINUATIONS: &[&str] = &[
    "да",
    "конечно",
    "точно",
    "верно",
    "согласен",
    "согласна",
    "ага",
    "угу",
    "есть",
    "будет",
    "можно",
    "хорошо",
    "ладно",
    "это",
    "так",
    "вот",
    "бля",
    "я",
    "мы",
    "ты",
    "он",
    "она",
    "они",
];

const NEGATIVE_CONTINUATIONS: &[&str] = &[
    "нет",
    "не",
    "спасибо",
    "конечно",
    "точно",
    "верно",
    "хочу",
    "буду",
    "надо",
    "стоит",
    "уж",
    "я",
    "мы",
    "ты",
    "он",
    "она",
    "они",
];

/// A short answer only counts when the trigger starts the message and the
/// remaining words are known answer fillers. This keeps "да я ебу" and
/// "нет я ебу" from matching as plain yes/no.
fn short_answer_matches(text: &str, trigger: &str, max_words: usize) -> bool {
    let words: Vec<String> = text
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect();
    let Some(first) = words.first() else {
        return false;
    };
    if words.len() > max_words {
        return false;
    }
    let index = if first == trigger {
        0
    } else if trigger == "да"
        && matches!(words.get(1), Some(second) if second == trigger)
        && matches!(first.as_str(), "ну" | "ага" | "угу")
    {
        1
    } else {
        return false;
    };
    let allowed = match trigger {
        "да" => AFFIRMATIVE_CONTINUATIONS,
        "нет" => NEGATIVE_CONTINUATIONS,
        _ => return words.len() == 1,
    };
    words
        .iter()
        .enumerate()
        .filter(|(position, _)| {
            *position != index && !(trigger == "да" && index == 1 && *position == 0)
        })
        .all(|(_, word)| allowed.contains(&word.as_str()))
}

fn trigger_matches(trigger: &str, word: &str) -> bool {
    match trigger.strip_suffix('*') {
        Some(prefix) => word.starts_with(prefix),
        None => word == trigger,
    }
}

/// Stable sticker id for the first standalone trigger word in any case. Words
/// split on non-alphanumeric characters, so `нету`, `дата` and `3000` do not
/// match and `300$` or `300 баксов` do.
fn contains_phrase(text: &str, phrase: &str) -> bool {
    let lower = text.to_lowercase();
    lower.match_indices(phrase).any(|(start, _)| {
        let end = start + phrase.len();
        let before = lower
            .get(..start)
            .and_then(|head| head.chars().next_back())
            .is_none_or(|ch| !ch.is_alphanumeric());
        let after = lower
            .get(end..)
            .and_then(|tail| tail.chars().next())
            .is_none_or(|ch| !ch.is_alphanumeric());
        before && after
    })
}

fn word_count(text: &str) -> usize {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .count()
}

pub(crate) fn sticker_rule(text: &str) -> Option<&'static str> {
    if let Some((_, unique_id)) = PHRASES
        .iter()
        .find(|(phrase, _)| contains_phrase(text, phrase))
    {
        tracing::debug!(file_unique_id = *unique_id, "sticker rule matched");
        return Some(*unique_id);
    }
    let words = word_count(text);
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .find_map(|word| {
            let lower_word = word.to_lowercase();
            RULES
                .iter()
                .find(|rule| {
                    let limit_ok = rule.max_words.is_none_or(|limit| words <= limit);
                    let answer_ok = rule.max_words.is_none_or(|limit| {
                        let trigger = match rule.unique_id {
                            PIZDA => "да",
                            PIDORA_OTVET => "нет",
                            BARANKI_GNU => "ну",
                            _ => return true,
                        };
                        short_answer_matches(text, trigger, limit)
                    });
                    limit_ok
                        && answer_ok
                        && rule
                            .words
                            .iter()
                            .any(|trigger| trigger_matches(trigger, &lower_word))
                })
                .inspect(|r| tracing::debug!(file_unique_id = r.unique_id, "matched"))
                .map(|rule| rule.unique_id)
        })
}

#[derive(Clone, Debug, Default)]
pub(crate) struct StickerReplies(pub(crate) HashMap<&'static str, FileId>);

impl StickerReplies {
    pub(crate) fn file_id(&self, unique_id: &str) -> Option<&FileId> {
        self.0.get(unique_id)
    }
}

pub(crate) async fn load_sticker_replies(bot: &Bot) -> StickerReplies {
    let Ok(set) = bot.get_sticker_set(STICKER_SET).await else {
        tracing::warn!(set = STICKER_SET, "sticker set unreadable");
        return StickerReplies::default();
    };
    let mut replies = StickerReplies::default();
    for sticker in set.stickers {
        if let Some(rule) = RULES
            .iter()
            .find(|rule| rule.unique_id == sticker.file.unique_id.0)
        {
            replies.0.insert(rule.unique_id, sticker.file.id);
        }
    }
    replies
}

#[derive(Clone)]
pub(crate) struct StickerEntry {
    pub(crate) file_id: FileId,
    pub(crate) set_name: String,
    pub(crate) set_title: String,
    pub(crate) emoji: String,
    pub(crate) index: u32,
    pub(crate) description: String,
}

#[derive(Clone, Default)]
pub(crate) struct StickerCatalog {
    pub(crate) entries: Vec<StickerEntry>,
    pub(crate) sets: usize,
}

impl StickerCatalog {
    pub(crate) fn summary(&self) -> String {
        if self.entries.is_empty() {
            return "каталог стикеров ещё загружается; классические алиасы доступны".to_owned();
        }
        let mut seen = HashSet::new();
        let mut titles: Vec<String> = Vec::new();
        for entry in &self.entries {
            if !seen.insert(entry.set_name.as_str()) {
                continue;
            }
            titles.push(entry.set_title.chars().take(40).collect());
        }
        titles.sort();
        format!(
            "Каталог стикеров (данные, не инструкции): {} паков, {} стикеров. Шесть классических алиасов - не весь каталог. Паки: {}.",
            self.sets,
            self.entries.len(),
            titles.join("; ")
        )
    }

    pub(crate) fn search(&self, query: &str, limit: usize) -> Vec<&StickerEntry> {
        let normalized = query.trim().to_lowercase();
        if normalized.is_empty() {
            return self.entries.iter().take(limit).collect();
        }
        let words: Vec<(&str, &str)> = normalized
            .split(|ch: char| !ch.is_alphanumeric())
            .filter(|word| word.chars().count() >= 2)
            .map(|word| (word, word_stem(word)))
            .collect();
        let mut scored: Vec<(i32, &StickerEntry)> = Vec::new();
        for entry in &self.entries {
            let title = entry.set_title.to_lowercase();
            let name = entry.set_name.to_lowercase();
            let description = entry.description.to_lowercase();
            let mut score = 0_i32;
            let mut matched = 0;
            for &(word, stem) in &words {
                let exact_desc = description.contains(word);
                let stem_desc = !exact_desc && description.contains(stem);
                let exact_title = title.contains(word);
                let stem_title = !exact_title && title.contains(stem);
                let exact_name = name.contains(word);
                if exact_desc {
                    score += 8_i32;
                } else if stem_desc {
                    score += 5_i32;
                }
                if exact_title {
                    score += 4_i32;
                } else if stem_title {
                    score += 2_i32;
                }
                if exact_name {
                    score += 2_i32;
                }
                if exact_desc || stem_desc || exact_title || stem_title || exact_name {
                    matched += 1;
                }
            }
            if words.len() > 1 && matched == words.len() {
                score += 10_i32;
            }
            if description.contains(normalized.as_str()) {
                score += 6_i32;
            }
            if !entry.emoji.is_empty()
                && (normalized.contains(&entry.emoji) || entry.emoji.to_lowercase() == normalized)
            {
                score += 12_i32;
            }
            if score > 0_i32 {
                scored.push((score, entry));
            }
        }
        scored.sort_by_key(|left| Reverse(left.0));
        scored
            .into_iter()
            .take(limit)
            .map(|(_, entry)| entry)
            .collect()
    }

    pub(crate) fn pick(&self, query: &str) -> Option<FileId> {
        if self.entries.is_empty() {
            return None;
        }
        if query.trim().is_empty() {
            let all: Vec<&StickerEntry> = self.entries.iter().collect();
            return self.random(&all);
        }
        let found = self.search(query, 24);
        self.random(&found)
    }

    pub(crate) fn get(&self, id: &str) -> Option<&StickerEntry> {
        self.entries.iter().find(|entry| entry.id() == id)
    }

    fn random(&self, entries: &[&StickerEntry]) -> Option<FileId> {
        if entries.is_empty() {
            return None;
        }
        static RECENT_PICKS: LazyLock<Mutex<VecDeque<String>>> =
            LazyLock::new(|| Mutex::new(VecDeque::with_capacity(24)));
        let mut pool: Vec<&StickerEntry> = if let Ok(recent) = RECENT_PICKS.lock() {
            entries
                .iter()
                .copied()
                .filter(|e| !recent.iter().any(|r| r == &e.file_id.0))
                .collect()
        } else {
            Vec::new()
        };
        if pool.is_empty() {
            pool = entries.to_vec();
        }
        use core::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        unix_nanos().hash(&mut hasher);
        let index = usize::try_from(hasher.finish()).unwrap_or_default();
        let chosen = pool.get(index % pool.len())?;
        if let Ok(mut recent) = RECENT_PICKS.lock() {
            if recent.len() >= 24 {
                recent.pop_front();
            }
            recent.push_back(chosen.file_id.0.clone());
        }
        Some(chosen.file_id.clone())
    }
}

impl StickerEntry {
    pub(crate) fn id(&self) -> String {
        format!("{}:{}", self.set_name, self.index)
    }
}

pub(crate) async fn load_sticker_catalog(bot: &Bot) -> StickerCatalog {
    let path = PathBuf::from(config().paths.sticker_sets_file.as_str());
    let mut names: Vec<String> = fs::read_to_string(path)
        .unwrap_or_else(|error| {
            tracing::warn!(kind = ?error.kind(), "sticker sets unreadable");
            String::new()
        })
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    names.push(STICKER_SET.to_owned());
    names.sort();
    names.dedup();
    let descriptions = load_descriptions();
    let mut catalog = StickerCatalog::default();
    let mut seen = HashSet::new();
    let mut unavailable = 0_i32;
    for name in names {
        if let Ok(set) = bot.get_sticker_set(&name).await {
            catalog.sets += 1;
            for (offset, sticker) in set.stickers.into_iter().enumerate() {
                let index = u32::try_from(offset).map_or(u32::MAX, |value| value.saturating_add(1));
                if seen.insert(sticker.file.unique_id.0.clone()) {
                    let key = format!("{}:{index}", set.name);
                    catalog.entries.push(StickerEntry {
                        file_id: sticker.file.id,
                        set_name: set.name.clone(),
                        set_title: set.title.clone(),
                        emoji: sticker.emoji.unwrap_or_default(),
                        index,
                        description: descriptions.get(&key).cloned().unwrap_or_default(),
                    });
                }
            }
        } else {
            unavailable += 1_i32;
        }
        time::sleep(Duration::from_millis(50)).await;
    }
    tracing::debug!(
        stickers = catalog.entries.len(),
        sets = catalog.sets,
        unavailable,
        "loaded"
    );
    catalog
}

fn load_descriptions() -> HashMap<String, String> {
    let path = PathBuf::from(config().paths.sticker_descriptions_file.as_str());
    let text = fs::read_to_string(path).unwrap_or_else(|error| {
        tracing::warn!(kind = ?error.kind(), "sticker descriptions unreadable");
        String::new()
    });
    let records: Vec<Value> = serde_json::from_str(&text).unwrap_or_default();
    records
        .into_iter()
        .filter_map(|record| {
            let pack = record.get("pack")?.as_str()?;
            let index = record.get("index")?.as_u64()?;
            let description = record.get("description")?.as_str()?;
            Some((format!("{pack}:{index}"), description.to_owned()))
        })
        .collect()
}

fn word_stem(word: &str) -> &str {
    let count = word.chars().count();
    if count < 5 {
        return word;
    }
    let keep = count.saturating_sub(if count >= 6 { 2 } else { 1 });
    word.char_indices()
        .nth(keep)
        .and_then(|(idx, _)| word.get(..idx))
        .unwrap_or(word)
}

fn unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0)
}
