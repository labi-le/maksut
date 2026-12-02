//! Tests for `parse_args`.

use super::*;

fn parse(input: &str) -> syn::Result<Args> {
    let tokens: proc_macro2::TokenStream = input.parse().unwrap();
    parse_args(tokens)
}

#[test]
fn accepts_plan_and_one_category_flag() {
    let args = parse("plan = Llm, at_least_once").unwrap();
    assert_eq!(args.plan.to_string(), "Llm");
    assert_eq!(args.category, Category::AtLeastOnce);

    let args = parse("plan = Download, at_most_once").unwrap();
    assert_eq!(args.plan.to_string(), "Download");
    assert_eq!(args.category, Category::AtMostOnce);
}

#[test]
fn rejects_string_literal_plan() {
    let err = parse("plan = \"Llm\", at_least_once").unwrap_err();
    assert!(err.to_string().contains("variant name"), "{err}");
}

#[test]
fn rejects_duplicate_plan() {
    let err = parse("plan = Llm, plan = Search, at_least_once").unwrap_err();
    assert!(err.to_string().contains("duplicate `plan`"), "{err}");
}

#[test]
fn rejects_both_category_flags() {
    let err = parse("plan = Llm, at_least_once, at_most_once").unwrap_err();
    assert!(err.to_string().contains("another category flag"), "{err}");
}

#[test]
fn rejects_unknown_key() {
    let err = parse("plan = Llm, bogus = 1").unwrap_err();
    assert!(err.to_string().contains("unknown key"), "{err}");
}

#[test]
fn rejects_missing_category() {
    let err = parse("plan = Llm").unwrap_err();
    assert!(err.to_string().contains("category"), "{err}");
}

#[test]
fn rejects_missing_plan() {
    let err = parse("at_least_once").unwrap_err();
    assert!(err.to_string().contains("missing `plan`"), "{err}");
}
