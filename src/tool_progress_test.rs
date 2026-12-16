use crate::*;

/// # Panics
///
/// Panics when a shared phase text changes without updating the contract.
#[test]
fn shared_phase_texts_match_the_contract() {
    assert_eq!(tool_progress::processing_text(), "Обрабатываю результаты");
    assert_eq!(tool_progress::answer_text(), "Формирую ответ");
}

/// # Panics
///
/// Panics when a hostile phase is not reduced to one bounded plain line.
#[test]
fn phase_text_sanitizes_and_bounds_untrusted_fragments() {
    let cleaned = tool_progress::phase_text("🌐 <b>host</b>\n@user\u{202e} [x]");
    assert_eq!(cleaned, "🌐 host user (x)");

    let long = "я".repeat(tool_progress::PHASE_MAX_CHARS + 50);
    let text = tool_progress::phase_text(&long);
    assert!(
        text.chars().count() <= tool_progress::PHASE_MAX_CHARS,
        "{text}"
    );
    assert!(text.ends_with('…'), "{text}");

    assert_eq!(tool_progress::phase_text(" \n\t "), "");
}

/// # Panics
///
/// Panics when a query fragment leaks markup or exceeds the research cap.
#[test]
fn bounded_query_matches_research_sanitizing_and_cap() {
    assert_eq!(
        tool_progress::bounded_query("<b>rust @user</b>"),
        "rust user"
    );
    assert_eq!(tool_progress::bounded_query(""), "");
    assert_eq!(tool_progress::query_suffix(""), "");
    assert_eq!(
        tool_progress::query_suffix("rust telegram"),
        ": «rust telegram»"
    );

    let long = "привет ".repeat(30);
    let bounded = tool_progress::bounded_query(&long);
    assert!(bounded.chars().count() <= 61, "{bounded}");
    assert!(bounded.ends_with('…'), "{bounded}");
}

/// # Panics
///
/// Panics when a URL label exposes credentials, path or query.
#[test]
fn host_label_keeps_only_the_sanitized_host() {
    let url = Url::parse("https://user:pass@example.com/docs?token=secret#frag").unwrap();
    assert_eq!(tool_progress::host_label(&url), "example.com");
    let none = Url::parse("file:///tmp/page").unwrap();
    assert_eq!(tool_progress::host_label(&none), "сайт");
}
