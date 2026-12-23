use chrono::NaiveDate;
use cost_extractor::date_rules::{
    DateMatch, build_custom_rule, default_rules, find_dates, nearest_date,
};

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

#[test]
fn default_rules_matches_slash_separated_numeric_date() {
    let matches = find_dates("Invoice dated 06/14/2026 for services", &default_rules());
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].value, Some(d(2026, 6, 14)));
    assert_eq!(matches[0].raw_text, "06/14/2026");
}

#[test]
fn default_rules_matches_dash_separated_numeric_date() {
    let matches = find_dates("Dated 06-14-2026", &default_rules());
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].value, Some(d(2026, 6, 14)));
}

#[test]
fn default_rules_uses_month_before_day_convention() {
    let matches = find_dates("On 03/04/2026 the invoice was issued", &default_rules());
    assert_eq!(matches[0].value, Some(d(2026, 3, 4)));
}

#[test]
fn a_calendar_invalid_date_is_kept_with_a_none_value_not_dropped() {
    let matches = find_dates("Ref 13/40/2026 on file", &default_rules());
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].value, None);
    assert_eq!(matches[0].raw_text, "13/40/2026");
}

#[test]
fn default_rules_returns_fresh_instances_each_call() {
    let mut first = default_rules();
    for r in &mut first {
        r.enabled = false;
    }
    let second = default_rules();
    assert!(second.iter().all(|r| r.enabled));
}

#[test]
fn disabled_rule_produces_no_matches() {
    let mut rules = default_rules();
    for r in &mut rules {
        r.enabled = false;
    }
    assert!(find_dates("Dated 06/14/2026", &rules).is_empty());
}

#[test]
fn no_date_shaped_text_produces_no_matches() {
    assert!(find_dates("No dates mentioned here at all.", &default_rules()).is_empty());
}

#[test]
fn find_dates_resolves_overlap_by_priority() {
    let mut month_first = build_custom_rule(
        r"(?P<month>\d{1,2})/(?P<day>\d{1,2})/(?P<year>\d{4})",
        Some("Month-first"),
        0,
    )
    .unwrap();
    let day_first = build_custom_rule(
        r"(?P<day>\d{1,2})/(?P<month>\d{1,2})/(?P<year>\d{4})",
        Some("Day-first"),
        1,
    )
    .unwrap();
    month_first.priority = -1;

    let matches = find_dates("13/06/2026", &[month_first, day_first]);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].value, None);
}

#[test]
fn find_dates_returns_matches_in_text_order() {
    let matches = find_dates("06/14/2026 then later 08/01/2026", &default_rules());
    assert_eq!(
        matches
            .iter()
            .map(|m| m.raw_text.as_str())
            .collect::<Vec<_>>(),
        vec!["06/14/2026", "08/01/2026"]
    );
}

#[test]
fn nearest_date_picks_the_closer_candidate() {
    let candidates = vec![
        DateMatch {
            value: Some(d(2026, 1, 1)),
            raw_text: "01/01/2026".into(),
            start: 0,
        },
        DateMatch {
            value: Some(d(2026, 6, 14)),
            raw_text: "06/14/2026".into(),
            start: 100,
        },
    ];
    let result = nearest_date(&candidates, 95).unwrap();
    assert_eq!(result.value, Some(d(2026, 6, 14)));
}

#[test]
fn nearest_date_breaks_a_tie_toward_the_earlier_candidate() {
    let candidates = vec![
        DateMatch {
            value: Some(d(2026, 1, 1)),
            raw_text: "01/01/2026".into(),
            start: 40,
        },
        DateMatch {
            value: Some(d(2026, 6, 14)),
            raw_text: "06/14/2026".into(),
            start: 60,
        },
    ];
    let result = nearest_date(&candidates, 50).unwrap();
    assert_eq!(result.start, 40);
}

#[test]
fn nearest_date_returns_none_with_no_candidates() {
    assert!(nearest_date(&[], 0).is_none());
}

#[test]
fn nearest_date_does_not_substitute_a_distant_valid_date_for_a_closer_invalid_one() {
    let candidates = vec![
        DateMatch {
            value: None,
            raw_text: "13/40/2026".into(),
            start: 48,
        },
        DateMatch {
            value: Some(d(2026, 1, 1)),
            raw_text: "01/01/2026".into(),
            start: 500,
        },
    ];
    let result = nearest_date(&candidates, 50).unwrap();
    assert_eq!(result.raw_text, "13/40/2026");
    assert_eq!(result.value, None);
}

#[test]
fn build_custom_rule_accepts_a_day_first_pattern() {
    let rule = build_custom_rule(
        r"(?P<day>\d{1,2})\.(?P<month>\d{1,2})\.(?P<year>\d{4})",
        Some("Day-first"),
        0,
    )
    .unwrap();
    let matches = find_dates("Dated 14.06.2026", std::slice::from_ref(&rule));
    assert_eq!(matches[0].value, Some(d(2026, 6, 14)));
    assert!(!rule.built_in);
    assert!(rule.enabled);
}

#[test]
fn build_custom_rule_rejects_invalid_regex_syntax() {
    let err = build_custom_rule(r"(?P<year>\d{4}", None, 0).unwrap_err();
    assert!(err.contains("Invalid regex"), "{err}");
}

#[test]
fn build_custom_rule_rejects_a_pattern_missing_a_required_group() {
    let err = build_custom_rule(r"(?P<month>\d{1,2})/(?P<day>\d{1,2})", None, 0).unwrap_err();
    assert!(err.contains("year"), "{err}");
}

#[test]
fn build_custom_rule_rejects_catastrophic_backtracking_pattern() {
    let err = build_custom_rule(
        r"(?P<year>(a+)+)(?P<month>\d{1,2})(?P<day>\d{1,2})",
        Some("Evil"),
        0,
    )
    .unwrap_err();
    assert!(err.contains("slow") || err.contains("backtrack"), "{err}");
}
