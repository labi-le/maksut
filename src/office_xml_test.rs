use crate::office_xml::{XmlToken, attr, next_token};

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

/// # Panics
///
/// Panics when a `>` inside an attribute value ends the tag early.
#[test]
fn quoted_gt_does_not_end_the_tag() {
    let xml = "<t data=\"a>b\">x";
    let (token, next) = next_token(xml, 0).expect("opening tag");
    let XmlToken::Open { tag, self_closing } = token else {
        panic!("expected an opening tag");
    };
    assert!(!self_closing, "the tag does not close itself");
    assert_eq!(attr(tag, "data"), Some("a>b"));
    assert_eq!(next, "<t data=\"a>b\">".len());
}

/// # Panics
///
/// Panics when comments, instructions, or CDATA are misread as tags.
#[test]
fn comments_instructions_and_cdata_are_handled() {
    let xml = "<!-- a > b --><?pi x?>tail";
    let (token, next) = next_token(xml, 0).expect("text token");
    assert!(matches!(token, XmlToken::Text("tail")), "comment skipped");
    assert_eq!(next, xml.len());

    let cdata = "<![CDATA[a & b]]>";
    let (cdata_token, cdata_next) = next_token(cdata, 0).expect("cdata token");
    let XmlToken::Cdata(text) = cdata_token else {
        panic!("expected CDATA");
    };
    assert_eq!(text, "a & b");
    assert_eq!(cdata_next, cdata.len());
}
