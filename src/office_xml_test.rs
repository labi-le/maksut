use crate::office_xml::attr;

/// # Panics
///
/// Panics when an attribute value is missed after a quote or whitespace change.
#[test]
fn attributes_accept_both_quote_styles_and_whitespace() {
    let tag = "c r='A1'\tt='s'\n  t2 = \"x\"";
    assert_eq!(attr(tag, "r"), Some("A1"));
    assert_eq!(attr(tag, "t"), Some("s"));
    assert_eq!(attr(tag, "t2"), Some("x"));
    assert_eq!(attr(tag, "missing"), None);
}

/// # Panics
///
/// Panics when a tag without attributes yields one.
#[test]
fn tags_without_attributes_yield_none() {
    assert_eq!(attr("c", "t"), None);
    assert_eq!(attr("c/", "r"), None);
    assert_eq!(attr("c r=\"A1\"", "missing"), None);
}
