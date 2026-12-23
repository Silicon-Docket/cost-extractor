//! Regex-based rule engine for detecting spend dates in text.

use std::cmp::Reverse;
use std::sync::{Arc, OnceLock};

use chrono::NaiveDate;
use fancy_regex::{Captures, Regex, RegexBuilder};

use crate::money_parser::is_pattern_too_slow;

#[derive(Clone)]
pub struct DateRule {
    pub id: String,
    pub label: String,
    pub pattern: String,
    pub priority: i32,
    pub enabled: bool,
    pub built_in: bool,
    compiled: Arc<Regex>,
}

impl std::fmt::Debug for DateRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DateRule")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("pattern", &self.pattern)
            .field("priority", &self.priority)
            .field("enabled", &self.enabled)
            .field("built_in", &self.built_in)
            .finish()
    }
}

impl DateRule {
    fn compile(
        id: impl Into<String>,
        label: impl Into<String>,
        pattern: impl Into<String>,
        priority: i32,
        enabled: bool,
        built_in: bool,
    ) -> Result<Self, fancy_regex::Error> {
        let pattern = pattern.into();
        let compiled = RegexBuilder::new(&pattern).build()?;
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
}

fn parse_named_groups(caps: &Captures<'_, str>) -> Option<NaiveDate> {
    let year: i32 = caps.name("year")?.as_str().parse().ok()?;
    let month: u32 = caps.name("month")?.as_str().parse().ok()?;
    let day: u32 = caps.name("day")?.as_str().parse().ok()?;
    NaiveDate::from_ymd_opt(year, month, day)
}

const NUMERIC_DATE_PATTERN: &str =
    r"(?<!\d)(?P<month>\d{1,2})[/-](?P<day>\d{1,2})[/-](?P<year>\d{4})(?!\d)";

/// Fresh instances every call -- same mutation-isolation reasoning as
/// `money_parser::default_rules()`: `DateRule.enabled` is mutated in place by
/// the GUI, so callers must never share a cached list of rule instances. The
/// compiled regex is immutable and shared.
pub fn default_rules() -> Vec<DateRule> {
    static BUILT_IN: OnceLock<Vec<DateRule>> = OnceLock::new();
    BUILT_IN
        .get_or_init(|| {
            vec![
                DateRule::compile(
                    "numeric_date",
                    "Numeric date (MM/DD/YYYY, MM-DD-YYYY)",
                    NUMERIC_DATE_PATTERN,
                    0,
                    true,
                    true,
                )
                .expect("built-in date pattern compiles"),
            ]
        })
        .clone()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateMatch {
    /// None if this regex match couldn't be parsed -- kept, not dropped, so a
    /// calendar-invalid date sitting right next to an amount is visible as
    /// "something was here but unreadable" rather than invisible.
    pub value: Option<NaiveDate>,
    /// The literal matched substring, e.g. "06/14/2026".
    pub raw_text: String,
    /// Character offset into the text that was searched.
    pub start: usize,
}

struct Candidate {
    start: usize,
    end: usize,
    priority: i32,
    value: Option<NaiveDate>,
    raw_text: String,
}

/// Every date-shaped match in `text`, across all enabled rules -- including
/// ones that matched the pattern but failed to parse (value=None). Overlapping
/// matches from different rules are resolved by position, match length
/// (longest wins), then rule priority (lowest wins); accepted greedily, left
/// to right, never overlapping.
pub fn find_dates(text: &str, rules: &[DateRule]) -> Vec<DateMatch> {
    let mut candidates: Vec<Candidate> = Vec::new();
    for rule in rules {
        if !rule.enabled {
            continue;
        }
        for caps in rule.compiled.captures_iter(text) {
            let Ok(caps) = caps else { break };
            let Some(m) = caps.get(0) else { continue };
            candidates.push(Candidate {
                start: m.start(),
                end: m.end(),
                priority: rule.priority,
                value: parse_named_groups(&caps),
                raw_text: m.as_str().to_owned(),
            });
        }
    }

    candidates.sort_by_key(|c| (c.start, Reverse(c.end - c.start), c.priority));

    let mut accepted = Vec::new();
    let mut cursor = 0usize;
    for candidate in candidates {
        if candidate.start >= cursor {
            cursor = candidate.end;
            accepted.push(DateMatch {
                value: candidate.value,
                raw_text: candidate.raw_text,
                start: candidate.start,
            });
        }
    }
    accepted
}

/// The single date-shaped match closest to `target_offset`, by absolute
/// character distance -- or None if there are no candidates at all.
/// Deliberately does NOT skip past an unparseable-but-closer candidate to
/// reach a more distant, parseable one. Ties resolve to whichever appears
/// EARLIER in the text.
pub fn nearest_date(candidates: &[DateMatch], target_offset: usize) -> Option<&DateMatch> {
    candidates
        .iter()
        .min_by_key(|c| (c.start.abs_diff(target_offset), c.start))
}

/// Validates and builds a user-supplied date rule. A custom pattern must
/// supply named groups `(?P<year>...)`, `(?P<month>...)`, `(?P<day>...)`.
pub fn build_custom_rule(
    pattern_str: &str,
    label: Option<&str>,
    index: usize,
) -> Result<DateRule, String> {
    let compiled = RegexBuilder::new(pattern_str)
        .build()
        .map_err(|e| format!("Invalid regex: {e}"))?;
    let names: Vec<&str> = compiled.capture_names().flatten().collect();
    let mut missing: Vec<&str> = ["year", "month", "day"]
        .into_iter()
        .filter(|req| !names.contains(req))
        .collect();
    missing.sort();
    if !missing.is_empty() {
        return Err(format!(
            "Pattern must include named groups (?P<year>...), (?P<month>...), (?P<day>...) -- missing: {}",
            missing.join(", ")
        ));
    }
    if is_pattern_too_slow(&compiled) {
        return Err(
            "Pattern is too slow / potentially catastrophic backtracking; simplify it.".to_string(),
        );
    }
    let label = label
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Custom date {index}"));
    DateRule::compile(
        format!("custom_{index}"),
        label,
        pattern_str,
        100 + index as i32,
        true,
        false,
    )
    .map_err(|e| format!("Invalid regex: {e}"))
}
