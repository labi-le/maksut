use crate::CHAT_SEARCH_SELECTOR_PROMPT;
use crate::chat_search_selector_policy::*;
use crate::chat_search_selector_render::*;
use crate::chat_selector_policy::sha256_hex;
use serde_json::Value;

fn policy_row(id: i64, created_at: i64, text: &str) -> PolicyRow {
    PolicyRow {
        message_id: id,
        author: format!("author-{id}"),
        author_id: id * 10,
        created_at,
        text: text.to_owned(),
    }
}

fn block(id: i64, text: &str) -> CandidateBlock {
    CandidateBlock {
        row_id: id,
        author: "a".to_owned(),
        author_id: 1,
        created_at: 0,
        date: "1970-01-01 (чт) 03:00 UTC+3".to_owned(),
        text: text.to_owned(),
        context_previous: Vec::new(),
        context_following: Vec::new(),
    }
}

#[test]
fn frozen_prompt_hash_and_limits_are_pinned() {
    assert_eq!(
        PROMPT_SHA256,
        "28cea15e9d27c7870ac6806370440b1ab4999ce70f66a343b5d7d791fff8f830"
    );
    assert_eq!(
        sha256_hex(CHAT_SEARCH_SELECTOR_PROMPT),
        "28cea15e9d27c7870ac6806370440b1ab4999ce70f66a343b5d7d791fff8f830"
    );
    assert_eq!(MAX_CANDIDATES, 60);
    assert_eq!(MAX_SELECTED, 5);
    assert_eq!(MAX_INPUT_CHARS, 64_000);
    assert_eq!(RENDER_BLOCK_MAX, 4000);
    assert_eq!(CANDIDATE_TEXT_MAX, 400);
    assert_eq!(CONTEXT_TEXT_MAX, 200);
}

#[test]
fn candidates_bound_neighbors_and_truncate_display_text() {
    let long = "x".repeat(450);
    let rows = vec![
        policy_row(1, 10, "one"),
        policy_row(2, 5, "two"),
        policy_row(3, 50, "future"),
        policy_row(4, 10, &long),
        policy_row(5, 10, "five"),
        policy_row(6, 10, "six"),
    ];
    let candidates = build_candidates(&rows, &[4]).unwrap();
    assert_eq!(candidates.len(), 1);
    let candidate = &candidates[0];
    assert_eq!(candidate.row_id, 4);
    assert_eq!(candidate.date, "1970-01-01 (чт) 03:00 UTC+3");
    assert_eq!(candidate.text.chars().count(), 400);
    let prev: Vec<i64> = candidate
        .context_previous
        .iter()
        .map(|row| row.message_id)
        .collect();
    assert_eq!(prev, vec![1, 2]);
    let following: Vec<i64> = candidate
        .context_following
        .iter()
        .map(|row| row.message_id)
        .collect();
    assert_eq!(following, vec![5, 6]);
    assert!(candidate.context_previous[0].text.chars().count() <= CONTEXT_TEXT_MAX);
}

#[test]
fn candidate_builder_rejects_invalid_unions() {
    let rows = vec![policy_row(1, 10, "one"), policy_row(2, 20, "two")];
    assert_eq!(
        build_candidates(&rows, &[1, 1]).unwrap_err(),
        "duplicate_candidate_id"
    );
    assert_eq!(
        build_candidates(&rows, &[9]).unwrap_err(),
        "candidate_not_eligible"
    );
    let too_many: Vec<i64> = (0..61).collect();
    assert_eq!(
        build_candidates(&rows, &too_many).unwrap_err(),
        "candidate_union_overflow"
    );
}

#[test]
fn prompt_builds_frozen_payload_and_enforces_size() {
    let rows = vec![policy_row(1, 10, "one"), policy_row(2, 20, "two")];
    let candidates = build_candidates(&rows, &[2, 1]).unwrap();
    let prompt = build_prompt("вопрос", &candidates).unwrap();
    assert_eq!(prompt.messages.len(), 2);
    assert_eq!(prompt.messages[0].role, "system");
    assert_eq!(prompt.messages[0].content, CHAT_SEARCH_SELECTOR_PROMPT);
    assert!(prompt.messages[1].content.contains("Вопрос:\nвопрос"));
    assert!(prompt.messages[1].content.contains(
        "\"columns\":[\"message_id\",\"author\",\"author_id\",\"created_at\",\"date\",\"text\"]"
    ));
    assert!(
        prompt.messages[1]
            .content
            .contains("\"candidate_id\":\"C01\"")
    );
    assert!(
        prompt.messages[1]
            .content
            .contains("\"candidate_id\":\"C02\"")
    );
    assert!(prompt.input_chars > prompt.serialized_chars.saturating_sub(1000));
    let huge = "q".repeat(64_000);
    assert_eq!(
        build_prompt(&huge, &candidates).unwrap_err(),
        "selection_input_overflow"
    );
}

#[test]
fn parser_accepts_valid_subset_and_empty_selection() {
    let allowed = vec!["C01".to_owned(), "C02".to_owned(), "C60".to_owned()];
    assert_eq!(
        parse_selection(r#"{"selected_ids":[]}"#, &allowed).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        parse_selection(r#"{"selected_ids":["C60","C01"]}"#, &allowed).unwrap(),
        vec!["C60".to_owned(), "C01".to_owned()]
    );
}

#[test]
fn parser_rejects_malformed_and_out_of_policy_selections() {
    let allowed: Vec<String> = (1..=6).map(|n| format!("C{n:02}")).collect();
    let cases = [
        (r#"{"selected_ids":[1]}"#, "selected_id_not_string"),
        (r#"{"selected_ids":["C01","C01"]}"#, "duplicate_selected_id"),
        (
            r#"{"selected_ids":["C01"],"selected_ids":[]}"#,
            "duplicate_key",
        ),
        (r#"{"selected_ids":[],"extra":1}"#, "unexpected_keys"),
        (r#"{}"#, "missing_selected_ids"),
        (r#"not json"#, "invalid_json"),
        (r#"{"selected_ids":"C01"}"#, "selected_ids_not_list"),
        (
            r#"{"selected_ids":["C01","C02","C03","C04","C05","C06"]}"#,
            "too_many_selected_ids",
        ),
        (r#"{"selected_ids":["C07"]}"#, "selected_id_not_subset"),
        (r#"{"selected_ids":["X01"]}"#, "selected_id_not_label"),
    ];
    for (input, expected) in cases {
        assert_eq!(
            parse_selection(input, &allowed).unwrap_err(),
            expected,
            "{input}"
        );
    }
    assert_eq!(
        parse_selection(r#"{"selected_ids":[]}"#, &[]).unwrap_err(),
        "allowed_labels_invalid"
    );
}

#[test]
fn render_preserves_selected_order_and_dedupes_context() {
    let rows = vec![
        policy_row(1, 10, "one"),
        policy_row(2, 20, "two"),
        policy_row(3, 30, "three"),
        policy_row(4, 40, "four"),
        policy_row(5, 50, "five"),
    ];
    let candidates = build_candidates(&rows, &[3, 5]).unwrap();
    let rendered = render_selected(&candidates, &["C02".to_owned(), "C01".to_owned()]).unwrap();
    let canonical_ids: Vec<&str> = rendered
        .rows
        .iter()
        .map(|row| row.message_id.as_str())
        .collect();
    assert_eq!(canonical_ids, vec!["5", "3"]);
    let context_ids: Vec<&str> = rendered
        .context_rows
        .iter()
        .map(|row| row.message_id.as_str())
        .collect();
    assert_eq!(context_ids, vec!["2", "4", "1"]);
    let for_ids: Vec<&str> = rendered
        .context_rows
        .iter()
        .map(|row| row.for_message_id.as_str())
        .collect();
    assert_eq!(for_ids, vec!["5", "5", "3"]);
    let parsed: Value = serde_json::from_str(&rendered.block).unwrap();
    assert_eq!(parsed["rows"].as_array().unwrap().len(), 2);
    assert_eq!(parsed["context_rows"].as_array().unwrap().len(), 3);
    assert_eq!(rendered.block_chars, rendered.block.chars().count());
    assert!(!rendered.block.contains(": "));
}

#[test]
fn render_fails_on_canonical_overflow_and_stops_context_at_block_limit() {
    let mut huge = block(1, "x");
    huge.author = "a".repeat(1000);
    let mut candidates = Vec::new();
    for index in 1..=5 {
        let mut candidate = huge.clone();
        candidate.row_id = index;
        candidates.push(candidate);
    }
    let labels: Vec<String> = (1..=5).map(|n| format!("C{n:02}")).collect();
    assert_eq!(
        render_selected(&candidates, &labels).unwrap_err(),
        "canonical_block_overflow"
    );

    let mut candidate = block(10, "x");
    for id in 1..=30 {
        candidate.context_previous.push(ContextBlock {
            message_id: id,
            author: "author".to_owned(),
            author_id: 1,
            created_at: 0,
            date: "1970-01-01 (чт) 03:00 UTC+3".to_owned(),
            text: "y".repeat(180),
        });
    }
    let rendered = render_selected(&[candidate], &["C01".to_owned()]).unwrap();
    assert!(rendered.context_rows.len() < 30);
    assert!(rendered.block_chars <= RENDER_BLOCK_MAX);
}

#[test]
fn shorten_uses_word_boundary_and_trims() {
    assert_eq!(shorten("hello world", 20), "hello world");
    assert_eq!(shorten("hello world", 8), "hello");
    assert_eq!(shorten("abcdefgh", 4), "abcd");
    assert_eq!(shorten("hello   world", 9), "hello");
}
