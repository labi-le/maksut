use crate::*;

/// # Panics
///
/// Panics when any trigger does not map to its sticker.
#[test]
fn sticker_rule_matches_each_trigger_in_any_case() {
    for (text, expected) in [
        ("да", Some(PIZDA)),
        ("дА!", Some(PIZDA)),
        ("да, конечно", Some(PIZDA)),
        ("да это точно", Some(PIZDA)),
        ("НЕТ", Some(PIDORA_OTVET)),
        ("нет, спасибо", Some(PIDORA_OTVET)),
        ("ну", Some(BARANKI_GNU)),
        ("Ну!", Some(BARANKI_GNU)),
        ("ну да", Some(PIZDA)),
        ("ну, 300 рублей", Some(TRACTORIST)),
        ("300", Some(TRACTORIST)),
        ("300$", Some(TRACTORIST)),
        ("300 баксов", Some(TRACTORIST)),
        ("триста рублей", Some(TRACTORIST)),
        ("Молодец", Some(MOLODCY)),
        ("его назвали молодцом", Some(MOLODCY)),
        ("грусть-тоска", Some(GRUSTNO_VEZDE)),
        ("мне грустно", Some(GRUSTNO_VEZDE)),
        ("я грустный", Some(GRUSTNO_VEZDE)),
        ("загрустил", Some(GRUSTNO_VEZDE)),
        ("у меня депрессия", Some(GRUSTNO_VEZDE)),
        ("депрешн", Some(GRUSTNO_VEZDE)),
        ("депресняк", Some(GRUSTNO_VEZDE)),
        ("печально", Some(GRUSTNO_VEZDE)),
        ("тоскливо на душе", Some(GRUSTNO_VEZDE)),
        ("хандра", Some(GRUSTNO_VEZDE)),
        ("расстроился", Some(GRUSTNO_VEZDE)),
        ("подавленное настроение", Some(GRUSTNO_VEZDE)),
        ("на душе кошки скребут", Some(GRUSTNO_VEZDE)),
        ("нет сил вообще", Some(GRUSTNO_VEZDE)),
        ("настроение на нуле", Some(GRUSTNO_VEZDE)),
        ("всё валится из рук", Some(GRUSTNO_VEZDE)),
        ("хочется плакать", Some(GRUSTNO_VEZDE)),
        ("всё тлен", Some(GRUSTNO_VEZDE)),
        ("паршиво", Some(GRUSTNO_VEZDE)),
        ("мне одиноко", Some(GRUSTNO_VEZDE)),
    ] {
        assert_eq!(sticker_rule(text), expected, "{text}");
    }
}

/// # Panics
///
/// Panics when a substring or unrelated number triggers a sticker.
#[test]
fn sticker_rule_ignores_substrings_and_other_numbers() {
    for text in [
        "",
        "нету",
        "дата",
        "данет",
        "прода",
        "интернет",
        "еда",
        "Даниил",
        "медаль",
        "1300",
        "3000",
        "300000",
        "тристаа",
        "печатать",
        "тосканский",
        "молодежный",
        "123",
        "🙂",
        "смеюсь до слёз",
        "я плачу от счастья",
        "нетсилы",
        "тленный",
        "сначала нет, потом да",
        "да это точно так и есть",
        "нет, я не пойду сегодня",
        "ты сказал да вчера вечером",
        "я не знаю, но наверное да",
        "ну и что теперь делать",
        "ну это понятно, а дальше",
        "Ну, погоди",
    ] {
        assert_eq!(
            sticker_rule(text),
            None,
            "{text:?} must not trigger a sticker"
        );
    }
}

/// # Panics
///
/// Panics when the first trigger in the message is not the one selected.
#[test]
fn sticker_rule_takes_the_first_trigger_in_the_message() {
    assert_eq!(sticker_rule("да нет"), None);
    assert_eq!(sticker_rule("ну 300"), Some(TRACTORIST));
    assert_eq!(sticker_rule("да я ебу"), None);
    assert_eq!(sticker_rule("нет я ебу"), None);
    assert_eq!(sticker_rule("да, конечно"), Some(PIZDA));
    assert_eq!(sticker_rule("да это точно"), Some(PIZDA));
    assert_eq!(sticker_rule("да я согласен"), Some(PIZDA));
    assert_eq!(sticker_rule("да похуй"), None);
    assert_eq!(sticker_rule("нет, спасибо"), Some(PIDORA_OTVET));
    assert_eq!(sticker_rule("нет, не хочу"), Some(PIDORA_OTVET));
}

/// # Panics
///
/// Panics when catalog search misses a description or emoji match.
#[test]
fn catalog_searches_descriptions_and_emoji() {
    let catalog = StickerCatalog::for_tests(&[
        ("sad-cat", "pack", "котики", "😢", "грустный кот плачет"),
        ("funny-cat", "pack", "мемы", "😂", "смешной кот смеётся"),
    ]);
    assert_eq!(catalog.search("грустный кот", 10)[0].file_id.0, "sad-cat");
    assert_eq!(catalog.search("грустная кошка", 10)[0].file_id.0, "sad-cat");
    assert_eq!(catalog.search("😂", 10)[0].file_id.0, "funny-cat");
    assert_eq!(catalog.get("pack:1").unwrap().file_id.0, "sad-cat");
    assert!(catalog.pick("грустная").is_some());
    assert!(catalog.pick("").is_some());
    assert!(catalog.pick("зелёный слоник").is_none());
}
