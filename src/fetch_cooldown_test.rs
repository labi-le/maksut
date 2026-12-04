use crate::fetch_cooldown;
use crate::prelude::*;

/// # Panics
///
/// Panics when a recorded wait is not visible or leaks to another host.
#[test]
fn a_note_is_visible_as_a_remaining_wait() {
    fetch_cooldown::note("note.example", Duration::from_secs(2));
    let remaining =
        fetch_cooldown::remaining("note.example").expect("the noted host must be cooling down");
    assert!(remaining > Duration::ZERO);
    assert!(remaining <= Duration::from_secs(2));
    assert_eq!(fetch_cooldown::remaining("note-other.example"), None);
}

/// # Panics
///
/// Panics when a host recorded in one case is missed in another.
#[test]
fn a_host_is_matched_regardless_of_case() {
    fetch_cooldown::note("Mixed.Example", Duration::from_secs(30));
    assert!(fetch_cooldown::remaining("mixed.example").is_some());
    assert!(fetch_cooldown::remaining("MIXED.EXAMPLE").is_some());
}

/// # Panics
///
/// Panics when a zero wait is remembered.
#[test]
fn a_zero_wait_is_not_remembered() {
    fetch_cooldown::note("zero.example", Duration::ZERO);
    assert_eq!(fetch_cooldown::remaining("zero.example"), None);
}

/// # Panics
///
/// Panics when a hostile wait is remembered past the cap.
#[test]
fn a_wait_longer_than_the_cap_is_clamped() {
    fetch_cooldown::note("capped.example", Duration::from_hours(24));
    let remaining =
        fetch_cooldown::remaining("capped.example").expect("the capped host must be cooling down");
    assert!(remaining <= Duration::from_secs(3600));
}
