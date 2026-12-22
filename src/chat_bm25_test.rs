use crate::chat_bm25::*;
use crate::*;
use core::sync::atomic::{AtomicBool, Ordering};

fn row(id: i64, text: &str) -> Bm25Row<'_> {
    Bm25Row { id, text }
}

#[test]
fn tokenizer_handles_casefold_punctuation_and_special_letters() {
    assert_eq!(
        tokenize("Привет, МИР_42 ß ς Straße!"),
        vec!["привет", "мир", "42", "ss", "σ", "strasse"]
    );
    assert!(tokenize("___ ---").is_empty());
}

#[test]
fn single_row_score_matches_bm25_formula_and_duplicate_query_terms() {
    let rows = [row(1, "a")];
    let single = score_rows(&rows, "a", 5, None, None).unwrap();
    assert_eq!(single.len(), 1);
    let expected = (4.0_f64 / 3.0_f64).ln();
    assert!(
        (single[0].score - expected).abs() < 1e-12,
        "{}",
        single[0].score
    );

    let duplicated = score_rows(&rows, "a a", 5, None, None).unwrap();
    assert!((duplicated[0].score - expected * 2.0).abs() < 1e-12);
}

#[test]
fn scores_rank_by_score_then_row_id_and_filter_zero_scores() {
    let rows = [row(1, "a b"), row(2, "a"), row(3, "c"), row(4, "a")];
    let hits = score_rows(&rows, "a", 10, None, None).unwrap();
    assert!(hits.iter().all(|hit| hit.score > 0.0));
    assert!(!hits.iter().any(|hit| hit.row_id == 3));
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[0].row_id, 4);
    assert_eq!(hits[1].row_id, 2);
    assert!(hits[0].score >= hits[1].score);
    let limited = score_rows(&rows, "a", 2, None, None).unwrap();
    assert_eq!(limited.len(), 2);
    assert!(score_rows(&rows, "a", 0, None, None).unwrap().is_empty());
    assert!(score_rows(&rows, "!!!", 5, None, None).unwrap().is_empty());
}

#[test]
fn cooperative_cancellation_and_deadline_return_static_reasons() {
    let rows = [row(1, "a")];
    let cancel = AtomicBool::new(true);
    assert_eq!(
        score_rows(&rows, "a", 5, Some(&cancel), None).unwrap_err(),
        "cancelled"
    );
    cancel.store(false, Ordering::Relaxed);
    let expired = time::Instant::now() - Duration::from_millis(1);
    assert_eq!(
        score_rows(&rows, "a", 5, Some(&cancel), Some(expired)).unwrap_err(),
        "timeout"
    );
}

#[test]
fn microbenchmark_5000_row_corpus_scoring_bounded_seconds() {
    let texts: Vec<String> = (0..5000)
        .map(|index| {
            format!(
                "строка {index} кот пёс рыба {}",
                "обычное слово ".repeat(20)
            )
        })
        .collect();
    let rows: Vec<Bm25Row<'_>> = texts
        .iter()
        .enumerate()
        .map(|(index, text)| Bm25Row {
            id: i64::try_from(index).unwrap_or(0),
            text,
        })
        .collect();
    let mut samples = Vec::with_capacity(10);
    for _ in 0..10 {
        let deadline = time::Instant::now() + Duration::from_secs(5);
        let started = time::Instant::now();
        let hits = score_rows(&rows, "кот пёс рыба", 20, None, Some(deadline)).unwrap();
        assert_eq!(hits.len(), 20);
        samples.push(started.elapsed().as_secs_f64() * 1000.0_f64);
    }
    samples.sort_by(|left, right| left.total_cmp(right));
    let p50 = samples[samples.len() / 2];
    let p95 = samples[(samples.len() * 95) / 100];
    eprintln!("bm25_5000_rows_ms p50={p50:.2} p95={p95:.2}");
    assert!(p95 < 2000.0_f64, "p95 {p95:.2} ms exceeded 2s bound");
    assert!(samples.last().copied().unwrap_or(0.0) < 5000.0_f64);
}

#[test]
fn bounded_five_thousand_row_scan_stays_within_deadline() {
    let texts: Vec<String> = (0..5000)
        .map(|index| format!("row {index} кот пёс {}", "слово ".repeat(20)))
        .collect();
    let rows: Vec<Bm25Row<'_>> = texts
        .iter()
        .enumerate()
        .map(|(index, text)| Bm25Row {
            id: i64::try_from(index).unwrap_or(0),
            text,
        })
        .collect();
    let deadline = time::Instant::now() + Duration::from_secs(5);
    let started = time::Instant::now();
    let hits = score_rows(&rows, "кот пёс", 20, None, Some(deadline)).unwrap();
    assert_eq!(hits.len(), 20);
    assert!(started.elapsed() < Duration::from_secs(5));
}
