//! Regex-based rule engine for detecting spend categories in text.

use std::sync::{Arc, OnceLock};

use fancy_regex::{Regex, RegexBuilder};

use crate::money_parser::is_pattern_too_slow;

#[derive(Clone)]
pub struct CategoryRule {
    pub id: String,
    pub label: String,
    pub pattern: String,
    pub priority: i32,
    pub enabled: bool,
    pub built_in: bool,
    compiled: Arc<Regex>,
}

impl std::fmt::Debug for CategoryRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CategoryRule")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("pattern", &self.pattern)
            .field("priority", &self.priority)
            .field("enabled", &self.enabled)
            .field("built_in", &self.built_in)
            .finish()
    }
}

impl CategoryRule {
    fn compile(
        id: impl Into<String>,
        label: impl Into<String>,
        pattern: impl Into<String>,
        priority: i32,
        enabled: bool,
        built_in: bool,
    ) -> Result<Self, fancy_regex::Error> {
        let pattern = pattern.into();
        let mut builder = RegexBuilder::new(&pattern);
        builder.case_insensitive(true);
        let compiled = builder.build()?;
        Ok(Self {
            id: id.into(),
            label: label.into(),
            pattern,
            priority,
            enabled,
            built_in,
            compiled: Arc::new(compiled),
        })
    }

    fn matches(&self, line: &str) -> bool {
        matches!(self.compiled.is_match(line), Ok(true))
    }
}

/// A small illustrative starter set, not a template meant to fit every case
/// -- editable and removable like everything else here. Fresh instances
/// every call, sharing only the immutable compiled regexes.
pub fn default_rules() -> Vec<CategoryRule> {
    static BUILT_IN: OnceLock<Vec<CategoryRule>> = OnceLock::new();
    BUILT_IN
        .get_or_init(|| {
            vec![
                CategoryRule::compile(
                    "materials",
                    "Materials",
                    r"\bmaterials?\b|\bsupplies\b",
                    0,
                    true,
                    true,
                )
                .expect("built-in category pattern compiles"),
                CategoryRule::compile("labor", "Labor", r"\blabor\b|\bhours?\b", 1, true, true)
                    .expect("built-in category pattern compiles"),
                CategoryRule::compile("travel", "Travel", r"\btravel\b|\bmileage\b", 2, true, true)
                    .expect("built-in category pattern compiles"),
                CategoryRule::compile("fees", "Fees", r"\bfees?\b|\bsurcharge\b", 3, true, true)
                    .expect("built-in category pattern compiles"),
            ]
        })
        .clone()
}

/// The best category label for one line of text, or None if nothing matches.
/// Enabled rules only; lowest `priority` value wins on a tie.
pub fn suggest_category(line_text: &str, rules: &[CategoryRule]) -> Option<String> {
    rules
        .iter()
        .filter(|r| r.enabled && r.matches(line_text))
        .min_by_key(|r| r.priority)
        .map(|r| r.label.clone())
}

/// Validates and builds a user-supplied category rule. Reuses
/// `money_parser`'s ReDoS probe rather than reimplementing it.
pub fn build_custom_rule(
    pattern_str: &str,
    label: Option<&str>,
    index: usize,
) -> Result<CategoryRule, String> {
    let mut builder = RegexBuilder::new(pattern_str);
    builder.case_insensitive(true);
    let compiled = builder.build().map_err(|e| format!("Invalid regex: {e}"))?;
    if is_pattern_too_slow(&compiled) {
        return Err(
            "Pattern is too slow / potentially catastrophic backtracking; simplify it.".to_string(),
        );
    }
    let label = label
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Custom category {index}"));
    CategoryRule::compile(
        format!("custom_{index}"),
        label,
        pattern_str,
        100 + index as i32,
        true,
        false,
    )
    .map_err(|e| format!("Invalid regex: {e}"))
}
