use chrono::{DateTime, TimeZone, Utc};
use cost_extractor::revisions::{
    Revision, format_revision_timestamp, latest_value, record_revision,
};
use rust_decimal::Decimal;
use std::str::FromStr;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn at(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
}

#[test]
fn record_revision_appends_in_order() {
    let mut revisions: Vec<Revision<Decimal>> = Vec::new();
    record_revision(
        &mut revisions,
        dec("900.00"),
        None,
        Some(at(2026, 9, 3, 10, 14)),
    );
    record_revision(
        &mut revisions,
        dec("940.00"),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    assert_eq!(
        revisions.iter().map(|r| r.value).collect::<Vec<_>>(),
        vec![dec("900.00"), dec("940.00")]
    );
}

#[test]
fn record_revision_stores_the_given_note() {
    let mut revisions: Vec<Revision<Decimal>> = Vec::new();
    record_revision(
        &mut revisions,
        dec("940.00"),
        Some("fixed typo"),
        Some(at(2026, 9, 3, 0, 0)),
    );
    assert_eq!(revisions[0].note.as_deref(), Some("fixed typo"));
}

#[test]
fn record_revision_defaults_note_to_none() {
    let mut revisions: Vec<Revision<Decimal>> = Vec::new();
    record_revision(
        &mut revisions,
        dec("940.00"),
        None,
        Some(at(2026, 9, 3, 0, 0)),
    );
    assert!(revisions[0].note.is_none());
}

#[test]
fn record_revision_uses_the_system_clock_when_now_is_not_given() {
    let mut revisions: Vec<Revision<Decimal>> = Vec::new();
    record_revision(&mut revisions, dec("940.00"), None, None);
    assert!(revisions[0].at.timestamp() > 0);
}

#[test]
fn latest_value_returns_original_on_empty_list() {
    let revisions: Vec<Revision<Decimal>> = Vec::new();
    assert_eq!(latest_value(&revisions, dec("440.00")), dec("440.00"));
}

#[test]
fn latest_value_returns_the_newest_entry() {
    let revisions = vec![
        Revision {
            value: dec("900.00"),
            at: at(2026, 9, 3, 10, 14),
            note: None,
        },
        Revision {
            value: dec("940.00"),
            at: at(2026, 9, 3, 10, 22),
            note: None,
        },
    ];
    assert_eq!(latest_value(&revisions, dec("440.00")), dec("940.00"));
}

#[test]
fn multiple_revisions_preserve_their_own_timestamps_and_notes() {
    let mut revisions: Vec<Revision<Decimal>> = Vec::new();
    record_revision(
        &mut revisions,
        dec("900.00"),
        None,
        Some(at(2026, 9, 3, 10, 14)),
    );
    record_revision(
        &mut revisions,
        dec("940.00"),
        Some("fixed typo"),
        Some(at(2026, 9, 3, 10, 22)),
    );
    assert_eq!(revisions[0].at, at(2026, 9, 3, 10, 14));
    assert!(revisions[0].note.is_none());
    assert_eq!(revisions[1].at, at(2026, 9, 3, 10, 22));
    assert_eq!(revisions[1].note.as_deref(), Some("fixed typo"));
}

#[test]
fn format_revision_timestamp_produces_the_exact_format() {
    assert_eq!(
        format_revision_timestamp(&at(2026, 9, 3, 10, 22)),
        "2026-09-03 10:22 UTC"
    );
}

#[test]
fn format_revision_timestamp_pads_single_digit_hours_and_minutes() {
    assert_eq!(
        format_revision_timestamp(&at(2026, 1, 5, 9, 5)),
        "2026-01-05 09:05 UTC"
    );
}
