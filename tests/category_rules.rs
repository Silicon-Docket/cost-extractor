use cost_extractor::category_rules::{build_custom_rule, default_rules, suggest_category};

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
fn suggest_category_returns_none_on_no_match() {
    assert_eq!(
        suggest_category("Nothing relevant on this line.", &default_rules()),
        None
    );
}

#[test]
fn suggest_category_matches_builtins() {
    let rules = default_rules();
    assert_eq!(
        suggest_category("2 boxes of materials delivered", &rules),
        Some("Materials".to_string())
    );
    assert_eq!(
        suggest_category("40 hours of labor billed", &rules),
        Some("Labor".to_string())
    );
    assert_eq!(
        suggest_category("mileage reimbursement for travel", &rules),
        Some("Travel".to_string())
    );
    assert_eq!(
        suggest_category("processing fees applied", &rules),
        Some("Fees".to_string())
    );
}

#[test]
fn suggest_category_is_case_insensitive() {
    assert_eq!(
        suggest_category("LABOR CHARGES THIS WEEK", &default_rules()),
        Some("Labor".to_string())
    );
}

#[test]
fn suggest_category_picks_highest_priority_on_multiple_matches() {
    let rules = default_rules();
    assert_eq!(
        suggest_category("materials and labor on the same line", &rules),
        Some("Materials".to_string())
    );
}

#[test]
fn suggest_category_ignores_a_disabled_rule() {
    let mut rules = default_rules();
    for r in &mut rules {
        if r.id == "materials" {
            r.enabled = false;
        }
    }
    assert_eq!(suggest_category("materials delivered", &rules), None);
}

#[test]
fn build_custom_rule_matches_and_is_case_insensitive() {
    let rule = build_custom_rule(r"\bpermits?\b", Some("Permits"), 0).unwrap();
    assert_eq!(
        suggest_category("Building PERMIT fee", std::slice::from_ref(&rule)),
        Some("Permits".to_string())
    );
    assert!(rule.enabled);
    assert!(!rule.built_in);
}

#[test]
fn build_custom_rule_rejects_invalid_regex() {
    let err = build_custom_rule(r"\bpermits?\b(", Some("Broken"), 0).unwrap_err();
    assert!(err.contains("Invalid regex"), "{err}");
}

#[test]
fn build_custom_rule_rejects_catastrophic_backtracking_pattern() {
    let err = build_custom_rule(r"(a+)+b", Some("Evil"), 0).unwrap_err();
    assert!(err.contains("slow") || err.contains("backtrack"), "{err}");
}
