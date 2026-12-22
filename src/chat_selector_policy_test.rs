use crate::chat_selector_policy::*;

fn row(id: i64, created_at: i64, text: &str) -> WindowRow {
    WindowRow {
        id,
        created_at,
        text: text.to_owned(),
    }
}

#[test]
fn sha256_helper_matches_known_digest() {
    assert_eq!(
        sha256_hex("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn window_uses_nearest_eligible_preceding_rows_chronologically() {
    let rows = vec![
        row(1, 100, "one"),
        row(2, 50, "two"),
        row(3, 200, "future"),
        row(4, 100, "source"),
        row(5, 100, "following"),
    ];
    let inputs = build_window(&rows[3], &rows);
    assert_eq!(inputs.singleton, "source");
    assert_eq!(inputs.window, "one\ntwo\nsource");
}

#[test]
fn window_truncates_context_rows_and_stops_at_cumulative_cap() {
    let long_a = "a".repeat(250);
    let long_b = "b".repeat(180);
    let rows = vec![row(1, 10, &long_a), row(2, 20, &long_b), row(3, 30, "src")];
    let inputs = build_window(&rows[2], &rows);
    assert_eq!(inputs.window, format!("{}\nsrc", "b".repeat(180)));
    assert_eq!(inputs.singleton, "src");
}

#[test]
fn window_drops_leading_context_to_preserve_source_and_nearest_context() {
    let source = "s".repeat(1195);
    let rows = vec![row(1, 10, "0123456789"), row(2, 20, &source)];
    let inputs = build_window(&rows[1], &rows);
    assert_eq!(inputs.singleton, source);
    assert_eq!(inputs.window.chars().count(), 1200);
    assert_eq!(inputs.window, format!("6789\n{source}"));
}

#[test]
fn singleton_is_capped_to_1200_chars() {
    let source = "я".repeat(1300);
    let rows = vec![row(1, 10, &source)];
    let inputs = build_window(&rows[0], &rows);
    assert_eq!(inputs.singleton.chars().count(), 1200);
    assert_eq!(inputs.window, inputs.singleton);
}
