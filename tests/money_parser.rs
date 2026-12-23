use cost_extractor::money_parser::{
    CUSTOM_PATTERN_EXAMPLE_LABEL, CUSTOM_PATTERN_EXAMPLE_PATTERN, CUSTOM_PATTERN_HELP,
    build_custom_rule, default_rules, find_money_matches, parse_amount,
};
use rust_decimal::Decimal;
use std::str::FromStr;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

#[test]
fn standard_rule_matches_dollar_prefixed_amount() {
    let rules = default_rules();
    let matches = find_money_matches("Invoice total: $1,234.56 due", &rules);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].value, dec("1234.56"));
    assert_eq!(matches[0].rule_id, "standard");
}

#[test]
fn standard_rule_matches_various_dollar_formats() {
    for (text, expected) in [
        ("$1234", "1234"),
        ("$1,000", "1000"),
        ("US$1,000.00", "1000.00"),
        ("USD 1,234.56", "1234.56"),
        ("1,234.56 USD", "1234.56"),
        ("total:$500", "500"),
    ] {
        let matches = find_money_matches(text, &default_rules());
        assert_eq!(matches.len(), 1, "text={text:?}");
        assert_eq!(matches[0].value, dec(expected), "text={text:?}");
    }
}

#[test]
fn standard_rule_does_not_truncate_shorthand_amount_when_alone() {
    let rules: Vec<_> = default_rules()
        .into_iter()
        .filter(|r| r.id == "standard")
        .collect();
    assert!(find_money_matches("Budget: $1.5M", &rules).is_empty());
}

#[test]
fn standard_rule_does_not_match_non_currency_text() {
    for text in [
        "Call 555-1234",
        "invoice #4521",
        "dated 12/25/2024",
        "page 42",
        "chapter 7",
        "just a $ sign",
        "the year 2024",
        "3 million people",
        "v1.5",
    ] {
        assert!(
            find_money_matches(text, &default_rules()).is_empty(),
            "text={text:?}"
        );
    }
}

#[test]
fn standard_rule_alone_ignores_enclosing_parens_and_stays_positive() {
    let rules: Vec<_> = default_rules()
        .into_iter()
        .filter(|r| r.id == "standard")
        .collect();
    let matches = find_money_matches("Adjustment: ($500)", &rules);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].value, dec("500"));
}

#[test]
fn shorthand_kmb_rule_matches_and_expands() {
    for (text, expected) in [
        ("$1.5M", "1500000"),
        ("$250K", "250000"),
        ("$2.3B", "2300000000"),
        ("$2.3 million", "2300000"),
        ("$250 thousand", "250000"),
        ("$1 billion", "1000000000"),
    ] {
        let matches = find_money_matches(text, &default_rules());
        assert_eq!(matches.len(), 1, "text={text:?}");
        assert_eq!(matches[0].rule_id, "shorthand_kmb");
        assert_eq!(matches[0].value, dec(expected), "text={text:?}");
    }
}

#[test]
fn paren_negative_rule_matches_and_negates() {
    for (text, expected) in [
        ("($1,200.00)", "-1200.00"),
        ("($500)", "-500"),
        ("($1.5M)", "-1500000"),
        ("($250K)", "-250000"),
    ] {
        let matches = find_money_matches(text, &default_rules());
        assert_eq!(matches.len(), 1, "text={text:?}");
        assert_eq!(matches[0].rule_id, "paren_negative");
        assert_eq!(matches[0].value, dec(expected), "text={text:?}");
    }
}

#[test]
fn paren_negative_wins_overlap_against_standard_and_shorthand() {
    let matches = find_money_matches("Adjustment: ($1,200.00) this quarter", &default_rules());
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].rule_id, "paren_negative");
}

#[test]
fn disabled_rule_produces_no_matches() {
    let mut rules = default_rules();
    for rule in &mut rules {
        if rule.id == "standard" {
            rule.enabled = false;
        }
    }
    assert!(find_money_matches("Total: $1,234.56", &rules).is_empty());
}

#[test]
fn default_rules_returns_fresh_instances_each_call() {
    let mut first = default_rules();
    for rule in &mut first {
        rule.enabled = false;
    }
    let second = default_rules();
    assert!(second.iter().all(|r| r.enabled));
}

#[test]
fn two_distinct_amounts_are_both_captured_without_merging() {
    let matches = find_money_matches("Paid $100 now and $2.5M later", &default_rules());
    let mut values: Vec<Decimal> = matches.iter().map(|m| m.value).collect();
    values.sort();
    assert_eq!(values, vec![dec("100"), dec("2500000")]);
}

#[test]
fn shorthand_kmb_requires_currency_marker() {
    assert!(find_money_matches("3 million people attended", &default_rules()).is_empty());
}

#[test]
fn build_custom_rule_matches_and_normalizes() {
    let rule =
        build_custom_rule(r"(?P<amount>\d+(?:\.\d{2})?)\s?EUR", Some("Euro amount"), 0).unwrap();
    let matches = find_money_matches("Cost: 45.00 EUR total", std::slice::from_ref(&rule));
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].value, dec("45.00"));
    assert_eq!(matches[0].rule_id, "custom_0");
    assert!(rule.enabled);
    assert!(!rule.built_in);
}

#[test]
fn build_custom_rule_rejects_invalid_regex_syntax() {
    let err = build_custom_rule(r"(?P<amount>\d+", Some("Broken"), 0).unwrap_err();
    assert!(err.contains("Invalid regex"), "{err}");
}

#[test]
fn build_custom_rule_requires_named_amount_group() {
    let err = build_custom_rule(r"\d+\s?EUR", Some("No group"), 0).unwrap_err();
    assert!(err.contains("amount"), "{err}");
}

#[test]
fn build_custom_rule_rejects_catastrophic_backtracking_pattern() {
    let err = build_custom_rule(r"(?P<amount>(a+)+)b", Some("Evil"), 0).unwrap_err();
    assert!(err.contains("slow") || err.contains("backtrack"), "{err}");
}

#[test]
fn build_custom_rule_supports_mult_and_parenthesis_negation() {
    let rule = build_custom_rule(
        r"\((?P<amount>\d+(?:\.\d+)?)\s?(?P<mult>K|M)?\s?EUR\)",
        Some("Euro paren"),
        1,
    )
    .unwrap();
    let matches = find_money_matches("Loss: (1.5MEUR) this year", &[rule]);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].value, dec("-1500000"));
}

#[test]
fn custom_pattern_help_documents_required_and_optional_groups() {
    assert!(CUSTOM_PATTERN_HELP.contains("(?P<amount>"));
    assert!(CUSTOM_PATTERN_HELP.contains("(?P<mult>"));
    assert!(CUSTOM_PATTERN_HELP.contains("(?P<sign>"));
}

#[test]
fn custom_pattern_help_example_is_accepted_and_matches_documented_inputs() {
    assert!(CUSTOM_PATTERN_HELP.contains(CUSTOM_PATTERN_EXAMPLE_PATTERN));
    let rule = build_custom_rule(
        CUSTOM_PATTERN_EXAMPLE_PATTERN,
        Some(CUSTOM_PATTERN_EXAMPLE_LABEL),
        0,
    )
    .unwrap();
    let plain = find_money_matches("Fee: 45.00 EUR", std::slice::from_ref(&rule));
    let shorthand = find_money_matches("Budget: 1.5M EUR", &[rule]);
    assert_eq!(
        plain.iter().map(|m| m.value).collect::<Vec<_>>(),
        vec![dec("45.00")]
    );
    assert_eq!(
        shorthand.iter().map(|m| m.value).collect::<Vec<_>>(),
        vec![dec("1500000")]
    );
}

#[test]
fn custom_rule_amount_group_accepts_thousands_separators_as_help_claims() {
    let rule =
        build_custom_rule(r"(?P<amount>\d{1,3}(?:,\d{3})*(?:\.\d{2})?)\s?EUR", None, 0).unwrap();
    let matches = find_money_matches("Total 1,234.56 EUR", &[rule]);
    assert_eq!(
        matches.iter().map(|m| m.value).collect::<Vec<_>>(),
        vec![dec("1234.56")]
    );
}

#[test]
fn parse_amount_reads_document_style_and_bare_amounts() {
    assert_eq!(parse_amount("$1,240.50"), Some(dec("1240.50")));
    assert_eq!(parse_amount("($200.00)"), Some(dec("-200.00")));
    assert_eq!(parse_amount("$1.5M"), Some(dec("1500000")));
    assert_eq!(parse_amount("940.00"), Some(dec("940.00")));
    assert_eq!(parse_amount("   "), None);
    assert_eq!(parse_amount("nine hundred"), None);
    assert_eq!(parse_amount("$100 and $200"), None);
}
