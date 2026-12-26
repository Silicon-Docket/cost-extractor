//! Desktop UI state (reviewable without a window) plus the egui front-end.

use std::cell::RefCell;
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use chrono::NaiveDate;
use rust_decimal::Decimal;

use crate::category_rules::{self, CategoryRule};
use crate::date_rules::{self, DateRule};
use crate::extractors::base::Provenance;
use crate::handwriting;
use crate::ingestion::{ARCHIVE_SUFFIX, SUPPORTED_SUFFIXES};
use crate::money_parser::{MoneyFormatRule, build_custom_rule, default_rules, parse_amount};
use crate::pipeline::{MatchRecord, PipelineResult};
use crate::report::{REVIEW_FLAG, build_workbook, review_label, save_workbook};
use crate::revisions::{format_revision_timestamp, record_revision};

/// Identifies a match within `AppState::last_result`: (document index, match index).
pub type MatchKey = (usize, usize);

/// The optional handwriting model's entry points, swappable in tests.
pub type HandwritingReadLine = Box<dyn Fn(&image::RgbImage) -> Option<String>>;

pub struct HandwritingBackend {
    pub is_available: Box<dyn Fn() -> bool>,
    pub read_line: HandwritingReadLine,
}

impl Default for HandwritingBackend {
    fn default() -> Self {
        Self {
            is_available: Box::new(handwriting::is_available),
            read_line: Box::new(handwriting::read_line),
        }
    }
}

pub struct AppState {
    pub rules: Vec<MoneyFormatRule>,
    pub selected_paths: Vec<PathBuf>,
    pub last_result: Option<PipelineResult>,
    pub status_message: String,
    custom_rule_count: usize,
    pub category_rules: Vec<CategoryRule>,
    category_suggestions: HashMap<MatchKey, Option<String>>,
    custom_category_rule_count: usize,
    pub date_rules: Vec<DateRule>,
    date_suggestions: HashMap<MatchKey, Option<NaiveDate>>,
    custom_date_rule_count: usize,
    second_opinions: HashMap<MatchKey, Option<String>>,
    pub handwriting_backend: HandwritingBackend,
    preview_cache: RefCell<Option<Rc<Vec<Vec<String>>>>>,
    pub review_index: usize,
    pub category_review_index: usize,
    pub spend_date_review_index: usize,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    pub fn new() -> Self {
        Self {
            rules: default_rules(),
            selected_paths: Vec::new(),
            last_result: None,
            status_message: String::new(),
            custom_rule_count: 0,
            category_rules: category_rules::default_rules(),
            category_suggestions: HashMap::new(),
            custom_category_rule_count: 0,
            date_rules: date_rules::default_rules(),
            date_suggestions: HashMap::new(),
            custom_date_rule_count: 0,
            second_opinions: HashMap::new(),
            handwriting_backend: HandwritingBackend::default(),
            preview_cache: RefCell::new(None),
            review_index: 0,
            category_review_index: 0,
            spend_date_review_index: 0,
        }
    }

    // ---- match / document access ----

    pub fn get_match(&self, key: MatchKey) -> Option<&MatchRecord> {
        self.last_result
            .as_ref()?
            .documents
            .get(key.0)?
            .matches
            .get(key.1)
    }

    pub fn get_match_mut(&mut self, key: MatchKey) -> Option<&mut MatchRecord> {
        self.last_result
            .as_mut()?
            .documents
            .get_mut(key.0)?
            .matches
            .get_mut(key.1)
    }

    pub fn get_document(&self, index: usize) -> Option<&crate::pipeline::DocumentResult> {
        self.last_result.as_ref()?.documents.get(index)
    }

    // ---- files and rule toggles ----

    pub fn add_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        for path in paths {
            if !self.selected_paths.contains(&path) {
                self.selected_paths.push(path);
            }
        }
    }

    pub fn remove_path(&mut self, path: &Path) {
        self.selected_paths.retain(|p| p != path);
    }

    pub fn toggle_rule(&mut self, rule_id: &str, enabled: bool) {
        for rule in &mut self.rules {
            if rule.id == rule_id {
                rule.enabled = enabled;
            }
        }
    }

    pub fn add_custom_pattern(&mut self, pattern_str: &str, label: &str) -> Option<String> {
        let label_opt = if label.trim().is_empty() {
            None
        } else {
            Some(label)
        };
        let rule = match build_custom_rule(pattern_str, label_opt, self.custom_rule_count) {
            Ok(rule) => rule,
            Err(message) => return Some(message),
        };
        self.custom_rule_count += 1;
        self.rules.push(rule);
        None
    }

    pub fn remove_custom_rule(&mut self, rule_id: &str) {
        self.rules.retain(|r| r.id != rule_id);
    }

    pub fn can_run(&self) -> bool {
        !self.selected_paths.is_empty() && self.rules.iter().any(|r| r.enabled)
    }

    /// Independent copies of the currently-enabled rules, decoupled from the
    /// live GUI rule objects so later checkbox changes cannot affect an
    /// in-flight run.
    pub fn snapshot_active_rules(&self) -> Vec<MoneyFormatRule> {
        self.rules
            .iter()
            .filter(|r| r.enabled)
            .cloned()
            .map(|mut r| {
                r.enabled = true;
                r
            })
            .collect()
    }

    // ---- reviewing what OCR guessed ----

    /// Every OCR-derived amount, worst-scoring first.
    pub fn reviewable_matches(&self, pending_only: bool) -> Vec<MatchKey> {
        let Some(result) = &self.last_result else {
            return Vec::new();
        };
        let mut keys: Vec<(MatchKey, f64)> = Vec::new();
        for (di, doc) in result.documents.iter().enumerate() {
            for (mi, m) in doc.matches.iter().enumerate() {
                if m.provenance == Provenance::Ocr && !(pending_only && m.value_reviewed()) {
                    keys.push(((di, mi), m.confidence.unwrap_or(0.0)));
                }
            }
        }
        keys.sort_by(|a, b| a.1.total_cmp(&b.1));
        keys.into_iter().map(|(key, _)| key).collect()
    }

    pub fn can_review(&self) -> bool {
        !self.reviewable_matches(false).is_empty()
    }

    pub fn pending_review_count(&self) -> usize {
        self.reviewable_matches(true).len()
    }

    /// Records a human's reading. Returns an error message, or None.
    pub fn apply_correction(
        &mut self,
        key: MatchKey,
        text: &str,
        note: Option<&str>,
    ) -> Option<String> {
        let value = match parse_amount(text) {
            Some(v) => v,
            None => return Some("Enter an amount, e.g. 940.00 or ($200.00)".to_string()),
        };
        let Some(m) = self.get_match_mut(key) else {
            return Some("Match is no longer available.".to_string());
        };
        record_revision(&mut m.value_revisions, value, note, None);
        self.invalidate_preview();
        None
    }

    /// Confirms OCR got it right. Still a decision, so still recorded.
    pub fn accept_reading(&mut self, key: MatchKey, note: Option<&str>) {
        let Some(value) = self.get_match(key).map(|m| m.value) else {
            return;
        };
        let cleaned = note.map(str::trim).filter(|s| !s.is_empty());
        let stored = cleaned.unwrap_or("confirmed");
        if let Some(m) = self.get_match_mut(key) {
            record_revision(&mut m.value_revisions, value, Some(stored), None);
        }
        self.invalidate_preview();
    }

    /// What the optional handwriting model makes of the same crop.
    pub fn second_opinion(&mut self, key: MatchKey) -> Option<String> {
        if !(self.handwriting_backend.is_available)() {
            return None;
        }
        let crop = self
            .get_match(key)
            .and_then(|m| m.crop_png.as_ref().cloned())?;
        if let Some(cached) = self.second_opinions.get(&key) {
            return cached.clone();
        }
        let read_line = &self.handwriting_backend.read_line;
        let reading = catch_unwind(AssertUnwindSafe(|| {
            let image = image::load_from_memory(&crop).ok()?.to_rgb8();
            read_line(&image)
        }))
        .unwrap_or(None);
        self.second_opinions.insert(key, reading.clone());
        reading
    }

    pub fn cached_second_opinion(&self, key: MatchKey) -> Option<Option<String>> {
        self.second_opinions.get(&key).cloned()
    }

    pub fn second_opinion_disagrees(&mut self, key: MatchKey) -> bool {
        let primary = self
            .get_match(key)
            .map(|m| m.raw_text.clone())
            .unwrap_or_default();
        let reading = self.second_opinion(key);
        handwriting::disagrees(&primary, reading.as_deref())
    }

    /// Adopts the model's reading, as a human decision.
    pub fn use_second_opinion(&mut self, key: MatchKey, note: Option<&str>) -> Option<String> {
        let reading = match self.second_opinion(key) {
            Some(r) if !r.is_empty() => r,
            _ => return Some("No second reading available for this amount.".to_string()),
        };
        let cleaned = note.map(str::trim).filter(|s| !s.is_empty());
        let provenance = "adopted handwriting model's second opinion";
        let combined_note = match cleaned {
            Some(n) => format!("{n} ({provenance})"),
            None => provenance.to_string(),
        };
        self.apply_correction(key, &reading, Some(&combined_note))
    }

    // ---- spend dates ----

    pub fn suggest_spend_date(&mut self, key: MatchKey) -> Option<NaiveDate> {
        if let Some(cached) = self.date_suggestions.get(&key) {
            return *cached;
        }
        let suggestion = {
            let document = self.get_document(key.0)?;
            let m = self.get_match(key)?;
            let candidates = date_rules::find_dates(&document.full_text, &self.date_rules);
            date_rules::nearest_date(&candidates, m.doc_offset).and_then(|d| d.value)
        };
        self.date_suggestions.insert(key, suggestion);
        suggestion
    }

    pub fn confirm_spend_date(
        &mut self,
        key: MatchKey,
        date_str: &str,
        note: Option<&str>,
    ) -> Option<String> {
        let parsed = date_rules::find_dates(date_str, &self.date_rules)
            .into_iter()
            .find_map(|m| m.value);
        let Some(parsed) = parsed else {
            return Some("Couldn't recognize that as a date".to_string());
        };
        let Some(m) = self.get_match_mut(key) else {
            return Some("Match is no longer available.".to_string());
        };
        record_revision(&mut m.spend_date_revisions, Some(parsed), note, None);
        None
    }

    pub fn accept_date_suggestion(&mut self, key: MatchKey, note: Option<&str>) -> Option<String> {
        let Some(suggestion) = self.suggest_spend_date(key) else {
            return Some("No date suggestion available for this document.".to_string());
        };
        let cleaned = note.map(str::trim).filter(|s| !s.is_empty());
        let stored = cleaned.unwrap_or("confirmed");
        let Some(m) = self.get_match_mut(key) else {
            return Some("Match is no longer available.".to_string());
        };
        record_revision(
            &mut m.spend_date_revisions,
            Some(suggestion),
            Some(stored),
            None,
        );
        None
    }

    pub fn confirm_no_date(&mut self, key: MatchKey, note: Option<&str>) -> Option<String> {
        let note = note.filter(|n| !n.is_empty());
        let stored = note.unwrap_or("confirmed no associated date");
        let Some(m) = self.get_match_mut(key) else {
            return Some("Match is no longer available.".to_string());
        };
        record_revision(&mut m.spend_date_revisions, None, Some(stored), None);
        None
    }

    pub fn add_date_rule(&mut self, pattern_str: &str, label: &str) -> Option<String> {
        let label_opt = if label.trim().is_empty() {
            None
        } else {
            Some(label)
        };
        let rule = match date_rules::build_custom_rule(
            pattern_str,
            label_opt,
            self.custom_date_rule_count,
        ) {
            Ok(rule) => rule,
            Err(message) => return Some(message),
        };
        self.custom_date_rule_count += 1;
        self.date_rules.push(rule);
        self.date_suggestions.clear();
        None
    }

    pub fn remove_date_rule(&mut self, rule_id: &str) {
        let Some(rule) = self.date_rules.iter().find(|r| r.id == rule_id) else {
            return;
        };
        if rule.built_in {
            return;
        }
        self.date_rules.retain(|r| r.id != rule_id);
        self.date_suggestions.clear();
    }

    pub fn toggle_date_rule(&mut self, rule_id: &str, enabled: bool) {
        for rule in &mut self.date_rules {
            if rule.id == rule_id {
                rule.enabled = enabled;
            }
        }
        self.date_suggestions.clear();
    }

    pub fn spend_date_queue(&self) -> Vec<MatchKey> {
        let Some(result) = &self.last_result else {
            return Vec::new();
        };
        let mut keys = Vec::new();
        for (di, doc) in result.documents.iter().enumerate() {
            for mi in 0..doc.matches.len() {
                keys.push((di, mi));
            }
        }
        keys
    }

    pub fn can_confirm_spend_dates(&self) -> bool {
        !self.spend_date_queue().is_empty()
    }

    pub fn current_spend_date_match(&self) -> Option<MatchKey> {
        let queue = self.spend_date_queue();
        if queue.is_empty() {
            return None;
        }
        Some(queue[self.spend_date_review_index.min(queue.len() - 1)])
    }

    pub fn next_spend_date_review(&mut self) {
        let len = self.spend_date_queue().len();
        if len > 0 {
            self.spend_date_review_index = (self.spend_date_review_index + 1).min(len - 1);
        }
    }

    pub fn previous_spend_date_review(&mut self) {
        self.spend_date_review_index = self.spend_date_review_index.saturating_sub(1);
    }

    // ---- categories ----

    pub fn suggest_category(&mut self, key: MatchKey) -> Option<String> {
        if let Some(cached) = self.category_suggestions.get(&key) {
            return cached.clone();
        }
        let line = self.get_match(key)?.line_text.clone();
        let suggestion = category_rules::suggest_category(&line, &self.category_rules);
        self.category_suggestions.insert(key, suggestion.clone());
        suggestion
    }

    pub fn confirm_category(
        &mut self,
        key: MatchKey,
        category: &str,
        note: Option<&str>,
    ) -> Option<String> {
        let cleaned = category.trim();
        if cleaned.is_empty() {
            return Some("Enter a category".to_string());
        }
        let Some(m) = self.get_match_mut(key) else {
            return Some("Match is no longer available.".to_string());
        };
        record_revision(
            &mut m.category_revisions,
            Some(cleaned.to_string()),
            note,
            None,
        );
        None
    }

    pub fn accept_category_suggestion(
        &mut self,
        key: MatchKey,
        note: Option<&str>,
    ) -> Option<String> {
        let Some(suggestion) = self.suggest_category(key) else {
            return Some("No category suggestion available for this line.".to_string());
        };
        let cleaned = note.map(str::trim).filter(|s| !s.is_empty());
        let stored = cleaned.unwrap_or("confirmed");
        let Some(m) = self.get_match_mut(key) else {
            return Some("Match is no longer available.".to_string());
        };
        record_revision(
            &mut m.category_revisions,
            Some(suggestion),
            Some(stored),
            None,
        );
        None
    }

    pub fn add_category_rule(&mut self, pattern_str: &str, label: &str) -> Option<String> {
        let label_opt = if label.trim().is_empty() {
            None
        } else {
            Some(label)
        };
        let rule = match category_rules::build_custom_rule(
            pattern_str,
            label_opt,
            self.custom_category_rule_count,
        ) {
            Ok(rule) => rule,
            Err(message) => return Some(message),
        };
        self.custom_category_rule_count += 1;
        self.category_rules.push(rule);
        self.category_suggestions.clear();
        None
    }

    pub fn remove_category_rule(&mut self, rule_id: &str) {
        self.category_rules.retain(|r| r.id != rule_id);
        self.category_suggestions.clear();
    }

    pub fn toggle_category_rule(&mut self, rule_id: &str, enabled: bool) {
        for rule in &mut self.category_rules {
            if rule.id == rule_id {
                rule.enabled = enabled;
            }
        }
        self.category_suggestions.clear();
    }

    pub fn category_queue(&self) -> Vec<MatchKey> {
        self.spend_date_queue()
    }

    pub fn can_categorize(&self) -> bool {
        !self.category_queue().is_empty()
    }

    pub fn current_category_match(&self) -> Option<MatchKey> {
        let queue = self.category_queue();
        if queue.is_empty() {
            return None;
        }
        Some(queue[self.category_review_index.min(queue.len() - 1)])
    }

    pub fn next_category_review(&mut self) {
        let len = self.category_queue().len();
        if len > 0 {
            self.category_review_index = (self.category_review_index + 1).min(len - 1);
        }
    }

    pub fn previous_category_review(&mut self) {
        self.category_review_index = self.category_review_index.saturating_sub(1);
    }

    // ---- review queue navigation ----

    pub fn current_review_match(&self) -> Option<MatchKey> {
        let queue = self.reviewable_matches(false);
        if queue.is_empty() {
            return None;
        }
        Some(queue[self.review_index.min(queue.len() - 1)])
    }

    pub fn next_review(&mut self) {
        let len = self.reviewable_matches(false).len();
        if len > 0 {
            self.review_index = (self.review_index + 1).min(len - 1);
        }
    }

    pub fn previous_review(&mut self) {
        self.review_index = self.review_index.saturating_sub(1);
    }

    // ---- run / export ----

    pub fn set_result(&mut self, result: PipelineResult) {
        self.last_result = Some(result);
        self.invalidate_preview();
        self.category_suggestions.clear();
        self.second_opinions.clear();
        self.date_suggestions.clear();
        self.review_index = 0;
        self.category_review_index = 0;
        self.spend_date_review_index = 0;
    }

    fn invalidate_preview(&self) {
        *self.preview_cache.borrow_mut() = None;
    }

    pub fn export_report(&self, path: &Path) -> Option<String> {
        let Some(result) = &self.last_result else {
            return Some("Nothing to export yet — run first.".to_string());
        };
        let mut workbook =
            match build_workbook(result, Some(&self.category_rules), Some(&self.date_rules)) {
                Ok(wb) => wb,
                Err(e) => return Some(e),
            };
        if let Err(e) = save_workbook(&mut workbook, path) {
            return Some(e);
        }
        None
    }

    pub fn set_status(&mut self, message: impl Into<String>) {
        self.status_message = message.into();
    }

    pub fn file_dialog_patterns(&self) -> String {
        let mut suffixes: Vec<&str> = SUPPORTED_SUFFIXES.to_vec();
        suffixes.push(ARCHIVE_SUFFIX);
        suffixes
            .iter()
            .map(|s| format!("*{s}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    // ---- preview rows (shared by GUI and tests) ----

    /// Cached preview rows; recomputed only after a result or correction
    /// changes. The GUI uses this directly to avoid rebuilding every row on
    /// each repaint.
    pub fn preview_rows_shared(&self) -> Rc<Vec<Vec<String>>> {
        if let Some(cached) = self.preview_cache.borrow().as_ref() {
            return Rc::clone(cached);
        }
        let rows = Rc::new(self.build_preview_rows());
        *self.preview_cache.borrow_mut() = Some(Rc::clone(&rows));
        rows
    }

    pub fn preview_rows(&self) -> Vec<Vec<String>> {
        (*self.preview_rows_shared()).clone()
    }

    fn build_preview_rows(&self) -> Vec<Vec<String>> {
        let Some(result) = &self.last_result else {
            return Vec::new();
        };
        let mut rows: Vec<Vec<String>> = Vec::new();
        for doc in &result.documents {
            if doc.matches.is_empty() {
                rows.push(vec![
                    doc.display_name.clone(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    doc.status.as_str().to_string(),
                    String::new(),
                    String::new(),
                    String::new(),
                ]);
                continue;
            }
            for m in &doc.matches {
                rows.push(vec![
                    m.display_name.clone(),
                    m.location.clone(),
                    m.raw_text.clone(),
                    m.rule_id.clone(),
                    m.effective_value().to_string(),
                    doc.status.as_str().to_string(),
                    m.provenance.as_str().to_string(),
                    m.confidence.map(|c| format!("{c:.0}%")).unwrap_or_default(),
                    review_label(m).unwrap_or("").to_string(),
                ]);
            }
        }
        rows.push(vec![
            "GRAND TOTAL".to_string(),
            String::new(),
            String::new(),
            String::new(),
            result.effective_grand_total().to_string(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ]);
        let review_total = result.review_total();
        if review_total != Decimal::ZERO {
            rows.push(vec![
                "OF WHICH NEEDS REVIEW".to_string(),
                String::new(),
                String::new(),
                String::new(),
                review_total.to_string(),
                String::new(),
                String::new(),
                String::new(),
                REVIEW_FLAG.to_string(),
            ]);
        }
        rows
    }
}

// ---- caption helpers shared with the GUI and tests ----

pub fn revision_summary(m: &MatchRecord) -> String {
    let confidence = match m.confidence {
        Some(c) => format!("{c:.0}%"),
        None => "unknown".to_string(),
    };
    let count = m.value_revisions.len();
    if count == 0 {
        return format!("(confidence {confidence}, not yet reviewed)");
    }
    let latest = m.value_revisions.last().unwrap();
    let when = format_revision_timestamp(&latest.at);
    let note_suffix = latest
        .note
        .as_ref()
        .map(|n| format!(" ({n})"))
        .unwrap_or_default();
    if count == 1 {
        format!(
            "(confidence {confidence}) — reviewed once: {} at {when}{note_suffix}",
            latest.value
        )
    } else {
        format!(
            "(confidence {confidence}) — reviewed {count}x, latest: {} at {when}{note_suffix}",
            latest.value
        )
    }
}

pub fn review_caption_text(m: &MatchRecord) -> String {
    format!(
        "{} — {}\nread as {}  {}",
        m.display_name,
        m.location,
        m.raw_text,
        revision_summary(m)
    )
}

pub fn category_review_summary_text(m: &MatchRecord) -> String {
    let count = m.category_revisions.len();
    if count == 0 {
        return "(not yet reviewed)".to_string();
    }
    let latest = m.category_revisions.last().unwrap();
    let when = format_revision_timestamp(&latest.at);
    let note_suffix = latest
        .note
        .as_ref()
        .map(|n| format!(" ({n})"))
        .unwrap_or_default();
    let value = latest.value.as_deref().unwrap_or("None");
    if count == 1 {
        format!("— reviewed once: {value} at {when}{note_suffix}")
    } else {
        format!("— reviewed {count}x, latest: {value} at {when}{note_suffix}")
    }
}

pub fn category_caption_text(m: &MatchRecord) -> String {
    format!(
        "{} — {}\nline: \"{}\"  {}",
        m.display_name,
        m.location,
        m.line_text,
        category_review_summary_text(m)
    )
}

pub fn spend_date_review_summary_text(m: &MatchRecord) -> String {
    let count = m.spend_date_revisions.len();
    if count == 0 {
        return "(not yet reviewed)".to_string();
    }
    let latest = m.spend_date_revisions.last().unwrap();
    let when = format_revision_timestamp(&latest.at);
    let note_suffix = latest
        .note
        .as_ref()
        .map(|n| format!(" ({n})"))
        .unwrap_or_default();
    let value_text = latest
        .value
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "no date".to_string());
    if count == 1 {
        format!("— reviewed once: {value_text} at {when}{note_suffix}")
    } else {
        format!("— reviewed {count}x, latest: {value_text} at {when}{note_suffix}")
    }
}

pub fn spend_date_caption_text(m: &MatchRecord) -> String {
    format!(
        "{} — {}\namount: {}  {}",
        m.display_name,
        m.location,
        m.raw_text,
        spend_date_review_summary_text(m)
    )
}

// ============================================================================
// egui front-end
// ============================================================================

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use eframe::egui;
use egui::TextureHandle;

use crate::money_parser::{
    CUSTOM_PATTERN_EXAMPLE_LABEL, CUSTOM_PATTERN_EXAMPLE_PATTERN, CUSTOM_PATTERN_HELP,
};
use crate::pipeline::run_pipeline;

enum WorkerMessage {
    Progress(String),
    Done(PipelineResult),
}

struct WorkerHandle {
    receiver: Receiver<WorkerMessage>,
    cancel: Arc<AtomicBool>,
}

pub struct CostExtractorApp {
    pub state: AppState,
    worker: Option<WorkerHandle>,

    // Main window input fields
    custom_pattern_entry: String,
    custom_label_entry: String,
    custom_pattern_error: String,
    category_pattern_entry: String,
    category_label_entry: String,
    category_pattern_error: String,
    date_pattern_entry: String,
    date_label_entry: String,
    date_pattern_error: String,

    // Window visibility
    show_review_window: bool,
    show_category_window: bool,
    show_spend_date_window: bool,
    show_help_window: bool,

    // Review Amounts window state
    review_form_key: Option<MatchKey>,
    review_entry: String,
    review_note: String,
    review_error: String,
    review_second_key: Option<MatchKey>,
    review_texture: Option<(MatchKey, TextureHandle)>,

    // Categorize Amounts window state
    category_form_key: Option<MatchKey>,
    category_entry: String,
    category_note: String,
    category_error: String,

    // Confirm Spend Dates window state
    spend_date_form_key: Option<MatchKey>,
    spend_date_entry: String,
    spend_date_note: String,
    spend_date_error: String,

    // Simple modal/message shown in a dialog window
    info_message: Option<String>,
}

impl Default for CostExtractorApp {
    fn default() -> Self {
        Self::new()
    }
}

impl CostExtractorApp {
    pub fn new() -> Self {
        Self {
            state: AppState::new(),
            worker: None,
            custom_pattern_entry: String::new(),
            custom_label_entry: String::new(),
            custom_pattern_error: String::new(),
            category_pattern_entry: String::new(),
            category_label_entry: String::new(),
            category_pattern_error: String::new(),
            date_pattern_entry: String::new(),
            date_label_entry: String::new(),
            date_pattern_error: String::new(),
            show_review_window: false,
            show_category_window: false,
            show_spend_date_window: false,
            show_help_window: false,
            review_form_key: None,
            review_entry: String::new(),
            review_note: String::new(),
            review_error: String::new(),
            review_second_key: None,
            review_texture: None,
            category_form_key: None,
            category_entry: String::new(),
            category_note: String::new(),
            category_error: String::new(),
            spend_date_form_key: None,
            spend_date_entry: String::new(),
            spend_date_note: String::new(),
            spend_date_error: String::new(),
            info_message: None,
        }
    }

    fn is_running(&self) -> bool {
        self.worker.is_some()
    }

    fn start_run(&mut self) {
        if !self.state.can_run() || self.worker.is_some() {
            return;
        }
        let rules = self.state.snapshot_active_rules();
        let paths = self.state.selected_paths.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let worker_cancel = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let progress_tx = tx.clone();
            let progress = move |name: &str| {
                let _ = progress_tx.send(WorkerMessage::Progress(name.to_string()));
            };
            let result = run_pipeline(
                &paths,
                &rules,
                true,
                Some(&progress),
                Some(worker_cancel.as_ref()),
            );
            let _ = tx.send(WorkerMessage::Done(result));
        });
        self.worker = Some(WorkerHandle {
            receiver: rx,
            cancel,
        });
        self.state.set_status("Running...");
    }

    fn poll_worker(&mut self, ctx: &egui::Context) {
        let mut messages = Vec::new();
        if let Some(worker) = &self.worker {
            while let Ok(message) = worker.receiver.try_recv() {
                messages.push(message);
            }
        }
        for message in messages {
            match message {
                WorkerMessage::Progress(name) => {
                    self.state.set_status(format!("Processing: {name}"));
                }
                WorkerMessage::Done(result) => {
                    self.worker = None;
                    self.state.set_result(result);
                    self.state.set_status("Done");
                    self.review_form_key = None;
                    self.review_second_key = None;
                    self.review_texture = None;
                    self.category_form_key = None;
                    self.spend_date_form_key = None;
                }
            }
        }
        if self.worker.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() {
            self.state.add_paths(dropped);
        }
    }

    fn export_with_dialog(&mut self) {
        if self.state.last_result.is_none() {
            self.info_message = Some("Run first, then save the report.".to_string());
            return;
        }
        let picked = rfd::FileDialog::new()
            .add_filter("Excel", &["xlsx"])
            .set_file_name("report.xlsx")
            .save_file();
        let Some(mut path) = picked else { return };
        if path.extension().is_none() {
            path.set_extension("xlsx");
        }
        if let Some(error) = self.state.export_report(&path) {
            self.info_message = Some(format!("Could not save report: {error}"));
        }
    }

    fn add_files_via_dialog(&mut self) {
        let mut extensions: Vec<&str> = SUPPORTED_SUFFIXES
            .iter()
            .map(|s| s.trim_start_matches('.'))
            .collect();
        extensions.push("zip");
        if let Some(paths) = rfd::FileDialog::new()
            .add_filter("Supported", &extensions)
            .pick_files()
        {
            self.state.add_paths(paths);
        }
    }

    fn add_folder_via_dialog(&mut self) {
        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
            self.state.add_paths([folder]);
        }
    }

    fn open_review(&mut self) {
        if self.state.can_review() {
            self.show_review_window = true;
            self.review_form_key = None;
            self.review_second_key = self.state.current_review_match();
        }
    }

    fn open_category(&mut self) {
        if self.state.can_categorize() {
            self.show_category_window = true;
            self.category_form_key = None;
        }
    }

    fn open_spend_dates(&mut self) {
        if self.state.can_confirm_spend_dates() {
            self.show_spend_date_window = true;
            self.spend_date_form_key = None;
        }
    }

    fn sync_review_form(&mut self) {
        let current = self.state.current_review_match();
        if self.review_form_key == current {
            return;
        }
        self.review_form_key = current;
        self.review_error.clear();
        self.review_note.clear();
        self.review_entry.clear();
        if let Some(key) = current
            && let Some(m) = self.state.get_match(key)
        {
            self.review_entry = m.effective_value().to_string();
        }
    }

    fn sync_category_form(&mut self) {
        let current = self.state.current_category_match();
        if self.category_form_key == current {
            return;
        }
        self.category_form_key = current;
        self.category_error.clear();
        self.category_note.clear();
        self.category_entry.clear();
        if let Some(key) = current
            && let Some(m) = self.state.get_match(key)
            && m.category_reviewed()
            && let Some(cat) = m.effective_category()
        {
            self.category_entry = cat;
        }
    }

    fn sync_spend_date_form(&mut self) {
        let current = self.state.current_spend_date_match();
        if self.spend_date_form_key == current {
            return;
        }
        self.spend_date_form_key = current;
        self.spend_date_error.clear();
        self.spend_date_note.clear();
        self.spend_date_entry.clear();
        if let Some(key) = current
            && let Some(m) = self.state.get_match(key)
            && m.spend_date_reviewed()
            && let Some(date) = m.effective_spend_date()
        {
            self.spend_date_entry = date.format("%m/%d/%Y").to_string();
        }
    }

    fn note_opt(text: &str) -> Option<&str> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }

    // ---- main window sections ----

    fn files_section(&mut self, ui: &mut egui::Ui) {
        ui.group(|ui| {
            ui.strong("Files");
            ui.horizontal(|ui| {
                if ui.button("Add Files...").clicked() {
                    self.add_files_via_dialog();
                }
                if ui.button("Add Folder...").clicked() {
                    self.add_folder_via_dialog();
                }
                ui.label("(or drag and drop files here)");
            });
            let mut remove: Option<PathBuf> = None;
            egui::ScrollArea::vertical()
                .id_salt("files_scroll")
                .max_height(110.0)
                .show(ui, |ui| {
                    for path in &self.state.selected_paths {
                        ui.horizontal(|ui| {
                            ui.monospace(path.display().to_string());
                            if ui.small_button("Remove").clicked() {
                                remove = Some(path.clone());
                            }
                        });
                    }
                });
            if let Some(path) = remove {
                self.state.remove_path(&path);
            }
        });
    }

    fn money_formats_section(&mut self, ui: &mut egui::Ui) {
        ui.group(|ui| {
            ui.strong("Money Formats");
            let rules: Vec<(String, String, bool, bool)> = self
                .state
                .rules
                .iter()
                .map(|r| (r.id.clone(), r.label.clone(), r.enabled, r.built_in))
                .collect();
            let mut toggle: Option<(String, bool)> = None;
            let mut remove: Option<String> = None;
            for (id, label, enabled, built_in) in rules {
                ui.horizontal(|ui| {
                    let mut checked = enabled;
                    if ui.checkbox(&mut checked, &label).changed() {
                        toggle = Some((id.clone(), checked));
                    }
                    if !built_in && ui.small_button("×").clicked() {
                        remove = Some(id.clone());
                    }
                });
            }
            if let Some((id, enabled)) = toggle {
                self.state.toggle_rule(&id, enabled);
            }
            if let Some(id) = remove {
                self.state.remove_custom_rule(&id);
            }
            if !self.state.rules.iter().any(|r| r.enabled) {
                ui.colored_label(
                    egui::Color32::RED,
                    "Select at least one format to search for",
                );
            }
            if !self.custom_pattern_error.is_empty() {
                ui.colored_label(egui::Color32::RED, &self.custom_pattern_error);
            }
            ui.horizontal(|ui| {
                ui.label("Custom pattern:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.custom_pattern_entry).desired_width(360.0),
                );
                ui.label("Label:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.custom_label_entry).desired_width(120.0),
                );
                if ui.button("Add").clicked() {
                    let pattern = self.custom_pattern_entry.trim().to_string();
                    let label = self.custom_label_entry.trim().to_string();
                    if !pattern.is_empty() {
                        match self.state.add_custom_pattern(&pattern, &label) {
                            Some(error) => self.custom_pattern_error = error,
                            None => {
                                self.custom_pattern_error.clear();
                                self.custom_pattern_entry.clear();
                                self.custom_label_entry.clear();
                            }
                        }
                    }
                }
                if ui.button("?").clicked() {
                    self.show_help_window = true;
                }
            });
            ui.small(
                "Regex with a required (?P<amount>...) group. Optional: (?P<mult>...) for K/M/B, \
                 (?P<sign>...) for negatives. Click ? for details and an example.",
            );
        });
    }

    fn categories_section(&mut self, ui: &mut egui::Ui) {
        ui.group(|ui| {
            ui.strong("Categories");
            let rules: Vec<(String, String, bool, bool)> = self
                .state
                .category_rules
                .iter()
                .map(|r| (r.id.clone(), r.label.clone(), r.enabled, r.built_in))
                .collect();
            let mut toggle: Option<(String, bool)> = None;
            let mut remove: Option<String> = None;
            for (id, label, enabled, built_in) in rules {
                ui.horizontal(|ui| {
                    let mut checked = enabled;
                    if ui.checkbox(&mut checked, &label).changed() {
                        toggle = Some((id.clone(), checked));
                    }
                    if !built_in && ui.small_button("×").clicked() {
                        remove = Some(id.clone());
                    }
                });
            }
            if let Some((id, enabled)) = toggle {
                self.state.toggle_category_rule(&id, enabled);
            }
            if let Some(id) = remove {
                self.state.remove_category_rule(&id);
            }
            if !self.category_pattern_error.is_empty() {
                ui.colored_label(egui::Color32::RED, &self.category_pattern_error);
            }
            ui.horizontal(|ui| {
                ui.label("Custom pattern:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.category_pattern_entry)
                        .desired_width(360.0),
                );
                ui.label("Label:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.category_label_entry).desired_width(120.0),
                );
                if ui.button("Add").clicked() {
                    let pattern = self.category_pattern_entry.trim().to_string();
                    let label = self.category_label_entry.trim().to_string();
                    if !pattern.is_empty() {
                        match self.state.add_category_rule(&pattern, &label) {
                            Some(error) => self.category_pattern_error = error,
                            None => {
                                self.category_pattern_error.clear();
                                self.category_pattern_entry.clear();
                                self.category_label_entry.clear();
                            }
                        }
                    }
                }
            });
            ui.small("Regex matched against the line the amount was found on.");
        });
    }

    fn date_formats_section(&mut self, ui: &mut egui::Ui) {
        ui.group(|ui| {
            ui.strong("Date Formats");
            let rules: Vec<(String, String, bool, bool)> = self
                .state
                .date_rules
                .iter()
                .map(|r| (r.id.clone(), r.label.clone(), r.enabled, r.built_in))
                .collect();
            let mut toggle: Option<(String, bool)> = None;
            let mut remove: Option<String> = None;
            for (id, label, enabled, built_in) in rules {
                ui.horizontal(|ui| {
                    let mut checked = enabled;
                    if ui.checkbox(&mut checked, &label).changed() {
                        toggle = Some((id.clone(), checked));
                    }
                    if !built_in && ui.small_button("×").clicked() {
                        remove = Some(id.clone());
                    }
                });
            }
            if let Some((id, enabled)) = toggle {
                self.state.toggle_date_rule(&id, enabled);
            }
            if let Some(id) = remove {
                self.state.remove_date_rule(&id);
            }
            if !self.date_pattern_error.is_empty() {
                ui.colored_label(egui::Color32::RED, &self.date_pattern_error);
            }
            ui.horizontal(|ui| {
                ui.label("Custom pattern:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.date_pattern_entry).desired_width(360.0),
                );
                ui.label("Label:");
                ui.add(egui::TextEdit::singleline(&mut self.date_label_entry).desired_width(120.0));
                if ui.button("Add").clicked() {
                    let pattern = self.date_pattern_entry.trim().to_string();
                    let label = self.date_label_entry.trim().to_string();
                    if !pattern.is_empty() {
                        match self.state.add_date_rule(&pattern, &label) {
                            Some(error) => self.date_pattern_error = error,
                            None => {
                                self.date_pattern_error.clear();
                                self.date_pattern_entry.clear();
                                self.date_label_entry.clear();
                            }
                        }
                    }
                }
            });
            ui.small("Regex with required (?P<year>...), (?P<month>...), (?P<day>...) groups.");
        });
    }

    fn controls_section(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let run_enabled = self.state.can_run() && !self.is_running();
            if ui
                .add_enabled(run_enabled, egui::Button::new("Run"))
                .clicked()
            {
                self.start_run();
            }
            let cancel_enabled = self.is_running();
            if ui
                .add_enabled(cancel_enabled, egui::Button::new("Cancel"))
                .clicked()
                && let Some(worker) = &self.worker
            {
                worker.cancel.store(true, Ordering::Relaxed);
            }
            let pending = self.state.pending_review_count();
            let review_text = if self.state.can_review() && pending > 0 {
                format!("Review Amounts... ({pending})")
            } else {
                "Review Amounts...".to_string()
            };
            if ui
                .add_enabled(self.state.can_review(), egui::Button::new(review_text))
                .clicked()
            {
                self.open_review();
            }
            if ui
                .add_enabled(
                    self.state.can_categorize(),
                    egui::Button::new("Categorize Amounts..."),
                )
                .clicked()
            {
                self.open_category();
            }
            if ui
                .add_enabled(
                    self.state.can_confirm_spend_dates(),
                    egui::Button::new("Confirm Spend Dates..."),
                )
                .clicked()
            {
                self.open_spend_dates();
            }
            if ui.button("Save Report...").clicked() {
                self.export_with_dialog();
            }
            if !self.state.status_message.is_empty() {
                ui.label(&self.state.status_message);
            }
        });
    }

    fn preview_section(&mut self, ui: &mut egui::Ui) {
        ui.group(|ui| {
            ui.strong("Preview");
            let rows = self.state.preview_rows_shared();
            let mut table = egui_extras::TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .max_scroll_height(280.0)
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
            for width in [130.0, 110.0, 150.0, 100.0, 80.0, 70.0, 65.0, 75.0, 70.0] {
                table = table.column(
                    egui_extras::Column::initial(width)
                        .at_least(50.0)
                        .clip(true),
                );
            }
            table
                .header(20.0, |mut header| {
                    for label in [
                        "Source File",
                        "Location",
                        "Matched Text",
                        "Rule",
                        "Value",
                        "Status",
                        "Read As",
                        "Confidence",
                        "Review",
                    ] {
                        header.col(|ui| {
                            ui.strong(label);
                        });
                    }
                })
                .body(|body| {
                    body.rows(18.0, rows.len(), |mut row| {
                        let cells = &rows[row.index()];
                        for cell in cells {
                            row.col(|ui| {
                                ui.add(egui::Label::new(cell.as_str()).truncate());
                            });
                        }
                    });
                });
        });
    }

    // ---- windows ----

    fn review_window_ui(&mut self, ui: &mut egui::Ui) {
        ui.label(
            "These amounts were recognised from pixels, not read from a text layer.\n\
             Check each against the image before trusting the total.",
        );
        self.sync_review_form();
        let Some(key) = self.state.current_review_match() else {
            ui.label("Nothing left to review.");
            return;
        };
        let Some(m) = self.state.get_match(key).cloned() else {
            ui.label("Nothing left to review.");
            return;
        };

        // Crop image
        match &m.crop_png {
            Some(bytes) => {
                let needs_texture = match &self.review_texture {
                    Some((cached_key, _)) => *cached_key != key,
                    None => true,
                };
                if needs_texture {
                    if let Ok(decoded) = image::load_from_memory(bytes) {
                        let mut rgb = decoded.to_rgb8();
                        let actual_scale = (220 / rgb.height().max(1)).clamp(1, 4);
                        if actual_scale > 1 {
                            rgb = image::imageops::resize(
                                &rgb,
                                rgb.width() * actual_scale,
                                rgb.height() * actual_scale,
                                image::imageops::FilterType::Lanczos3,
                            );
                        }
                        let size = [rgb.width() as usize, rgb.height() as usize];
                        let rgba = rgb.into_raw();
                        let color_image = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
                        let texture = ui.ctx().load_texture(
                            format!("crop_{}_{}", key.0, key.1),
                            color_image,
                            egui::TextureOptions::LINEAR,
                        );
                        self.review_texture = Some((key, texture));
                    } else {
                        self.review_texture = None;
                    }
                }
                if let Some((_, texture)) = &self.review_texture {
                    let size = texture.resolution_vec2();
                    ui.add(egui::Image::from_texture(egui::load::SizedTexture::new(
                        texture.id(),
                        size,
                    )));
                } else {
                    ui.label("(no image available for this amount)");
                }
            }
            None => {
                ui.label("(no image available for this amount)");
            }
        }

        ui.label(review_caption_text(&m));

        // Second opinion (optional handwriting model)
        let compute_here = self.review_second_key == Some(key);
        let reading = if compute_here {
            self.state.second_opinion(key)
        } else {
            self.state
                .cached_second_opinion(key)
                .and_then(|cached| cached)
        };
        if let Some(reading) = &reading {
            let disagrees = handwriting::disagrees(&m.raw_text, Some(reading));
            ui.horizontal(|ui| {
                if disagrees {
                    ui.label(format!(
                        "Handwriting model reads: {reading}   (DISAGREES — check carefully)"
                    ));
                } else {
                    ui.label(format!("Handwriting model reads: {reading}   (agrees)"));
                }
                if ui.button("Use this").clicked() {
                    let error = self
                        .state
                        .use_second_opinion(key, Self::note_opt(&self.review_note));
                    self.review_error = error.unwrap_or_default();
                    if self.review_error.is_empty() {
                        self.state.next_review();
                        self.review_form_key = None;
                        self.review_second_key = self.state.current_review_match();
                    }
                }
            });
        }

        ui.horizontal(|ui| {
            ui.label("Amount:");
            ui.add(egui::TextEdit::singleline(&mut self.review_entry).desired_width(140.0));
            if ui.button("Save correction").clicked() {
                let error = self.state.apply_correction(
                    key,
                    &self.review_entry,
                    Self::note_opt(&self.review_note),
                );
                self.review_error = error.unwrap_or_default();
                if self.review_error.is_empty() {
                    self.state.next_review();
                    self.review_form_key = None;
                    self.review_second_key = self.state.current_review_match();
                }
            }
            if ui.button("Looks right").clicked() {
                self.state
                    .accept_reading(key, Self::note_opt(&self.review_note));
                self.review_error.clear();
                self.state.next_review();
                self.review_form_key = None;
                self.review_second_key = self.state.current_review_match();
            }
        });
        ui.horizontal(|ui| {
            ui.label("Note (optional):");
            ui.add(egui::TextEdit::singleline(&mut self.review_note).desired_width(360.0));
        });
        if !self.review_error.is_empty() {
            ui.colored_label(egui::Color32::RED, &self.review_error);
        }
        ui.horizontal(|ui| {
            if ui.button("< Previous").clicked() {
                self.state.previous_review();
                self.review_form_key = None;
                self.review_second_key = self.state.current_review_match();
            }
            if ui.button("Next >").clicked() {
                self.state.next_review();
                self.review_form_key = None;
                self.review_second_key = self.state.current_review_match();
            }
            let queue = self.state.reviewable_matches(false);
            ui.label(format!(
                "{} of {}",
                self.state.review_index.min(queue.len().saturating_sub(1)) + 1,
                queue.len()
            ));
        });
    }

    fn category_window_ui(&mut self, ui: &mut egui::Ui) {
        ui.label(
            "Every amount needs a category.\nThe category rules suggest one from the line the \
             amount was found on.",
        );
        self.sync_category_form();
        let Some(key) = self.state.current_category_match() else {
            ui.label("Nothing left to categorize.");
            return;
        };
        let Some(m) = self.state.get_match(key).cloned() else {
            ui.label("Nothing left to categorize.");
            return;
        };
        ui.label(category_caption_text(&m));
        let suggestion = self.state.suggest_category(key);
        ui.horizontal(|ui| {
            match &suggestion {
                Some(s) => ui.label(format!("Suggested: {s}")),
                None => ui.label("No category suggestion for this line."),
            };
            if suggestion.is_some() && ui.button("Use this").clicked() {
                let error = self
                    .state
                    .accept_category_suggestion(key, Self::note_opt(&self.category_note));
                self.category_error = error.unwrap_or_default();
                if self.category_error.is_empty() {
                    self.state.next_category_review();
                    self.category_form_key = None;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Category:");
            ui.add(egui::TextEdit::singleline(&mut self.category_entry).desired_width(200.0));
            if ui.button("Confirm category").clicked() {
                let error = self.state.confirm_category(
                    key,
                    &self.category_entry,
                    Self::note_opt(&self.category_note),
                );
                self.category_error = error.unwrap_or_default();
                if self.category_error.is_empty() {
                    self.state.next_category_review();
                    self.category_form_key = None;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Note (optional):");
            ui.add(egui::TextEdit::singleline(&mut self.category_note).desired_width(360.0));
        });
        if !self.category_error.is_empty() {
            ui.colored_label(egui::Color32::RED, &self.category_error);
        }
        ui.horizontal(|ui| {
            if ui.button("< Previous").clicked() {
                self.state.previous_category_review();
                self.category_form_key = None;
            }
            if ui.button("Next >").clicked() {
                self.state.next_category_review();
                self.category_form_key = None;
            }
            let queue = self.state.category_queue();
            ui.label(format!(
                "{} of {}",
                self.state
                    .category_review_index
                    .min(queue.len().saturating_sub(1))
                    + 1,
                queue.len()
            ));
        });
    }

    fn spend_date_window_ui(&mut self, ui: &mut egui::Ui) {
        ui.label(
            "Every amount needs a spend date, or a deliberate \"no date applies.\"\nThe nearest \
             date found in the document is suggested below.",
        );
        self.sync_spend_date_form();
        let Some(key) = self.state.current_spend_date_match() else {
            ui.label("Nothing left to confirm.");
            return;
        };
        let Some(m) = self.state.get_match(key).cloned() else {
            ui.label("Nothing left to confirm.");
            return;
        };
        ui.label(spend_date_caption_text(&m));
        let suggestion = self.state.suggest_spend_date(key);
        ui.horizontal(|ui| {
            match suggestion {
                Some(date) => ui.label(format!("Suggested: {}", date.format("%Y-%m-%d"))),
                None => ui.label("No date suggestion found in this document."),
            };
            if suggestion.is_some() && ui.button("Use this").clicked() {
                let error = self
                    .state
                    .accept_date_suggestion(key, Self::note_opt(&self.spend_date_note));
                self.spend_date_error = error.unwrap_or_default();
                if self.spend_date_error.is_empty() {
                    self.state.next_spend_date_review();
                    self.spend_date_form_key = None;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Date:");
            ui.add(egui::TextEdit::singleline(&mut self.spend_date_entry).desired_width(140.0));
            if ui.button("Save date").clicked() {
                let error = self.state.confirm_spend_date(
                    key,
                    &self.spend_date_entry,
                    Self::note_opt(&self.spend_date_note),
                );
                self.spend_date_error = error.unwrap_or_default();
                if self.spend_date_error.is_empty() {
                    self.state.next_spend_date_review();
                    self.spend_date_form_key = None;
                }
            }
            if ui.button("No date applies").clicked() {
                self.state
                    .confirm_no_date(key, Self::note_opt(&self.spend_date_note));
                self.spend_date_error.clear();
                self.state.next_spend_date_review();
                self.spend_date_form_key = None;
            }
        });
        ui.horizontal(|ui| {
            ui.label("Note (optional):");
            ui.add(egui::TextEdit::singleline(&mut self.spend_date_note).desired_width(360.0));
        });
        if !self.spend_date_error.is_empty() {
            ui.colored_label(egui::Color32::RED, &self.spend_date_error);
        }
        ui.horizontal(|ui| {
            if ui.button("< Previous").clicked() {
                self.state.previous_spend_date_review();
                self.spend_date_form_key = None;
            }
            if ui.button("Next >").clicked() {
                self.state.next_spend_date_review();
                self.spend_date_form_key = None;
            }
            let queue = self.state.spend_date_queue();
            ui.label(format!(
                "{} of {}",
                self.state
                    .spend_date_review_index
                    .min(queue.len().saturating_sub(1))
                    + 1,
                queue.len()
            ));
        });
    }

    fn help_window_ui(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .max_height(420.0)
            .show(ui, |ui| {
                ui.monospace(CUSTOM_PATTERN_HELP);
            });
        ui.horizontal(|ui| {
            if ui.button("Use example").clicked() {
                self.custom_pattern_entry = CUSTOM_PATTERN_EXAMPLE_PATTERN.to_string();
                self.custom_label_entry = CUSTOM_PATTERN_EXAMPLE_LABEL.to_string();
            }
            if ui.button("Close").clicked() {
                self.show_help_window = false;
            }
        });
    }
}

impl eframe::App for CostExtractorApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_worker(ctx);
        self.handle_dropped_files(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("main_scroll")
                .show(ui, |ui| {
                    self.files_section(ui);
                    self.money_formats_section(ui);
                    self.categories_section(ui);
                    self.date_formats_section(ui);
                    self.controls_section(ui);
                    self.preview_section(ui);
                });
        });

        if self.show_review_window {
            let mut open = self.show_review_window;
            egui::Window::new("Review guessed amounts")
                .open(&mut open)
                .show(&ctx, |ui| self.review_window_ui(ui));
            self.show_review_window = open;
        }
        if self.show_category_window {
            let mut open = self.show_category_window;
            egui::Window::new("Categorize amounts")
                .open(&mut open)
                .show(&ctx, |ui| self.category_window_ui(ui));
            self.show_category_window = open;
        }
        if self.show_spend_date_window {
            let mut open = self.show_spend_date_window;
            egui::Window::new("Confirm spend dates")
                .open(&mut open)
                .show(&ctx, |ui| self.spend_date_window_ui(ui));
            self.show_spend_date_window = open;
        }
        if self.show_help_window {
            let mut open = self.show_help_window;
            egui::Window::new("Custom money-format patterns")
                .open(&mut open)
                .show(&ctx, |ui| self.help_window_ui(ui));
            self.show_help_window = open;
        }
        if self.info_message.is_some() {
            let mut close = false;
            egui::Window::new("Cost Extractor").show(&ctx, |ui| {
                if let Some(message) = &self.info_message {
                    ui.label(message);
                }
                if ui.button("OK").clicked() {
                    close = true;
                }
            });
            if close {
                self.info_message = None;
            }
        }
    }
}

pub fn run_gui() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 850.0])
            .with_title("Cost Extractor"),
        ..Default::default()
    };
    eframe::run_native(
        "Cost Extractor",
        options,
        Box::new(|_cc| Ok(Box::new(CostExtractorApp::new()))),
    )
}
