mod common;

use chrono::NaiveDate;
use cost_extractor::extractors::base::{Provenance, Status};
use cost_extractor::gui::{
    AppState, category_caption_text, category_review_summary_text, review_caption_text,
    spend_date_caption_text, spend_date_review_summary_text,
};
use cost_extractor::pipeline::{DocumentResult, MatchRecord, PipelineResult};
use rust_decimal::Decimal;
use std::path::PathBuf;
use std::str::FromStr;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn date(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

fn match_record(value: &str, confidence: Option<f64>) -> MatchRecord {
    let mut m = MatchRecord::new(
        "scan.pdf",
        "page 1",
        format!("${value}"),
        "standard",
        dec(value),
    );
    m.provenance = if confidence.is_none() {
        Provenance::Text
    } else {
        Provenance::Ocr
    };
    m.confidence = confidence;
    if confidence.is_some() {
        m.crop_png = Some(common::png_bytes(90, 30));
    }
    m
}

fn match_no_crop(value: &str, confidence: f64) -> MatchRecord {
    let mut m = match_record(value, Some(confidence));
    m.crop_png = None;
    m
}

fn load(state: &mut AppState, matches: Vec<MatchRecord>) -> PipelineResult {
    let subtotal = matches.iter().fold(Decimal::ZERO, |acc, m| acc + m.value);
    let mut doc = DocumentResult::new("scan.pdf", Status::Ok);
    doc.matches = matches;
    doc.subtotal = subtotal;
    let result = PipelineResult::from_documents(vec![doc]);
    state.set_result(result);
    state.last_result.clone().unwrap()
}

fn load_with_text(state: &mut AppState, matches: Vec<MatchRecord>, full_text: &str) {
    let subtotal = matches.iter().fold(Decimal::ZERO, |acc, m| acc + m.value);
    let mut doc = DocumentResult::new("scan.pdf", Status::Ok);
    doc.matches = matches;
    doc.subtotal = subtotal;
    doc.full_text = full_text.to_string();
    state.set_result(PipelineResult::from_documents(vec![doc]));
}

// ---- review pane ----

#[test]
fn only_guessed_amounts_are_offered_for_review() {
    let mut app = AppState::new();
    load(
        &mut app,
        vec![
            match_record("100.00", None),
            match_record("340.00", Some(84.0)),
        ],
    );
    let keys = app.reviewable_matches(false);
    assert_eq!(keys.len(), 1);
    assert_eq!(app.get_match(keys[0]).unwrap().value, dec("340.00"));
}

#[test]
fn confidently_read_amounts_are_still_offered_and_doubtful_first() {
    let mut app = AppState::new();
    load(
        &mut app,
        vec![
            match_record("440.00", Some(84.0)),
            match_record("40.00", Some(31.0)),
        ],
    );
    let keys = app.reviewable_matches(false);
    assert_eq!(keys.len(), 2);
    assert_eq!(app.get_match(keys[0]).unwrap().confidence, Some(31.0));
    assert_eq!(app.get_match(keys[1]).unwrap().confidence, Some(84.0));
}

#[test]
fn nothing_to_review_when_everything_came_from_a_text_layer() {
    let mut app = AppState::new();
    load(&mut app, vec![match_record("100.00", None)]);
    assert!(app.reviewable_matches(false).is_empty());
    assert!(!app.can_review());
}

#[test]
fn correction_parsing_and_acceptance() {
    let mut app = AppState::new();
    let m = match_record("440.00", Some(84.0));
    load(&mut app, vec![m]);
    let key = (0, 0);
    assert_eq!(app.apply_correction(key, "$1,240.50", None), None);
    assert_eq!(
        app.get_match(key).unwrap().effective_value(),
        dec("1240.50")
    );
    assert_eq!(app.apply_correction(key, "($200.00)", None), None);
    assert_eq!(
        app.get_match(key).unwrap().effective_value(),
        dec("-200.00")
    );
    assert!(app.apply_correction(key, "nine hundred", None).is_some());
    assert!(app.apply_correction(key, "   ", None).is_some());
}

#[test]
fn accept_reading_marks_reviewed_without_changing_value_and_drops_from_queue() {
    let mut app = AppState::new();
    let a = match_record("440.00", Some(84.0));
    let b = match_record("40.00", Some(31.0));
    load(&mut app, vec![a, b]);
    let key_b = app.reviewable_matches(false)[0];
    app.accept_reading(key_b, None);
    let m = app.get_match(key_b).unwrap();
    assert!(m.value_reviewed());
    assert_eq!(m.effective_value(), dec("40.00"));
    assert!(!m.value_needs_review());
    assert_eq!(
        m.value_revisions.last().unwrap().note.as_deref(),
        Some("confirmed")
    );
    assert_eq!(app.reviewable_matches(true).len(), 1);
}

#[test]
fn accept_reading_note_handling() {
    let mut app = AppState::new();
    load(&mut app, vec![match_record("340.00", Some(84.0))]);
    app.accept_reading((0, 0), Some("   "));
    assert_eq!(
        app.get_match((0, 0))
            .unwrap()
            .value_revisions
            .last()
            .unwrap()
            .note
            .as_deref(),
        Some("confirmed")
    );
    let mut app2 = AppState::new();
    load(&mut app2, vec![match_record("340.00", Some(84.0))]);
    app2.accept_reading((0, 0), Some("double-checked against the invoice"));
    assert_eq!(
        app2.get_match((0, 0))
            .unwrap()
            .value_revisions
            .last()
            .unwrap()
            .note
            .as_deref(),
        Some("double-checked against the invoice")
    );
}

#[test]
fn correction_note_none_and_explicit() {
    let mut app = AppState::new();
    load(&mut app, vec![match_record("440.00", Some(84.0))]);
    app.apply_correction((0, 0), "940.00", None);
    assert!(
        app.get_match((0, 0))
            .unwrap()
            .value_revisions
            .last()
            .unwrap()
            .note
            .is_none()
    );
    app.apply_correction((0, 0), "950.00", Some("fixed typo"));
    assert_eq!(
        app.get_match((0, 0))
            .unwrap()
            .value_revisions
            .last()
            .unwrap()
            .note
            .as_deref(),
        Some("fixed typo")
    );
}

#[test]
fn corrections_reach_preview_rows() {
    let mut app = AppState::new();
    load(&mut app, vec![match_record("440.00", Some(84.0))]);
    app.apply_correction((0, 0), "940.00", None);
    let rows = app.preview_rows();
    assert!(rows.iter().any(|r| r.iter().any(|c| c == "940.00")));
    assert!(
        rows.iter()
            .any(|r| r[0] == "GRAND TOTAL" && r[4] == "940.00")
    );
}

#[test]
fn queue_navigation_clamps_at_end() {
    let mut app = AppState::new();
    load(&mut app, vec![match_record("340.00", Some(84.0))]);
    let first = app.current_review_match().unwrap();
    app.next_review();
    app.next_review();
    assert_eq!(app.current_review_match().unwrap(), first);

    let mut app2 = AppState::new();
    load(
        &mut app2,
        vec![
            match_record("440.00", Some(84.0)),
            match_record("40.00", Some(31.0)),
        ],
    );
    let first = app2.current_review_match().unwrap();
    app2.next_review();
    assert_ne!(app2.current_review_match().unwrap(), first);
}

#[test]
fn a_guess_with_no_crop_is_still_reviewable() {
    let mut app = AppState::new();
    load(&mut app, vec![match_no_crop("340.00", 84.0)]);
    assert_eq!(app.reviewable_matches(false).len(), 1);
    assert_eq!(app.current_review_match(), Some((0, 0)));
}

#[test]
fn review_button_state_and_pending_count() {
    let mut app = AppState::new();
    assert!(!app.can_review());
    load(&mut app, vec![match_record("100.00", None)]);
    assert!(!app.can_review());
    load(
        &mut app,
        vec![
            match_record("440.00", Some(84.0)),
            match_record("40.00", Some(31.0)),
        ],
    );
    assert!(app.can_review());
    assert_eq!(app.pending_review_count(), 2);
    app.accept_reading((0, 0), None);
    assert_eq!(app.pending_review_count(), 1);
}

// ---- captions ----

#[test]
fn review_captions_report_revision_history() {
    let mut m = match_record("440.00", Some(84.0));
    assert!(review_caption_text(&m).contains("not yet reviewed"));
    cost_extractor::revisions::record_revision(&mut m.value_revisions, dec("940.00"), None, None);
    let text = review_caption_text(&m);
    assert!(text.contains("reviewed once"));
    assert!(text.contains("940.00"));
    assert!(!text.contains("$940.00"));
    cost_extractor::revisions::record_revision(
        &mut m.value_revisions,
        dec("900.00"),
        Some("fixed typo"),
        None,
    );
    let text = review_caption_text(&m);
    assert!(text.contains("reviewed 2x"), "{text}");
    assert!(text.contains("(fixed typo)"), "{text}");
    assert!(!text.contains("()"), "{text}");
    assert!(!text.contains("(None)"), "{text}");
}

#[test]
fn category_and_spend_date_captions() {
    let mut m = match_record("100.00", None);
    m.line_text = "Materials".into();
    assert!(category_caption_text(&m).contains("(not yet reviewed)"));
    cost_extractor::revisions::record_revision(
        &mut m.category_revisions,
        Some("Materials".into()),
        Some("from invoice"),
        None,
    );
    assert!(category_review_summary_text(&m).contains("reviewed once: Materials"));
    let mut d = match_record("100.00", None);
    assert!(spend_date_caption_text(&d).contains("(not yet reviewed)"));
    cost_extractor::revisions::record_revision::<Option<NaiveDate>>(
        &mut d.spend_date_revisions,
        None,
        Some("confirmed no associated date"),
        None,
    );
    assert!(spend_date_review_summary_text(&d).contains("reviewed once: no date"));
    assert!(spend_date_caption_text(&d).contains("amount: $100.00"));
}

// ---- category review ----

#[test]
fn suggest_category_finds_from_line_and_caches() {
    let mut app = AppState::new();
    let mut m = match_record("100.00", None);
    m.line_text = "materials delivered today".into();
    load(&mut app, vec![m]);
    assert_eq!(app.suggest_category((0, 0)), Some("Materials".to_string()));
    app.get_match_mut((0, 0)).unwrap().line_text = "nothing relevant now".into();
    assert_eq!(app.suggest_category((0, 0)), Some("Materials".to_string()));
}

#[test]
fn suggest_category_none_with_no_match() {
    let mut app = AppState::new();
    let mut m = match_record("100.00", None);
    m.line_text = "nothing relevant here".into();
    load(&mut app, vec![m]);
    assert_eq!(app.suggest_category((0, 0)), None);
}

#[test]
fn confirm_and_accept_category() {
    let mut app = AppState::new();
    let mut m = match_record("100.00", None);
    m.line_text = "materials delivered today".into();
    load(&mut app, vec![m]);
    assert!(app.confirm_category((0, 0), "   ", None).is_some());
    assert!(!app.get_match((0, 0)).unwrap().category_reviewed());
    assert_eq!(app.confirm_category((0, 0), "Materials", None), None);
    assert_eq!(
        app.get_match((0, 0)).unwrap().effective_category(),
        Some("Materials".to_string())
    );
    app.confirm_category((0, 0), "Labor", Some("reclassified"));
    let mref = app.get_match((0, 0)).unwrap();
    let values: Vec<Option<String>> = mref
        .category_revisions
        .iter()
        .map(|r| r.value.clone())
        .collect();
    assert_eq!(values, vec![Some("Materials".into()), Some("Labor".into())]);
    assert_eq!(
        mref.category_revisions.last().unwrap().note.as_deref(),
        Some("reclassified")
    );

    let mut app2 = AppState::new();
    let mut m2 = match_record("100.00", None);
    m2.line_text = "materials delivered today".into();
    load(&mut app2, vec![m2]);
    assert_eq!(app2.accept_category_suggestion((0, 0), None), None);
    assert_eq!(
        app2.get_match((0, 0)).unwrap().effective_category(),
        Some("Materials".into())
    );

    let mut app3 = AppState::new();
    let mut m3 = match_record("100.00", None);
    m3.line_text = "nothing relevant here".into();
    load(&mut app3, vec![m3]);
    assert!(app3.accept_category_suggestion((0, 0), None).is_some());
    assert!(!app3.get_match((0, 0)).unwrap().category_reviewed());
}

#[test]
fn category_suggestion_cache_clears_between_runs() {
    let mut app = AppState::new();
    let mut m1 = match_record("100.00", None);
    m1.line_text = "materials delivered".into();
    load(&mut app, vec![m1]);
    assert_eq!(app.suggest_category((0, 0)), Some("Materials".into()));

    let mut m2 = match_record("200.00", None);
    m2.line_text = "nothing relevant here".into();
    load(&mut app, vec![m2]);
    assert_eq!(app.suggest_category((0, 0)), None);
}

#[test]
fn category_rule_add_remove_toggle_invalidates_cache() {
    let mut app = AppState::new();
    let mut m = match_record("100.00", None);
    m.line_text = "building permit".into();
    load(&mut app, vec![m]);
    assert_eq!(app.suggest_category((0, 0)), None);
    assert_eq!(app.add_category_rule(r"\bpermits?\b", "Permits"), None);
    assert_eq!(app.suggest_category((0, 0)), Some("Permits".into()));
    let custom_id = app
        .category_rules
        .iter()
        .find(|r| !r.built_in)
        .unwrap()
        .id
        .clone();
    app.remove_category_rule(&custom_id);
    assert!(app.category_rules.iter().all(|r| r.built_in));
    assert_eq!(app.suggest_category((0, 0)), None);

    let mut app2 = AppState::new();
    let mut m2 = match_record("100.00", None);
    m2.line_text = "materials delivered".into();
    load(&mut app2, vec![m2]);
    assert_eq!(app2.suggest_category((0, 0)), Some("Materials".into()));
    app2.toggle_category_rule("materials", false);
    assert_eq!(app2.suggest_category((0, 0)), None);
}

#[test]
fn category_rule_errors_and_removal() {
    let mut app = AppState::new();
    let before = app.category_rules.len();
    assert!(app.add_category_rule(r"\bpermits?\b(", "Broken").is_some());
    assert_eq!(app.category_rules.len(), before);
    assert_eq!(app.add_category_rule(r"\bpermits?\b", "Permits"), None);
    assert!(
        app.category_rules
            .iter()
            .any(|r| r.label == "Permits" && !r.built_in)
    );
    let custom_id = app
        .category_rules
        .iter()
        .find(|r| !r.built_in)
        .unwrap()
        .id
        .clone();
    app.remove_category_rule(&custom_id);
    assert!(app.category_rules.iter().all(|r| r.built_in));
}

#[test]
fn category_queue_navigation_and_new_run_refresh() {
    let mut app = AppState::new();
    let mut a = match_record("100.00", None);
    a.line_text = "first run line".into();
    load(&mut app, vec![a]);
    assert_eq!(app.category_queue().len(), 1);
    assert!(app.can_categorize());
    app.next_category_review();
    app.next_category_review();
    assert!(app.current_category_match().is_some());

    let mut b = match_record("200.00", None);
    b.line_text = "second run line".into();
    load(&mut app, vec![b]);
    let key = app.current_category_match().unwrap();
    let text = category_caption_text(app.get_match(key).unwrap());
    assert!(text.contains("second run line"));
    assert!(!text.contains("first run line"));
}

#[test]
fn export_report_passes_live_category_and_date_rules() {
    let mut app = AppState::new();
    let mut m = match_record("100.00", None);
    m.line_text = "materials delivered today".into();
    load(&mut app, vec![m]);
    let dir = common::temp_dir();
    let path = dir.path().join("report.xlsx");
    assert!(app.export_report(&path).is_none());
    let ws = common::sheet_range(&path, "Details");
    let header = common::row_header_strings(&ws);
    let cat_col = common::header_index(&header, "Category");
    assert_eq!(
        common::cell_string(&ws, 1, cat_col).as_deref(),
        Some("Materials (suggested, unconfirmed)")
    );
}

// ---- spend dates ----

#[test]
fn suggest_spend_date_finds_nearest_and_caches() {
    let mut app = AppState::new();
    let full_text = "Invoice dated 06/14/2026.\n\nAmount: $100.00 due.";
    let mut m = match_record("100.00", None);
    m.doc_offset = full_text.find("$100.00").unwrap();
    load_with_text(&mut app, vec![m], full_text);
    assert_eq!(app.suggest_spend_date((0, 0)), Some(date(2026, 6, 14)));

    // Swap the document text out from under the cache: cached answer remains.
    app.last_result.as_mut().unwrap().documents[0].full_text = "nothing here".into();
    assert_eq!(app.suggest_spend_date((0, 0)), Some(date(2026, 6, 14)));

    let mut app2 = AppState::new();
    let text2 = "No dates anywhere in this text, just $100.00.";
    let mut m2 = match_record("100.00", None);
    m2.doc_offset = text2.find("$100.00").unwrap();
    load_with_text(&mut app2, vec![m2], text2);
    assert_eq!(app2.suggest_spend_date((0, 0)), None);
}

#[test]
fn confirm_spend_date_and_accept_suggestion_and_no_date() {
    let mut app = AppState::new();
    load(&mut app, vec![match_record("100.00", None)]);
    assert!(app.confirm_spend_date((0, 0), "not a date", None).is_some());
    assert!(!app.get_match((0, 0)).unwrap().spend_date_reviewed());
    assert_eq!(app.confirm_spend_date((0, 0), "06/14/2026", None), None);
    assert_eq!(
        app.get_match((0, 0)).unwrap().effective_spend_date(),
        Some(date(2026, 6, 14))
    );
    app.confirm_spend_date((0, 0), "06/01/2026", None);
    app.confirm_spend_date((0, 0), "06/14/2026", Some("fixed typo"));
    let values: Vec<Option<NaiveDate>> = app
        .get_match((0, 0))
        .unwrap()
        .spend_date_revisions
        .iter()
        .map(|r| r.value)
        .collect();
    assert_eq!(
        values,
        vec![
            Some(date(2026, 6, 14)),
            Some(date(2026, 6, 1)),
            Some(date(2026, 6, 14))
        ]
    );
    assert_eq!(
        app.get_match((0, 0))
            .unwrap()
            .spend_date_revisions
            .last()
            .unwrap()
            .note
            .as_deref(),
        Some("fixed typo")
    );

    let mut app2 = AppState::new();
    let full_text = "Dated 06/14/2026, amount $100.00.";
    let mut m = match_record("100.00", None);
    m.doc_offset = full_text.find("$100.00").unwrap();
    load_with_text(&mut app2, vec![m], full_text);
    assert_eq!(app2.accept_date_suggestion((0, 0), None), None);
    assert_eq!(
        app2.get_match((0, 0)).unwrap().effective_spend_date(),
        Some(date(2026, 6, 14))
    );
    assert_eq!(
        app2.get_match((0, 0))
            .unwrap()
            .spend_date_revisions
            .last()
            .unwrap()
            .note
            .as_deref(),
        Some("confirmed")
    );

    let mut app3 = AppState::new();
    let text3 = "No dates here, just $100.00.";
    let mut m3 = match_record("100.00", None);
    m3.doc_offset = text3.find("$100.00").unwrap();
    load_with_text(&mut app3, vec![m3], text3);
    assert!(app3.accept_date_suggestion((0, 0), None).is_some());
    assert!(!app3.get_match((0, 0)).unwrap().spend_date_reviewed());

    let mut app4 = AppState::new();
    load(&mut app4, vec![match_record("100.00", None)]);
    assert_eq!(app4.confirm_no_date((0, 0), None), None);
    let m4 = app4.get_match((0, 0)).unwrap();
    assert!(m4.spend_date_reviewed());
    assert!(m4.effective_spend_date().is_none());
    assert_eq!(
        m4.spend_date_revisions.last().unwrap().note.as_deref(),
        Some("confirmed no associated date")
    );
}

#[test]
fn date_rule_add_remove_toggle_and_cache_invalidation() {
    let mut app = AppState::new();
    let full_text = "Reference 2026-06-14, amount $100.00.";
    let mut m = match_record("100.00", None);
    m.doc_offset = full_text.find("$100.00").unwrap();
    load_with_text(&mut app, vec![m], full_text);
    assert_eq!(app.suggest_spend_date((0, 0)), None);
    assert_eq!(
        app.add_date_rule(r"(?P<year>\d{4})-(?P<month>\d{2})-(?P<day>\d{2})", "ISO"),
        None
    );
    assert_eq!(app.suggest_spend_date((0, 0)), Some(date(2026, 6, 14)));
    let custom_id = app
        .date_rules
        .iter()
        .find(|r| !r.built_in)
        .unwrap()
        .id
        .clone();
    app.remove_date_rule(&custom_id);
    assert!(app.date_rules.iter().all(|r| r.built_in));
    assert_eq!(app.suggest_spend_date((0, 0)), None);

    let mut app2 = AppState::new();
    let full_text = "Dated 06/14/2026, amount $100.00.";
    let mut m = match_record("100.00", None);
    m.doc_offset = full_text.find("$100.00").unwrap();
    load_with_text(&mut app2, vec![m], full_text);
    assert_eq!(app2.suggest_spend_date((0, 0)), Some(date(2026, 6, 14)));
    let built_in = app2.date_rules[0].id.clone();
    app2.toggle_date_rule(&built_in, false);
    assert!(!app2.date_rules[0].enabled);
    assert_eq!(app2.suggest_spend_date((0, 0)), None);
}

#[test]
fn date_rule_errors_and_builtin_protection() {
    let mut app = AppState::new();
    let before = app.date_rules.len();
    assert!(app.add_date_rule(r"(?P<year>\d{4}", "Broken").is_some());
    assert_eq!(app.date_rules.len(), before);
    assert_eq!(
        app.add_date_rule(r"(?P<year>\d{4})-(?P<month>\d{2})-(?P<day>\d{2})", "ISO"),
        None
    );
    assert!(
        app.date_rules
            .iter()
            .any(|r| r.label == "ISO" && !r.built_in)
    );
    let custom_id = app
        .date_rules
        .iter()
        .find(|r| !r.built_in)
        .unwrap()
        .id
        .clone();
    app.remove_date_rule(&custom_id);
    assert!(app.date_rules.iter().all(|r| r.built_in));
    let built_in_id = app.date_rules[0].id.clone();
    let count = app.date_rules.len();
    app.remove_date_rule(&built_in_id);
    assert_eq!(app.date_rules.len(), count);
}

#[test]
fn spend_date_queue_navigation_and_cache_clear_between_runs() {
    let mut app = AppState::new();
    load(
        &mut app,
        vec![match_record("100.00", None), match_record("200.00", None)],
    );
    assert_eq!(app.spend_date_queue().len(), 2);
    assert!(app.can_confirm_spend_dates());
    app.next_spend_date_review();
    let first_key = app.current_spend_date_match().unwrap();
    app.confirm_spend_date(first_key, "06/14/2026", None);
    app.next_spend_date_review();
    app.next_spend_date_review();
    assert!(app.current_spend_date_match().is_some());

    let full_text_1 = "Dated 06/14/2026, amount $100.00.";
    let mut m1 = match_record("100.00", None);
    m1.doc_offset = full_text_1.find("$100.00").unwrap();
    load_with_text(&mut app, vec![m1], full_text_1);
    assert_eq!(app.suggest_spend_date((0, 0)), Some(date(2026, 6, 14)));

    let full_text_2 = "No dates in this one, amount $200.00.";
    let mut m2 = match_record("200.00", None);
    m2.doc_offset = full_text_2.find("$200.00").unwrap();
    load_with_text(&mut app, vec![m2], full_text_2);
    assert_eq!(app.suggest_spend_date((0, 0)), None);
}

// ---- main app state / GUI evidence ----

#[test]
fn app_starts_with_all_builtin_rules_enabled() {
    let app = AppState::new();
    assert_eq!(app.rules.len(), 3);
    assert!(app.rules.iter().all(|r| r.enabled && r.built_in));
    assert_eq!(app.category_rules.len(), 4);
    assert_eq!(app.date_rules.len(), 1);
}

#[test]
fn can_run_and_paths() {
    let mut app = AppState::new();
    assert!(!app.can_run());
    let p = PathBuf::from("C:/tmp/a.docx");
    app.add_paths([p.clone(), p.clone()]);
    assert!(app.can_run());
    assert_eq!(app.selected_paths, vec![p.clone()]);
    for r in &mut app.rules {
        r.enabled = false;
    }
    assert!(!app.can_run());
    app.set_result(PipelineResult::from_documents(vec![]));
    app.remove_path(&p);
    assert!(app.selected_paths.is_empty());
}

#[test]
fn can_run_false_when_all_rules_disabled_and_toggle_works() {
    let mut app = AppState::new();
    app.add_paths([PathBuf::from("a.docx")]);
    let ids: Vec<String> = app.rules.iter().map(|r| r.id.clone()).collect();
    for id in ids {
        app.toggle_rule(&id, false);
    }
    assert!(!app.can_run());
    let id = app.rules[0].id.clone();
    app.toggle_rule(&id, true);
    assert!(app.can_run());
}

#[test]
fn add_remove_custom_money_pattern_and_snapshot() {
    let mut app = AppState::new();
    let err = app.add_custom_pattern(r"(?P<amount>\d+)\s?EUR", "Euro");
    assert_eq!(err, None);
    assert!(app.rules.iter().any(|r| r.label == "Euro" && !r.built_in));
    let before = app.rules.len();
    let err = app.add_custom_pattern(r"(?P<amount>\d+", "Broken");
    assert!(err.as_deref().unwrap().contains("Invalid regex"));
    assert_eq!(app.rules.len(), before);
    let custom_id = app.rules.iter().find(|r| !r.built_in).unwrap().id.clone();
    app.remove_custom_rule(&custom_id);
    assert!(app.rules.iter().all(|r| r.built_in));

    let mut app2 = AppState::new();
    app2.add_paths([PathBuf::from("a.docx")]);
    let snapshot = app2.snapshot_active_rules();
    assert_eq!(snapshot.len(), 3);
    let ids: Vec<String> = app2.rules.iter().map(|r| r.id.clone()).collect();
    for id in ids {
        app2.toggle_rule(&id, false);
    }
    assert!(snapshot.iter().all(|r| r.enabled));
    assert!(app2.rules.iter().all(|r| !r.enabled));
}

#[test]
fn export_report_without_a_run_returns_error() {
    let app = AppState::new();
    let err = app.export_report(std::path::Path::new("out.xlsx"));
    assert!(err.unwrap().to_lowercase().contains("run"));
}

#[test]
fn preview_marks_evidence_and_shows_confidence() {
    let mut app = AppState::new();
    load(
        &mut app,
        vec![
            match_record("200.00", Some(95.0)),
            match_record("40.00", Some(31.0)),
        ],
    );
    let rows = app.preview_rows();
    assert!(rows.iter().any(|r| r[8] == "REVIEW"));
    assert!(rows.iter().any(|r| r[7] == "95%"));
    assert!(
        rows.iter()
            .any(|r| r[0] == "OF WHICH NEEDS REVIEW" && r[4] == "40.00")
    );

    let mut app2 = AppState::new();
    load(&mut app2, vec![match_record("100.00", None)]);
    let rows2 = app2.preview_rows();
    assert_eq!(rows2[0][7], "");
    let joined: String = rows2
        .iter()
        .flatten()
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(joined.contains("100.00"));
}

#[test]
fn preview_rows_are_cached_and_invalidated_on_correction() {
    let mut app = AppState::new();
    load(&mut app, vec![match_record("440.00", Some(84.0))]);
    let before = app.preview_rows_shared();
    let before_again = app.preview_rows_shared();
    assert!(std::rc::Rc::ptr_eq(&before, &before_again));
    assert!(before.iter().any(|r| r.iter().any(|c| c == "440.00")));

    app.apply_correction((0, 0), "940.00", None);
    let after = app.preview_rows_shared();
    assert!(!std::rc::Rc::ptr_eq(&before, &after));
    assert!(after.iter().any(|r| r.iter().any(|c| c == "940.00")));

    app.accept_reading((0, 0), None);
    let reviewed = app.preview_rows_shared();
    assert!(!std::rc::Rc::ptr_eq(&after, &reviewed));
    assert!(reviewed.iter().any(|r| r.iter().any(|c| c == "checked")));
}

#[test]
fn file_dialog_patterns_offer_scan_formats() {
    let app = AppState::new();
    let patterns = app.file_dialog_patterns();
    for suffix in cost_extractor::ingestion::IMAGE_SUFFIXES {
        assert!(patterns.contains(&format!("*{suffix}")), "{patterns}");
    }
    assert!(patterns.contains("*.zip"));
}

// ---- optional handwriting second opinion ----

use cost_extractor::gui::HandwritingBackend;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn set_fake_backend(app: &mut AppState, reading: Option<&str>, available: bool) {
    let reading = reading.map(str::to_string);
    app.handwriting_backend = HandwritingBackend {
        is_available: Box::new(move || available),
        read_line: Box::new(move |_| reading.clone()),
    };
}

#[test]
fn no_second_opinion_when_no_model_is_installed() {
    let mut app = AppState::new();
    set_fake_backend(&mut app, None, false);
    load(&mut app, vec![match_record("440.00", Some(82.0))]);
    assert!(app.second_opinion((0, 0)).is_none());
}

#[test]
fn the_model_supplies_a_second_reading_of_the_crop() {
    let mut app = AppState::new();
    set_fake_backend(&mut app, Some("$940.00"), true);
    load(&mut app, vec![match_record("440.00", Some(82.0))]);
    assert_eq!(app.second_opinion((0, 0)).as_deref(), Some("$940.00"));
}

#[test]
fn a_second_opinion_needs_a_crop_to_read() {
    let mut app = AppState::new();
    set_fake_backend(&mut app, Some("$940.00"), true);
    load(&mut app, vec![match_no_crop("440.00", 82.0)]);
    assert!(app.second_opinion((0, 0)).is_none());
}

#[test]
fn second_opinion_disagreement_is_surfaced() {
    let mut app = AppState::new();
    set_fake_backend(&mut app, Some("$940.00"), true);
    load(&mut app, vec![match_record("440.00", Some(82.0))]);
    assert!(app.second_opinion_disagrees((0, 0)));

    let mut app2 = AppState::new();
    set_fake_backend(&mut app2, Some("S 440. 00"), true);
    load(&mut app2, vec![match_record("440.00", Some(82.0))]);
    assert!(!app2.second_opinion_disagrees((0, 0)));
}

#[test]
fn the_second_opinion_never_becomes_a_value_by_itself() {
    let mut app = AppState::new();
    set_fake_backend(&mut app, Some("$940.00"), true);
    load(&mut app, vec![match_record("440.00", Some(82.0))]);
    let _ = app.second_opinion((0, 0));
    let m = app.get_match((0, 0)).unwrap();
    assert!(m.value_revisions.is_empty());
    assert_eq!(m.effective_value(), dec("440.00"));
}

#[test]
fn taking_the_second_opinion_records_it_with_provenance() {
    let mut app = AppState::new();
    set_fake_backend(&mut app, Some("$940.00"), true);
    load(&mut app, vec![match_record("440.00", Some(82.0))]);
    assert_eq!(app.use_second_opinion((0, 0), None), None);
    let m = app.get_match((0, 0)).unwrap();
    assert_eq!(m.effective_value(), dec("940.00"));
    assert!(m.value_reviewed());
    assert_eq!(
        m.value_revisions.last().unwrap().note.as_deref(),
        Some("adopted handwriting model's second opinion")
    );

    let mut app2 = AppState::new();
    set_fake_backend(&mut app2, Some("$940.00"), true);
    load(&mut app2, vec![match_record("440.00", Some(82.0))]);
    assert_eq!(app2.use_second_opinion((0, 0), Some("looked closer")), None);
    let note = app2
        .get_match((0, 0))
        .unwrap()
        .value_revisions
        .last()
        .unwrap()
        .note
        .clone()
        .unwrap();
    assert_eq!(
        note,
        "looked closer (adopted handwriting model's second opinion)"
    );
    assert!(note.contains("adopted handwriting model's second opinion"));
}

#[test]
fn an_unparseable_second_opinion_cannot_be_taken() {
    let mut app = AppState::new();
    set_fake_backend(&mut app, Some("Totalsboro ."), true);
    load(&mut app, vec![match_record("440.00", Some(82.0))]);
    assert!(app.use_second_opinion((0, 0), None).is_some());
    assert!(app.get_match((0, 0)).unwrap().value_revisions.is_empty());
}

#[test]
fn a_panic_in_the_model_does_not_take_out_the_review_pane() {
    let mut app = AppState::new();
    app.handwriting_backend = HandwritingBackend {
        is_available: Box::new(|| true),
        read_line: Box::new(|_| panic!("onnxruntime exploded")),
    };
    load(&mut app, vec![match_record("440.00", Some(82.0))]);
    assert!(app.second_opinion((0, 0)).is_none());
}

#[test]
fn second_opinion_cache_is_cleared_between_runs() {
    let reading = Arc::new(std::sync::Mutex::new(Some("$100.00".to_string())));
    let reading_for_backend = reading.clone();
    let mut app = AppState::new();
    app.handwriting_backend = HandwritingBackend {
        is_available: Box::new(|| true),
        read_line: Box::new(move |_| reading_for_backend.lock().unwrap().clone()),
    };
    load(&mut app, vec![match_record("440.00", Some(82.0))]);
    assert_eq!(app.second_opinion((0, 0)).as_deref(), Some("$100.00"));

    *reading.lock().unwrap() = Some("$999.00".to_string());
    load(&mut app, vec![match_record("200.00", Some(80.0))]);
    assert_eq!(app.second_opinion((0, 0)).as_deref(), Some("$999.00"));
}

#[test]
fn loading_a_run_does_not_invoke_the_handwriting_model() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_backend = calls.clone();
    let mut app = AppState::new();
    app.handwriting_backend = HandwritingBackend {
        is_available: Box::new(|| true),
        read_line: Box::new(move |_| {
            calls_backend.fetch_add(1, Ordering::SeqCst);
            Some("$940.00".to_string())
        }),
    };
    load(&mut app, vec![match_record("440.00", Some(82.0))]);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(app.cached_second_opinion((0, 0)), None);
}
