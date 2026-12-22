mod common;

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use cost_extractor::category_rules::default_rules as default_category_rules;
use cost_extractor::date_rules::default_rules as default_date_rules;
use cost_extractor::extractors::base::{Provenance, Status};
use cost_extractor::pipeline::{DocumentResult, MatchRecord, PipelineResult};
use cost_extractor::report::{REVIEW_FLAG, build_workbook, review_label};
use cost_extractor::revisions::record_revision;
use rust_decimal::Decimal;
use std::path::Path;
use std::str::FromStr;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn at(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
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
    m
}

fn result_from(matches: Vec<MatchRecord>) -> PipelineResult {
    let subtotal = matches.iter().fold(Decimal::ZERO, |acc, m| acc + m.value);
    let mut doc = DocumentResult::new("scan.pdf", Status::Ok);
    doc.matches = matches;
    doc.subtotal = subtotal;
    PipelineResult::from_documents(vec![doc])
}

/// Builds a workbook with optional rules and reads one sheet back.
fn sheet(
    result: &PipelineResult,
    name: &str,
    category_rules: Option<&[cost_extractor::category_rules::CategoryRule]>,
    date_rules: Option<&[cost_extractor::date_rules::DateRule]>,
) -> (tempfile::TempDir, calamine::Range<calamine::Data>) {
    let dir = common::temp_dir();
    let path = dir.path().join("report.xlsx");
    let mut wb = build_workbook(result, category_rules, date_rules).unwrap();
    cost_extractor::report::save_workbook(&mut wb, &path).unwrap();
    let range = common::sheet_range(&path, name);
    (dir, range)
}

fn has_label(range: &calamine::Range<calamine::Data>, label: &str) -> bool {
    (0..range.height()).any(|r| common::cell_string(range, r, 0).as_deref() == Some(label))
}

fn label_row(range: &calamine::Range<calamine::Data>, label: &str) -> usize {
    (0..range.height())
        .find(|&r| common::cell_string(range, r, 0).as_deref() == Some(label))
        .unwrap_or_else(|| panic!("label {label:?} not found"))
}

fn row_pair(range: &calamine::Range<calamine::Data>) -> Vec<(String, f64, f64)> {
    (1..range.height())
        .map(|r| {
            (
                common::cell_string(range, r, 0).unwrap_or_default(),
                common::cell_f64(range, r, 1).unwrap_or(f64::NAN),
                common::cell_f64(range, r, 2).unwrap_or(f64::NAN),
            )
        })
        .collect()
}

// ---- base report ----

fn sample_result() -> PipelineResult {
    let mut m1 = MatchRecord::new(
        "invoice.docx",
        "paragraph 1",
        "$1,234.56",
        "standard",
        dec("1234.56"),
    );
    let mut m2 = MatchRecord::new(
        "invoice.docx",
        "table 1, row 1, col 2",
        "($500)",
        "paren_negative",
        dec("-500"),
    );
    m1.display_name = "invoice.docx".into();
    m2.display_name = "invoice.docx".into();
    let mut doc_a = DocumentResult::new("invoice.docx", Status::Ok);
    doc_a.matches = vec![m1, m2];
    doc_a.subtotal = dec("734.56");
    let mut doc_b = DocumentResult::new("broken.pdf", Status::Error);
    doc_b.message = Some("corrupt or unreadable PDF".into());
    doc_b.subtotal = Decimal::ZERO;
    PipelineResult {
        documents: vec![doc_a, doc_b],
        grand_total: dec("734.56"),
    }
}

#[test]
fn build_workbook_has_expected_sheets() {
    let dir = common::temp_dir();
    let path = dir.path().join("report.xlsx");
    let mut wb = build_workbook(&sample_result(), None, None).unwrap();
    cost_extractor::report::save_workbook(&mut wb, &path).unwrap();
    assert_eq!(
        common::sheet_names(&path),
        vec![
            "Summary",
            "Details",
            "Categories",
            "Revisions",
            "Spend By Month"
        ]
    );
}

#[test]
fn details_sheet_lists_every_match_and_headers() {
    let (_dir, ws) = sheet(&sample_result(), "Details", None, None);
    assert_eq!(
        common::row_header_strings(&ws),
        vec![
            "Source File",
            "Location",
            "Matched Text",
            "Rule",
            "Value",
            "Source",
            "Confidence",
            "Review",
            "Read As Text",
            "Category",
            "Category Review",
            "Spend Date",
            "Spend Date Review",
        ]
    );
    assert_eq!(
        common::row_strings(&ws, 1),
        vec![
            Some("invoice.docx".into()),
            Some("paragraph 1".into()),
            Some("$1,234.56".into()),
            Some("standard".into()),
            Some("1234.56".into()),
            Some("text".into()),
            None,
            None,
            None,
            Some("Uncategorized".into()),
            Some("REVIEW".into()),
            Some("Undated".into()),
            Some("REVIEW".into()),
        ]
    );
    let row3 = common::row_strings(&ws, 2);
    assert_eq!(row3[0].as_deref(), Some("invoice.docx"));
    assert_eq!(row3[2].as_deref(), Some("($500)"));
    assert_eq!(row3[3].as_deref(), Some("paren_negative"));
    assert_eq!(common::cell_f64(&ws, 2, 4), Some(-500.0));
    assert_eq!(row3[9].as_deref(), Some("Uncategorized"));
    assert_eq!(row3[10].as_deref(), Some("REVIEW"));
    assert_eq!(row3[11].as_deref(), Some("Undated"));
}

#[test]
fn summary_sheet_lists_per_document_totals_and_grand_total() {
    let (_dir, ws) = sheet(&sample_result(), "Summary", None, None);
    assert_eq!(
        common::row_header_strings(&ws),
        vec![
            "Document",
            "Status",
            "Amounts Found",
            "Subtotal",
            "Message",
            "Review"
        ]
    );
    assert_eq!(
        common::row_strings(&ws, 1),
        vec![
            Some("invoice.docx".into()),
            Some("OK".into()),
            Some("2".into()),
            Some("734.56".into()),
            None,
            None
        ]
    );
    assert_eq!(
        common::row_strings(&ws, 2),
        vec![
            Some("broken.pdf".into()),
            Some("ERROR".into()),
            Some("0".into()),
            Some("0".into()),
            Some("corrupt or unreadable PDF".into()),
            None
        ]
    );
    let r = label_row(&ws, "Grand Total");
    assert_eq!(common::cell_f64(&ws, r, 3), Some(734.56));
}

// ---- evidence ----

fn evidence_result() -> PipelineResult {
    result_from(vec![
        match_record("100.00", None),
        match_record("200.00", Some(95.0)),
        match_record("40.00", Some(31.0)),
    ])
}

#[test]
fn details_sheet_reports_source_and_confidence() {
    let (_dir, ws) = sheet(&evidence_result(), "Details", None, None);
    let header = common::row_header_strings(&ws);
    assert!(header.contains(&"Source".to_string()));
    assert!(header.contains(&"Confidence".to_string()));
    let source = common::header_index(&header, "Source");
    let confidence = common::header_index(&header, "Confidence");
    let review = common::header_index(&header, "Review");
    let row1 = common::row_strings(&ws, 1);
    assert_eq!(row1[source].as_deref(), Some("text"));
    assert!(row1[confidence].is_none());
    let row2 = common::row_strings(&ws, 2);
    assert_eq!(row2[source].as_deref(), Some("ocr"));
    assert_eq!(common::cell_f64(&ws, 2, confidence), Some(95.0));
    assert!(row2[review].is_none());
    let row3 = common::row_strings(&ws, 3);
    assert_eq!(row3[source].as_deref(), Some("ocr"));
    assert_eq!(row3[review].as_deref(), Some("REVIEW"));
}

#[test]
fn summary_splits_the_total_without_losing_the_combined_one() {
    let (_dir, ws) = sheet(&evidence_result(), "Summary", None, None);
    assert_eq!(
        common::cell_f64(&ws, label_row(&ws, "Grand Total"), 3),
        Some(340.0)
    );
    assert_eq!(
        common::cell_f64(&ws, label_row(&ws, "Of which needs review"), 3),
        Some(40.0)
    );
    assert_eq!(
        common::cell_f64(&ws, label_row(&ws, "Confidently read"), 3),
        Some(300.0)
    );
    assert_eq!(common::cell_string(&ws, 1, 5).as_deref(), Some("REVIEW"));
    assert_eq!(
        common::cell_f64(&ws, label_row(&ws, "Guessed amounts not yet checked"), 2),
        Some(2.0)
    );
}

fn corrected_result() -> PipelineResult {
    let mut read_wrong = match_record("440.00", Some(84.0));
    record_revision(&mut read_wrong.value_revisions, dec("940.00"), None, None);
    let mut checked = match_record("200.00", Some(95.0));
    record_revision(&mut checked.value_revisions, dec("200.00"), None, None);
    let mut doc = DocumentResult::new("scan.pdf", Status::Ok);
    doc.matches = vec![read_wrong, checked];
    doc.subtotal = dec("640.00");
    PipelineResult::from_documents(vec![doc])
}

#[test]
fn corrections_reach_details_summary_and_labels() {
    let result = corrected_result();
    let (_dir, details) = sheet(&result, "Details", None, None);
    let header = common::row_header_strings(&details);
    let value_col = common::header_index(&header, "Value");
    let read_as_col = common::header_index(&header, "Read As Text");
    let review_col = common::header_index(&header, "Review");
    assert_eq!(common::cell_f64(&details, 1, value_col), Some(940.0));
    assert_eq!(
        common::cell_string(&details, 1, read_as_col).as_deref(),
        Some("$440.00")
    );
    assert_eq!(
        common::cell_string(&details, 1, review_col).as_deref(),
        Some("corrected")
    );
    assert_eq!(
        common::cell_string(&details, 2, review_col).as_deref(),
        Some("checked")
    );

    let (_dir2, summary) = sheet(&result, "Summary", None, None);
    assert_eq!(
        common::cell_f64(&summary, label_row(&summary, "Grand Total"), 3),
        Some(1140.0)
    );
}

#[test]
fn revisions_sheet_header_and_rows() {
    let dir = common::temp_dir();
    let path = dir.path().join("empty.xlsx");
    let mut wb = build_workbook(&PipelineResult::from_documents(vec![]), None, None).unwrap();
    cost_extractor::report::save_workbook(&mut wb, &path).unwrap();
    let ws = common::sheet_range(&path, "Revisions");
    assert_eq!(
        common::row_header_strings(&ws),
        vec![
            "Source File",
            "Location",
            "Matched Text",
            "Rule",
            "Dimension",
            "Revised From",
            "Revised To",
            "Timestamp",
            "Note",
        ]
    );

    let mut m = match_record("440.00", Some(84.0));
    record_revision(
        &mut m.value_revisions,
        dec("900.00"),
        None,
        Some(at(2026, 9, 3, 10, 14)),
    );
    record_revision(
        &mut m.value_revisions,
        dec("940.00"),
        Some("fixed typo"),
        Some(at(2026, 9, 3, 10, 22)),
    );
    let mut doc = DocumentResult::new("scan.pdf", Status::Ok);
    doc.matches = vec![m];
    doc.subtotal = dec("440.00");
    let result = PipelineResult::from_documents(vec![doc]);
    let (_dir2, ws) = sheet(&result, "Revisions", None, None);
    let header = common::row_header_strings(&ws);
    let col = |name: &str| common::header_index(&header, name);
    assert_eq!(common::cell_f64(&ws, 1, col("Revised From")), Some(440.0));
    assert_eq!(common::cell_f64(&ws, 1, col("Revised To")), Some(900.0));
    assert_eq!(
        common::cell_string(&ws, 1, col("Timestamp")).as_deref(),
        Some("2026-09-03 10:14 UTC")
    );
    assert!(common::cell_string(&ws, 1, col("Note")).is_none());
    assert_eq!(common::cell_f64(&ws, 2, col("Revised From")), Some(900.0));
    assert_eq!(common::cell_f64(&ws, 2, col("Revised To")), Some(940.0));
    assert_eq!(
        common::cell_string(&ws, 2, col("Timestamp")).as_deref(),
        Some("2026-09-03 10:22 UTC")
    );
    assert_eq!(
        common::cell_string(&ws, 2, col("Note")).as_deref(),
        Some("fixed typo")
    );
}

#[test]
fn revisions_sheet_disambiguates_matches_and_orders_by_document_then_match() {
    let mut a = match_record("100.00", Some(90.0));
    a.display_name = "doc_a.pdf".into();
    record_revision(
        &mut a.value_revisions,
        dec("150.00"),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let mut b = match_record("200.00", Some(90.0));
    b.display_name = "doc_b.pdf".into();
    record_revision(
        &mut b.value_revisions,
        dec("250.00"),
        None,
        Some(at(2026, 9, 3, 10, 14)),
    );

    let mut doc_a = DocumentResult::new("doc_a.pdf", Status::Ok);
    doc_a.matches = vec![a];
    doc_a.subtotal = dec("100.00");
    let mut doc_b = DocumentResult::new("doc_b.pdf", Status::Ok);
    doc_b.matches = vec![b];
    doc_b.subtotal = dec("200.00");
    let result = PipelineResult::from_documents(vec![doc_a, doc_b]);
    let (_dir, ws) = sheet(&result, "Revisions", None, None);
    let header = common::row_header_strings(&ws);
    let text_col = common::header_index(&header, "Matched Text");
    let matched: Vec<String> = (1..ws.height())
        .filter_map(|r| common::cell_string(&ws, r, text_col))
        .collect();
    assert_eq!(matched, vec!["$100.00", "$200.00"]);
    let source_col = common::header_index(&header, "Source File");
    let sources: Vec<String> = (1..ws.height())
        .filter_map(|r| common::cell_string(&ws, r, source_col))
        .collect();
    assert_eq!(sources, vec!["doc_a.pdf", "doc_b.pdf"]);
}

#[test]
fn review_label_reads_checked_when_reverted() {
    let mut m = match_record("440.00", Some(84.0));
    record_revision(
        &mut m.value_revisions,
        dec("900.00"),
        None,
        Some(at(2026, 9, 3, 10, 14)),
    );
    record_revision(
        &mut m.value_revisions,
        dec("440.00"),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    assert_eq!(review_label(&m), Some("checked"));
    assert_eq!(REVIEW_FLAG, "REVIEW");
}

// ---- categorization report ----

#[test]
fn details_reports_a_confirmed_category() {
    let mut m = match_record("100.00", None);
    record_revision(
        &mut m.category_revisions,
        Some("Materials".into()),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let (_dir, ws) = sheet(&result_from(vec![m]), "Details", None, None);
    let header = common::row_header_strings(&ws);
    let cat_col = common::header_index(&header, "Category");
    let rev_col = common::header_index(&header, "Category Review");
    assert_eq!(
        common::cell_string(&ws, 1, cat_col).as_deref(),
        Some("Materials")
    );
    assert!(common::cell_string(&ws, 1, rev_col).is_none());
}

#[test]
fn details_reports_a_suggested_unconfirmed_category() {
    let rules = default_category_rules();
    let mut m = match_record("100.00", None);
    m.line_text = "materials delivered".into();
    let (_dir, ws) = sheet(&result_from(vec![m]), "Details", Some(&rules), None);
    let header = common::row_header_strings(&ws);
    let cat_col = common::header_index(&header, "Category");
    let rev_col = common::header_index(&header, "Category Review");
    assert_eq!(
        common::cell_string(&ws, 1, cat_col).as_deref(),
        Some("Materials (suggested, unconfirmed)")
    );
    assert_eq!(
        common::cell_string(&ws, 1, rev_col).as_deref(),
        Some("REVIEW")
    );
}

#[test]
fn details_reports_confirmed_none_category_as_uncategorized() {
    let mut m = match_record("100.00", None);
    record_revision::<Option<String>>(
        &mut m.category_revisions,
        None,
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let (_dir, ws) = sheet(&result_from(vec![m]), "Details", None, None);
    let header = common::row_header_strings(&ws);
    let cat_col = common::header_index(&header, "Category");
    assert_eq!(
        common::cell_string(&ws, 1, cat_col).as_deref(),
        Some("Uncategorized")
    );
}

#[test]
fn summary_reports_amounts_not_yet_categorized_in_count_column() {
    let mut categorized = match_record("100.00", None);
    record_revision(
        &mut categorized.category_revisions,
        Some("Materials".into()),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let uncategorized = match_record("50.00", None);
    let (_dir, ws) = sheet(
        &result_from(vec![categorized, uncategorized]),
        "Summary",
        None,
        None,
    );
    let r = label_row(&ws, "Amounts not yet categorized");
    assert_eq!(common::cell_f64(&ws, r, 2), Some(1.0));
    assert!(common::cell_value(&ws, r, 3).is_none());
}

#[test]
fn revisions_sheet_gets_category_dimension_row_and_ordering() {
    let mut m = match_record("100.00", None);
    record_revision(
        &mut m.value_revisions,
        dec("150.00"),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    record_revision(
        &mut m.category_revisions,
        Some("Materials".into()),
        Some("from invoice"),
        Some(at(2026, 9, 3, 10, 14)),
    );
    let (_dir, ws) = sheet(&result_from(vec![m]), "Revisions", None, None);
    let header = common::row_header_strings(&ws);
    let dim = common::header_index(&header, "Dimension");
    let from = common::header_index(&header, "Revised From");
    let to = common::header_index(&header, "Revised To");
    let note = common::header_index(&header, "Note");
    assert_eq!(common::cell_string(&ws, 1, dim).as_deref(), Some("Value"));
    assert_eq!(
        common::cell_string(&ws, 2, dim).as_deref(),
        Some("Category")
    );
    assert_eq!(
        common::cell_string(&ws, 2, from).as_deref(),
        Some("Uncategorized")
    );
    assert_eq!(
        common::cell_string(&ws, 2, to).as_deref(),
        Some("Materials")
    );
    assert_eq!(
        common::cell_string(&ws, 2, note).as_deref(),
        Some("from invoice")
    );
}

#[test]
fn second_category_confirmation_shows_chain() {
    let mut m = match_record("100.00", None);
    record_revision(
        &mut m.category_revisions,
        Some("Materials".into()),
        None,
        Some(at(2026, 9, 3, 10, 14)),
    );
    record_revision(
        &mut m.category_revisions,
        Some("Labor".into()),
        Some("fixed"),
        Some(at(2026, 9, 3, 10, 22)),
    );
    let (_dir, ws) = sheet(&result_from(vec![m]), "Revisions", None, None);
    let header = common::row_header_strings(&ws);
    let from = common::header_index(&header, "Revised From");
    let to = common::header_index(&header, "Revised To");
    assert_eq!(
        common::cell_string(&ws, 1, from).as_deref(),
        Some("Uncategorized")
    );
    assert_eq!(
        common::cell_string(&ws, 1, to).as_deref(),
        Some("Materials")
    );
    assert_eq!(
        common::cell_string(&ws, 2, from).as_deref(),
        Some("Materials")
    );
    assert_eq!(common::cell_string(&ws, 2, to).as_deref(), Some("Labor"));
}

#[test]
fn categories_sheet_lists_confirmed_and_unconfirmed_rows() {
    let rules = default_category_rules();
    let mut confirmed = match_record("100.00", None);
    record_revision(
        &mut confirmed.category_revisions,
        Some("Materials".into()),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let mut unconfirmed = match_record("50.00", None);
    unconfirmed.line_text = "labor charges".into();
    let result = result_from(vec![confirmed, unconfirmed]);
    let (_dir, ws) = sheet(&result, "Categories", Some(&rules), None);
    assert_eq!(
        common::row_header_strings(&ws),
        vec!["Category", "Status", "Amount", "Match Count"]
    );
    let rows: Vec<(String, String, f64, f64)> = (1..ws.height())
        .map(|r| {
            (
                common::cell_string(&ws, r, 0).unwrap(),
                common::cell_string(&ws, r, 1).unwrap(),
                common::cell_f64(&ws, r, 2).unwrap(),
                common::cell_f64(&ws, r, 3).unwrap(),
            )
        })
        .collect();
    assert!(rows.contains(&("Materials".into(), "Confirmed".into(), 100.0, 1.0)));
    assert!(rows.contains(&("Labor".into(), "Unconfirmed".into(), 50.0, 1.0)));
}

#[test]
fn categories_sheet_uncategorized_rules() {
    let mut m = match_record("100.00", None);
    record_revision(
        &mut m.category_revisions,
        Some("Materials".into()),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let (_dir, ws) = sheet(&result_from(vec![m]), "Categories", None, None);
    assert!(!has_label(&ws, "Uncategorized"));

    // With no rules passed, an unreviewed match has no signal.
    let (_dir2, ws2) = sheet(
        &result_from(vec![match_record("100.00", None)]),
        "Categories",
        None,
        None,
    );
    let cat_rows = |range: &calamine::Range<calamine::Data>| -> Vec<(String, String, f64, f64)> {
        (1..range.height())
            .map(|r| {
                (
                    common::cell_string(range, r, 0).unwrap_or_default(),
                    common::cell_string(range, r, 1).unwrap_or_default(),
                    common::cell_f64(range, r, 2).unwrap_or(f64::NAN),
                    common::cell_f64(range, r, 3).unwrap_or(f64::NAN),
                )
            })
            .collect()
    };
    let rows = cat_rows(&ws2);
    assert!(
        rows.iter()
            .any(|(c, _, a, n)| c == "Uncategorized" && *a == 100.0 && *n == 1.0)
    );

    // Confirmed None plus a real category -> both handled.
    let mut none_cat = match_record("100.00", None);
    record_revision::<Option<String>>(
        &mut none_cat.category_revisions,
        None,
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let mut real = match_record("50.00", None);
    record_revision(
        &mut real.category_revisions,
        Some("Materials".into()),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let (_dir3, ws3) = sheet(&result_from(vec![none_cat, real]), "Categories", None, None);
    let rows3 = cat_rows(&ws3);
    assert!(
        rows3
            .iter()
            .any(|(c, _, a, n)| c == "Uncategorized" && *a == 100.0 && *n == 1.0)
    );
    assert!(
        rows3
            .iter()
            .any(|(c, _, a, n)| c == "Materials" && *a == 50.0 && *n == 1.0)
    );
}

#[test]
fn categories_sheet_header_only_with_zero_matches() {
    let (_dir, ws) = sheet(&result_from(vec![]), "Categories", None, None);
    assert_eq!(ws.height(), 1);
}

// ---- spend date report ----

fn match_with_offset(value: &str, doc_offset: usize) -> MatchRecord {
    let mut m = match_record(value, None);
    m.doc_offset = doc_offset;
    m
}

fn result_with_full_text(matches: Vec<MatchRecord>, full_text: &str) -> PipelineResult {
    let subtotal = matches.iter().fold(Decimal::ZERO, |acc, m| acc + m.value);
    let mut doc = DocumentResult::new("scan.pdf", Status::Ok);
    doc.matches = matches;
    doc.subtotal = subtotal;
    doc.full_text = full_text.to_string();
    PipelineResult::from_documents(vec![doc])
}

#[test]
fn details_reports_date_states() {
    let m = match_with_offset("100.00", 0);
    let (_dir, ws) = sheet(&result_from(vec![m]), "Details", None, None);
    let header = common::row_header_strings(&ws);
    let col = common::header_index(&header, "Spend Date");
    let rev = common::header_index(&header, "Spend Date Review");
    assert_eq!(common::cell_string(&ws, 1, col).as_deref(), Some("Undated"));
    assert_eq!(common::cell_string(&ws, 1, rev).as_deref(), Some("REVIEW"));

    let mut confirmed = match_with_offset("100.00", 0);
    record_revision(
        &mut confirmed.spend_date_revisions,
        Some(date(2026, 6, 14)),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let (_dir2, ws2) = sheet(&result_from(vec![confirmed]), "Details", None, None);
    assert_eq!(
        common::cell_string(&ws2, 1, col).as_deref(),
        Some("2026-06-14")
    );
    assert!(common::cell_string(&ws2, 1, rev).is_none());

    let mut declined = match_with_offset("100.00", 0);
    record_revision::<Option<NaiveDate>>(
        &mut declined.spend_date_revisions,
        None,
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let (_dir3, ws3) = sheet(&result_from(vec![declined]), "Details", None, None);
    assert_eq!(
        common::cell_string(&ws3, 1, col).as_deref(),
        Some("No Date (confirmed)")
    );
    assert!(common::cell_string(&ws3, 1, rev).is_none());

    let full_text = "Dated 06/14/2026, amount $100.00.";
    let m = match_with_offset("100.00", full_text.find("$100.00").unwrap());
    let rules = default_date_rules();
    let (_dir4, ws4) = sheet(
        &result_with_full_text(vec![m], full_text),
        "Details",
        None,
        Some(&rules),
    );
    assert_eq!(
        common::cell_string(&ws4, 1, col).as_deref(),
        Some("2026-06-14 (suggested, unconfirmed)")
    );
    assert_eq!(common::cell_string(&ws4, 1, rev).as_deref(), Some("REVIEW"));
}

#[test]
fn summary_reports_dates_not_yet_reviewed_in_count_column() {
    let mut reviewed = match_record("100.00", None);
    record_revision(
        &mut reviewed.spend_date_revisions,
        Some(date(2026, 6, 14)),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let unreviewed = match_record("100.00", None);
    let (_dir, ws) = sheet(
        &result_from(vec![reviewed, unreviewed]),
        "Summary",
        None,
        None,
    );
    let r = label_row(&ws, "Dates Not Yet Reviewed");
    assert_eq!(common::cell_f64(&ws, r, 2), Some(1.0));
    assert!(common::cell_value(&ws, r, 3).is_none());
}

#[test]
fn revisions_sheet_gets_spend_date_dimension_and_chain() {
    let mut m = match_record("100.00", None);
    record_revision(
        &mut m.spend_date_revisions,
        Some(date(2026, 6, 14)),
        Some("from invoice"),
        Some(at(2026, 9, 3, 10, 22)),
    );
    let (_dir, ws) = sheet(&result_from(vec![m]), "Revisions", None, None);
    let header = common::row_header_strings(&ws);
    let dim = common::header_index(&header, "Dimension");
    let from = common::header_index(&header, "Revised From");
    let to = common::header_index(&header, "Revised To");
    let note = common::header_index(&header, "Note");
    assert_eq!(
        common::cell_string(&ws, 1, dim).as_deref(),
        Some("Spend Date")
    );
    assert_eq!(
        common::cell_string(&ws, 1, from).as_deref(),
        Some("Undated")
    );
    assert_eq!(
        common::cell_string(&ws, 1, to).as_deref(),
        Some("2026-06-14")
    );
    assert_eq!(
        common::cell_string(&ws, 1, note).as_deref(),
        Some("from invoice")
    );

    let mut m2 = match_record("100.00", None);
    record_revision(
        &mut m2.spend_date_revisions,
        Some(date(2026, 6, 1)),
        None,
        Some(at(2026, 9, 3, 10, 14)),
    );
    record_revision(
        &mut m2.spend_date_revisions,
        Some(date(2026, 6, 14)),
        Some("fixed"),
        Some(at(2026, 9, 3, 10, 22)),
    );
    let (_dir2, ws2) = sheet(&result_from(vec![m2]), "Revisions", None, None);
    assert_eq!(
        common::cell_string(&ws2, 1, from).as_deref(),
        Some("Undated")
    );
    assert_eq!(
        common::cell_string(&ws2, 1, to).as_deref(),
        Some("2026-06-01")
    );
    assert_eq!(
        common::cell_string(&ws2, 2, from).as_deref(),
        Some("2026-06-01")
    );
    assert_eq!(
        common::cell_string(&ws2, 2, to).as_deref(),
        Some("2026-06-14")
    );
}

#[test]
fn spend_by_month_sums_sorts_and_buckets() {
    let mut a = match_record("100.00", None);
    record_revision(
        &mut a.spend_date_revisions,
        Some(date(2026, 6, 14)),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let mut b = match_record("50.00", None);
    record_revision(
        &mut b.spend_date_revisions,
        Some(date(2026, 6, 20)),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let mut c = match_record("75.00", None);
    record_revision(
        &mut c.spend_date_revisions,
        Some(date(2026, 7, 1)),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let (_dir, ws) = sheet(&result_from(vec![a, b, c]), "Spend By Month", None, None);
    let rows = row_pair(&ws);
    assert!(
        rows.iter()
            .any(|(m, v, n)| m == "2026-06" && *v == 150.0 && *n == 2.0)
    );
    assert!(
        rows.iter()
            .any(|(m, v, n)| m == "2026-07" && *v == 75.0 && *n == 1.0)
    );
}

#[test]
fn spend_by_month_sorts_chronologically() {
    let mut later = match_record("10.00", None);
    record_revision(
        &mut later.spend_date_revisions,
        Some(date(2026, 8, 1)),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let mut earlier = match_record("20.00", None);
    record_revision(
        &mut earlier.spend_date_revisions,
        Some(date(2026, 1, 1)),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let (_dir, ws) = sheet(
        &result_from(vec![later, earlier]),
        "Spend By Month",
        None,
        None,
    );
    let months: Vec<String> = (1..=2)
        .map(|r| common::cell_string(&ws, r, 0).unwrap())
        .collect();
    assert_eq!(months, vec!["2026-01", "2026-08"]);
}

#[test]
fn spend_by_month_distinguishes_declined_unreviewed_and_unconfirmed() {
    let mut declined = match_record("10.00", None);
    record_revision::<Option<NaiveDate>>(
        &mut declined.spend_date_revisions,
        None,
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let untouched = match_record("20.00", None);
    let (_dir, ws) = sheet(
        &result_from(vec![declined, untouched]),
        "Spend By Month",
        None,
        None,
    );
    let rows = row_pair(&ws);
    assert!(
        rows.iter()
            .any(|(m, v, n)| m == "No Date (confirmed)" && *v == 10.0 && *n == 1.0)
    );
    assert!(
        rows.iter()
            .any(|(m, v, n)| m == "Not Yet Reviewed" && *v == 20.0 && *n == 1.0)
    );

    let full_text = "Dated 06/14/2026, amount $100.00.";
    let m = match_with_offset("100.00", full_text.find("$100.00").unwrap());
    let rules = default_date_rules();
    let (_dir2, ws2) = sheet(
        &result_with_full_text(vec![m], full_text),
        "Spend By Month",
        None,
        Some(&rules),
    );
    let rows2 = row_pair(&ws2);
    assert!(!rows2.iter().any(|(m, _, _)| m == "2026-06"));
    assert!(
        rows2
            .iter()
            .any(|(m, v, n)| m == "Not Yet Reviewed" && *v == 100.0 && *n == 1.0)
    );
}

#[test]
fn spend_by_month_buckets_sum_to_effective_grand_total() {
    let mut dated = match_record("100.00", None);
    record_revision(
        &mut dated.spend_date_revisions,
        Some(date(2026, 6, 14)),
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let mut declined = match_record("10.00", None);
    record_revision::<Option<NaiveDate>>(
        &mut declined.spend_date_revisions,
        None,
        None,
        Some(at(2026, 9, 3, 10, 22)),
    );
    let untouched = match_record("20.00", None);
    let result = result_from(vec![dated, declined, untouched]);
    let (_dir, ws) = sheet(&result, "Spend By Month", None, None);
    let total: f64 = (1..ws.height())
        .filter_map(|r| common::cell_f64(&ws, r, 1))
        .sum();
    assert!((total - 130.0).abs() < 1e-9);
}

#[test]
fn spend_by_month_header_only_when_no_matches() {
    let (_dir, ws) = sheet(&result_from(vec![]), "Spend By Month", None, None);
    assert_eq!(ws.height(), 1);
    let _ = Path::new(".");
}
