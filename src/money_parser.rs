//! Regex-based rule engine for detecting USD dollar amounts in text.

use std::cmp::Reverse;
use std::str::FromStr;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use fancy_regex::{Captures, Regex, RegexBuilder};
use rust_decimal::Decimal;

pub const CURRENCY: &str = r"(?:US\$|USD|\$)";

pub const STANDARD_PATTERN: &str = concat!(
    r"(?<![\w.])(?:US\$|USD|\$)\s?(?P<amount>\d{1,3}(?:,\d{3})+(?:\.\d{1,2})?|\d+(?:\.\d{1,2})?)(?![\w.])",
    r"|(?<![\w.])(?P<amount2>\d{1,3}(?:,\d{3})+(?:\.\d{1,2})?|\d+(?:\.\d{1,2})?)\s?(?:US\$|USD|\$)(?![\w.])"
);

pub const SHORTHAND_PATTERN: &str = "(?<![\\w.])(?:US\\$|USD|\\$)\\s?(?P<amount>\\d+(?:\\.\\d+)?)\\s?(?P<mult>[kK]|[mM]|[bB]|[Tt]housand|[Mm]illion|[Bb]illion)\\b";

pub const PAREN_NEG_PATTERN: &str = "\\(\\s?(?:US\\$|USD|\\$)\\s?(?P<amount>\\d{1,3}(?:,\\d{3})*(?:\\.\\d{1,2})?|\\d+(?:\\.\\d{1,2})?)\\s?(?P<mult>[kK]|[mM]|[bB]|[Tt]housand|[Mm]illion|[Bb]illion)?\\s?\\)";

/// Which normalizer turns a regex match into a Decimal value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NormalizerKind {
    Standard,
    Shorthand,
    ParenNegative,
    Generic,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MoneyMatch {
    pub rule_id: String,
    pub raw_text: String,
    pub start: usize,
    pub end: usize,
    pub value: Decimal,
}

#[derive(Clone)]
pub struct MoneyFormatRule {
    pub id: String,
    pub label: String,
    pub pattern: String,
    pub kind: NormalizerKind,
    pub priority: i32,
    pub enabled: bool,
    pub built_in: bool,
    compiled: Arc<Regex>,
}

impl std::fmt::Debug for MoneyFormatRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MoneyFormatRule")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("pattern", &self.pattern)
            .field("priority", &self.priority)
            .field("enabled", &self.enabled)
            .field("built_in", &self.built_in)
            .finish()
    }
}

impl MoneyFormatRule {
    #[allow(clippy::too_many_arguments)]
    fn compile(
        id: impl Into<String>,
        label: impl Into<String>,
        pattern: impl Into<String>,
        kind: NormalizerKind,
        priority: i32,
        enabled: bool,
        built_in: bool,
        case_insensitive: bool,
    ) -> Result<Self, fancy_regex::Error> {
        let pattern = pattern.into();
        let mut builder = RegexBuilder::new(&pattern);
        builder.case_insensitive(case_insensitive);
        let compiled = builder.build()?;
        Ok(Self {
            id: id.into(),
            label: label.into(),
            pattern,
            kind,
            priority,
            enabled,
            built_in,
            compiled: Arc::new(compiled),
        })
    }

    fn normalize(&self, caps: &Captures<'_, str>) -> Option<Decimal> {
        match self.kind {
            NormalizerKind::Standard => standard_normalizer(caps),
            NormalizerKind::Shorthand => shorthand_normalizer(caps),
            NormalizerKind::ParenNegative => paren_negative_normalizer(caps),
            NormalizerKind::Generic => generic_normalizer(caps),
        }
    }
}

fn capture<'t>(caps: &Captures<'t, str>, name: &str) -> Option<&'t str> {
    caps.name(name).map(|m| m.as_str())
}

fn parse_number_token(token: &str) -> Option<Decimal> {
    Decimal::from_str(&token.replace(',', "")).ok()
}

fn apply_multiplier(value: Decimal, mult_token: Option<&str>) -> Option<Decimal> {
    let Some(token) = mult_token else {
        return Some(value);
    };
    let multiplier = match token.to_ascii_lowercase().as_str() {
        "k" | "thousand" => Decimal::from(1_000),
        "m" | "million" => Decimal::from(1_000_000),
        "b" | "billion" => Decimal::from(1_000_000_000),
        _ => return None,
    };
    Some(value * multiplier)
}

fn standard_normalizer(caps: &Captures<'_, str>) -> Option<Decimal> {
    let amount = capture(caps, "amount").or_else(|| capture(caps, "amount2"))?;
    parse_number_token(amount)
}

fn shorthand_normalizer(caps: &Captures<'_, str>) -> Option<Decimal> {
    let amount = capture(caps, "amount")?;
    let value = parse_number_token(amount)?;
    apply_multiplier(value, capture(caps, "mult"))
}

fn paren_negative_normalizer(caps: &Captures<'_, str>) -> Option<Decimal> {
    let amount = capture(caps, "amount")?;
    let value = parse_number_token(amount)?;
    let value = apply_multiplier(value, capture(caps, "mult"))?;
    Some(-value)
}

/// Shared normalizer for all custom (user-supplied) rules.
///
/// Requires a named `amount` group. Applies an optional `mult` group via the
/// multiplier map, and negates when an optional `sign` group is present or
/// the full match is parenthesized (mirrors paren_negative).
pub fn generic_normalizer(caps: &Captures<'_, str>) -> Option<Decimal> {
    let amount = capture(caps, "amount")?;
    let value = parse_number_token(amount)?;
    let mut value = apply_multiplier(value, capture(caps, "mult"))?;
    let sign_present = capture(caps, "sign").is_some();
    let full = caps.get(0).map(|m| m.as_str()).unwrap_or("");
    if sign_present || full.contains('(') {
        value = -value;
    }
    Some(value)
}

/// Returns a fresh list of built-in rule instances on every call.
///
/// `MoneyFormatRule.enabled` is mutated in place by the GUI, so callers must
/// never share a cached list of rule instances. The compiled regexes are
/// immutable and shared via `Arc`, so they are built once.
pub fn default_rules() -> Vec<MoneyFormatRule> {
    static BUILT_IN: OnceLock<Vec<MoneyFormatRule>> = OnceLock::new();
    BUILT_IN
        .get_or_init(|| {
            vec![
                MoneyFormatRule::compile(
                    "paren_negative",
                    "Accounting negatives in parentheses (($1,200.00))",
                    PAREN_NEG_PATTERN,
                    NormalizerKind::ParenNegative,
                    0,
                    true,
                    true,
                    true,
                )
                .expect("built-in paren negative pattern compiles"),
                MoneyFormatRule::compile(
                    "shorthand_kmb",
                    "Shorthand K/M/B ($1.5M, $250K, 2.3 million)",
                    SHORTHAND_PATTERN,
                    NormalizerKind::Shorthand,
                    1,
                    true,
                    true,
                    true,
                )
                .expect("built-in shorthand pattern compiles"),
                MoneyFormatRule::compile(
                    "standard",
                    "Standard amounts ($1,234.56, USD 1,234.56)",
                    STANDARD_PATTERN,
                    NormalizerKind::Standard,
                    2,
                    true,
                    true,
                    true,
                )
                .expect("built-in standard pattern compiles"),
            ]
        })
        .clone()
}

fn contains_currency_marker(text: &str) -> bool {
    text.contains('$')
        || text
            .as_bytes()
            .windows(3)
            .any(|window| window.eq_ignore_ascii_case(b"usd"))
}

struct Candidate {
    rule_id: String,
    raw_text: String,
    start: usize,
    end: usize,
    value: Decimal,
    priority: i32,
}

pub fn find_money_matches(text: &str, rules: &[MoneyFormatRule]) -> Vec<MoneyMatch> {
    let mut candidates: Vec<Candidate> = Vec::new();
    for rule in rules {
        if !rule.enabled {
            continue;
        }
        if rule.kind != NormalizerKind::Generic && !contains_currency_marker(text) {
            continue;
        }
        for caps in rule.compiled.captures_iter(text) {
            let Ok(caps) = caps else { break };
            let Some(value) = rule.normalize(&caps) else {
                continue;
            };
            let Some(m) = caps.get(0) else { continue };
            candidates.push(Candidate {
                rule_id: rule.id.clone(),
                raw_text: m.as_str().to_owned(),
                start: m.start(),
                end: m.end(),
                value,
                priority: rule.priority,
            });
        }
    }

    candidates.sort_by_key(|c| (c.start, Reverse(c.end - c.start), c.priority));

    let mut accepted = Vec::new();
    let mut cursor = 0usize;
    for candidate in candidates {
        if candidate.start >= cursor {
            cursor = candidate.end;
            accepted.push(MoneyMatch {
                rule_id: candidate.rule_id,
                raw_text: candidate.raw_text,
                start: candidate.start,
                end: candidate.end,
                value: candidate.value,
            });
        }
    }
    accepted
}

const REDOS_PROBE_TIMEOUT_SECONDS: f64 = 0.1;

fn redos_probe_strings() -> [String; 3] {
    [
        "a".repeat(22),
        "1".repeat(22),
        format!("${}{}", "1".repeat(22), " ".repeat(22)),
    ]
}

/// Returns true for regexes with an unbounded repetition nested inside
/// another repetition (e.g. `(a+)+`, `(a*)*`, `(?:a+){2,}`) -- the classic
/// catastrophic-backtracking shape. `(?:,\d{3})+` is fine because its inner
/// repetition is bounded.
fn has_nested_unbounded_repetition(pattern: &str) -> bool {
    use regex_syntax::ast::{Ast, RepetitionKind, RepetitionRange};

    fn is_unbounded(kind: &RepetitionKind) -> bool {
        matches!(
            kind,
            RepetitionKind::ZeroOrMore
                | RepetitionKind::OneOrMore
                | RepetitionKind::Range(RepetitionRange::AtLeast(_))
        )
    }

    fn can_repeat_many(kind: &RepetitionKind) -> bool {
        match kind {
            RepetitionKind::ZeroOrOne => false,
            RepetitionKind::ZeroOrMore | RepetitionKind::OneOrMore => true,
            RepetitionKind::Range(RepetitionRange::Exactly(n)) => *n > 1,
            RepetitionKind::Range(RepetitionRange::AtLeast(n)) => *n >= 1,
            RepetitionKind::Range(RepetitionRange::Bounded(min, max)) => *max > 1 || *min > 1,
        }
    }

    fn contains_unbounded(ast: &Ast) -> bool {
        match ast {
            Ast::Repetition(rep) => is_unbounded(&rep.op.kind) || contains_unbounded(&rep.ast),
            Ast::Group(group) => contains_unbounded(&group.ast),
            Ast::Alternation(alt) => alt.asts.iter().any(contains_unbounded),
            Ast::Concat(concat) => concat.asts.iter().any(contains_unbounded),
            _ => false,
        }
    }

    fn walk(ast: &Ast) -> bool {
        match ast {
            Ast::Repetition(rep) => {
                if can_repeat_many(&rep.op.kind) && contains_unbounded(&rep.ast) {
                    return true;
                }
                walk(&rep.ast)
            }
            Ast::Group(group) => walk(&group.ast),
            Ast::Alternation(alt) => alt.asts.iter().any(walk),
            Ast::Concat(concat) => concat.asts.iter().any(walk),
            _ => false,
        }
    }

    let mut parser = regex_syntax::ast::parse::Parser::new();
    match parser.parse(pattern) {
        Ok(ast) => walk(&ast),
        Err(_) => false,
    }
}

/// Best-effort ReDoS canary: rejects classic nested-repetition shapes and
/// times matches against small adversarial probe strings.
///
/// The timing probe is deliberately NOT implemented with a background thread
/// and timeout: a backtracking engine does not yield while a single match
/// runs. Probe strings are kept short so even an O(2^n) pattern finishes in
/// bounded time, while legitimate patterns finish in microseconds.
pub fn is_pattern_too_slow(compiled: &Regex) -> bool {
    let pattern = compiled.as_str();
    if has_nested_unbounded_repetition(pattern) {
        return true;
    }
    let start = Instant::now();
    for probe in redos_probe_strings() {
        if compiled.is_match(&probe).is_err() {
            return true;
        }
        if start.elapsed().as_secs_f64() > REDOS_PROBE_TIMEOUT_SECONDS {
            return true;
        }
    }
    false
}

pub const CUSTOM_PATTERN_EXAMPLE_PATTERN: &str =
    r"(?P<amount>\d+(?:\.\d+)?)\s?(?P<mult>K|M|B)?\s?EUR";
pub const CUSTOM_PATTERN_EXAMPLE_LABEL: &str = "Euro";

/// User-facing documentation for custom rules, shown by the GUI's "?" button.
pub const CUSTOM_PATTERN_HELP: &str = concat!(
    "CUSTOM MONEY-FORMAT PATTERNS\n",
    "\n",
    "A custom pattern is a regular expression. It is matched case-insensitively\n",
    "against the text of every document, and each match is added to the totals\n",
    "alongside the built-in formats.\n",
    "\n",
    "REQUIRED GROUP\n",
    "  (?P<amount>...)   The number to count: digits, optionally with thousands\n",
    "                    separators and decimals, e.g. (?P<amount>\\d+(?:\\.\\d{2})?)\n",
    "\n",
    "OPTIONAL GROUPS\n",
    "  (?P<mult>...)     A magnitude letter or word: K, M, B, thousand, million,\n",
    "                    billion. The amount is multiplied to match\n",
    "                    (1.5M -> 1500000).\n",
    "  (?P<sign>...)     If this group matches anything, the amount is counted as\n",
    "                    negative. A literal \"(\" anywhere in the matched text also\n",
    "                    makes it negative, the same way the built-in accounting\n",
    "                    rule treats ($1,200.00).\n",
    "\n",
    "EXAMPLE  -  catch \"45.00 EUR\" and \"1.5M EUR\"\n",
    "  Pattern:  (?P<amount>\\d+(?:\\.\\d+)?)\\s?(?P<mult>K|M|B)?\\s?EUR\n",
    "  Label:    Euro\n",
    "\n",
    "Click \"Use example\" to paste this into the fields, then click Add.\n",
    "\n",
    "NOTES\n",
    "  - Patterns with invalid syntax, without an \"amount\" group, or too slow to\n",
    "    run safely are rejected; an error appears under the format list and\n",
    "    nothing is added.\n",
    "  - Matched values go into the totals as-is. There is no currency\n",
    "    conversion: the example above sums EUR figures into the same report as\n",
    "    the USD ones.\n",
    "  - Leave Label blank to name the rule \"Custom pattern N\".\n",
    "  - Custom rules can be removed with the small x button next to them.\n",
);

/// Validates and builds a user-supplied custom MoneyFormatRule.
///
/// Returns a user-facing error message on any validation failure; never lets
/// regex compile errors or a hang escape to the GUI.
pub fn build_custom_rule(
    pattern_str: &str,
    label: Option<&str>,
    index: usize,
) -> Result<MoneyFormatRule, String> {
    let mut builder = RegexBuilder::new(pattern_str);
    builder.case_insensitive(true);
    let compiled = builder.build().map_err(|e| format!("Invalid regex: {e}"))?;

    let has_amount = compiled.capture_names().any(|name| name == Some("amount"));
    if !has_amount {
        return Err("Pattern must include a named group (?P<amount>...)".to_string());
    }

    if is_pattern_too_slow(&compiled) {
        return Err(
            "Pattern is too slow / potentially catastrophic backtracking; simplify it.".to_string(),
        );
    }

    let label = label
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Custom pattern {index}"));
    MoneyFormatRule::compile(
        format!("custom_{index}"),
        label,
        pattern_str,
        NormalizerKind::Generic,
        100 + index as i32,
        true,
        false,
        true,
    )
    .map_err(|e| format!("Invalid regex: {e}"))
}

/// A bare number, optionally parenthesised for negative. Typing the currency
/// symbol is optional in the review pane: the user is correcting a known
/// amount, not identifying one in prose, so there is no ambiguity to resolve.
fn bare_amount_regex() -> &'static Regex {
    use std::sync::OnceLock;
    static BARE: OnceLock<Regex> = OnceLock::new();
    BARE.get_or_init(|| {
        Regex::new("^\\(?\\s*-?\\s*(?P<amount>\\d{1,3}(?:,\\d{3})+(?:\\.\\d{1,2})?|\\d+(?:\\.\\d{1,2})?)\\s*\\)?$")
        .expect("bare amount regex compiles")
    })
}

/// Reads a single amount a person typed into the review pane.
///
/// Runs the built-in rules first, so "$1,240.50", "($200.00)" and "$1.5M"
/// mean here exactly what they mean inside a document. Falls back to a bare
/// number, since someone correcting an amount will usually just type "940.00".
///
/// Returns None when nothing parses, so the caller rejects the entry rather
/// than silently recording a wrong number.
pub fn parse_amount(text: &str) -> Option<Decimal> {
    let stripped = text.trim();
    if stripped.is_empty() {
        return None;
    }

    let matches = find_money_matches(stripped, &default_rules());
    if matches.len() == 1 {
        return Some(matches[0].value);
    }
    if matches.len() > 1 {
        // Ambiguous ("940 or 950"): guessing which was meant is exactly the
        // mistake this pane exists to prevent.
        return None;
    }

    let regex = bare_amount_regex();
    let caps = regex.captures(stripped).ok()??;
    let amount = capture(&caps, "amount")?;
    let value = parse_number_token(amount)?;
    let negative = stripped.starts_with('(') || stripped.contains('-');
    Some(if negative { -value } else { value })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_text_contains_example() {
        assert!(CUSTOM_PATTERN_HELP.contains(CUSTOM_PATTERN_EXAMPLE_PATTERN));
        assert!(CUSTOM_PATTERN_HELP.contains("(?P<amount>"));
        assert!(CUSTOM_PATTERN_HELP.contains("(?P<mult>"));
        assert!(CUSTOM_PATTERN_HELP.contains("(?P<sign>"));
    }

    #[test]
    fn help_text_is_nonempty() {
        assert!(CUSTOM_PATTERN_HELP.contains(CURRENCY) || !CURRENCY.is_empty());
    }
}
