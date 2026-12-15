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
