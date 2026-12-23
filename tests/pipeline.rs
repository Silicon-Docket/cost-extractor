mod common;

use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use cost_extractor::extractors::base::{ExtractionResult, Provenance, Status, TextSegment};
use cost_extractor::ingestion::DiscoveredFile;
use cost_extractor::money_parser::{build_custom_rule, default_rules};
use cost_extractor::pipeline::{
    DocumentResult, MatchRecord, PipelineResult, process_extraction, run_pipeline,
};
use rust_decimal::Decimal;
use std::str::FromStr;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn matches_of(result: &PipelineResult) -> Vec<&MatchRecord> {
    result
        .documents
        .iter()
        .flat_map(|doc| doc.matches.iter())
        .collect()
}

// ---- pipeline ----

#[test]
fn run_pipeline_computes_subtotal_for_single_docx() {
    let dir = common::temp_dir();
    let docx = common::simple_docx(dir.path());
    let result = run_pipeline(&[docx], &default_rules(), true, None, None);
    assert_eq!(result.documents.len(), 1);
    let doc = &result.documents[0];
    assert_eq!(doc.status, Status::Ok);
    assert_eq!(doc.subtotal, dec("1734.56"));
    assert_eq!(result.grand_total, dec("1734.56"));
}

#[test]
fn run_pipeline_sums_grand_total_across_multiple_files() {
    let dir = common::temp_dir();
    let docx = common::simple_docx(dir.path());
    let pdf = common::text_pdf(dir.path());
    let result = run_pipeline(&[docx, pdf], &default_rules(), true, None, None);
    assert_eq!(result.documents.len(), 2);
    assert_eq!(result.grand_total, dec("1734.56") + dec("1234.56"));
}

#[test]
fn run_pipeline_records_error_and_continues_batch() {
    let dir = common::temp_dir();
    let corrupt = common::corrupt_docx(dir.path());
    let docx = common::simple_docx(dir.path());
    let result = run_pipeline(&[corrupt, docx], &default_rules(), true, None, None);
    assert!(result.documents.iter().any(|d| d.status == Status::Error));
    assert!(result.documents.iter().any(|d| d.status == Status::Ok));
    let error_doc = result
        .documents
        .iter()
        .find(|d| d.status == Status::Error)
        .unwrap();
    assert_eq!(error_doc.subtotal, Decimal::ZERO);
    assert!(error_doc.message.is_some());
    assert_eq!(result.grand_total, dec("1734.56"));
}

#[test]
fn run_pipeline_surfaces_skipped_entries_from_zip() {
    let dir = common::temp_dir();
    let zip_path = dir.path().join("mixed.zip");
    common::make_zip(&zip_path, &[("notes.txt", b"hello")]);
    let result = run_pipeline(&[zip_path], &default_rules(), true, None, None);
    assert_eq!(result.documents.len(), 1);
    assert_eq!(result.documents[0].status, Status::Skipped);
}

#[test]
fn run_pipeline_respects_disabled_rules() {
    let dir = common::temp_dir();
    let docx = common::simple_docx(dir.path());
    let rules: Vec<_> = default_rules()
        .into_iter()
        .filter(|r| r.id != "standard")
        .collect();
    let result = run_pipeline(&[docx], &rules, true, None, None);
    assert_eq!(result.grand_total, Decimal::ZERO);
}

#[test]
fn run_pipeline_match_records_carry_source_and_location() {
    let dir = common::temp_dir();
    let docx = common::simple_docx(dir.path());
    let result = run_pipeline(&[docx], &default_rules(), true, None, None);
    let doc = &result.documents[0];
    assert!(doc.matches.iter().all(|m| m.display_name == "simple.docx"));
    assert!(
        doc.matches
            .iter()
            .any(|m| m.location.to_lowercase().contains("paragraph"))
    );
    assert!(
        doc.matches
            .iter()
            .any(|m| m.location.to_lowercase().contains("table"))
    );
}

#[test]
fn run_pipeline_stops_early_when_cancelled() {
    let dir = common::temp_dir();
    let docx = common::simple_docx(dir.path());
    let pdf = common::text_pdf(dir.path());
    let cancel = Arc::new(AtomicBool::new(true));
    let result = run_pipeline(
        &[docx, pdf],
        &default_rules(),
        true,
        None,
        Some(cancel.as_ref()),
    );
    assert!(result.documents.is_empty());
}

#[test]
fn run_pipeline_invokes_progress_callback_per_file() {
    let dir = common::temp_dir();
    let docx = common::simple_docx(dir.path());
    let pdf = common::text_pdf(dir.path());
    let seen = std::cell::RefCell::new(Vec::new());
    let cb = |name: &str| seen.borrow_mut().push(name.to_string());
    let _ = run_pipeline(&[docx, pdf], &default_rules(), true, Some(&cb), None);
    let mut names = seen.into_inner();
    names.sort();
    assert_eq!(names, vec!["simple.docx", "text.pdf"]);
}

#[test]
fn parallel_file_processing_preserves_input_order() {
    let dir = common::temp_dir();
    let a = common::docx_with_text(dir.path(), "a.docx", "Alpha: $1.00");
    let b = common::docx_with_text(dir.path(), "b.docx", "Beta: $2.00");
    let c = common::docx_with_text(dir.path(), "c.docx", "Gamma: $3.00");
    let result = run_pipeline(&[c, a, b], &default_rules(), true, None, None);
    let names: Vec<&str> = result
        .documents
        .iter()
        .map(|d| d.display_name.as_str())
        .collect();
    assert_eq!(names, vec!["c.docx", "a.docx", "b.docx"]);
    assert_eq!(result.grand_total, dec("6.00"));
}

#[test]
fn run_pipeline_cancel_flag_set_mid_run_stops_after_current_file() {
    let dir = common::temp_dir();
    let docx = common::simple_docx(dir.path());
    let pdf = common::text_pdf(dir.path());
    let cancel = AtomicBool::new(false);
    let seen = std::cell::RefCell::new(Vec::new());
    let flag_ref = &cancel;
    let cb = |name: &str| {
        seen.borrow_mut().push(name.to_string());
        flag_ref.store(true, Ordering::Relaxed);
    };
    let result = run_pipeline(
        &[docx, pdf],
        &default_rules(),
        true,
        Some(&cb),
        Some(&cancel),
    );
    assert_eq!(result.documents.len(), 1);
}

// ---- end to end ----

#[test]
fn full_pipeline_over_mixed_fixtures_default_rules() {
    let dir = common::temp_dir();
    let docx = common::simple_docx(dir.path());
    let pdf = common::text_pdf(dir.path());
    let corrupt = common::corrupt_docx(dir.path());
    let protected_pdf = common::password_protected_pdf(dir.path());

    let zip_path = dir.path().join("bundle.zip");
    let docx_bytes = fs::read(&docx).unwrap();
    common::make_zip(
        &zip_path,
        &[
            ("zipped_invoice.docx", &docx_bytes),
            ("notes.txt", b"irrelevant"),
        ],
    );

    let inputs = vec![docx, pdf, corrupt, protected_pdf, zip_path];
    let result = run_pipeline(&inputs, &default_rules(), true, None, None);

    let expected_total = dec("1734.56") + dec("1234.56") + dec("1734.56");
    assert_eq!(result.grand_total, expected_total);

    let (_report_dir, out_path) = common::workbook_to_path(&result, None, None);
    let summary = common::sheet_range(&out_path, "Summary");
    let grand_total = (1..summary.height())
        .filter(|&r| common::cell_string(&summary, r, 0).as_deref() == Some("Grand Total"))
        .map(|r| common::cell_f64(&summary, r, 3).unwrap())
        .next()
        .unwrap();
    assert!((grand_total - 4703.68).abs() < 1e-9);
}

#[test]
fn full_pipeline_with_a_custom_rule_enabled() {
    let dir = common::temp_dir();
    let docx = common::docx_with_text(dir.path(), "euro_invoice.docx", "Cost: 45.00 EUR total");
    let mut rules = default_rules();
    rules.push(build_custom_rule(r"(?P<amount>\d+(?:\.\d{2})?)\s?EUR", Some("Euro"), 0).unwrap());
    let result = run_pipeline(&[docx], &rules, true, None, None);
    assert_eq!(result.grand_total, dec("45.00"));
    assert_eq!(result.documents[0].matches[0].rule_id, "custom_0");
}

// ---- crop capture ----

#[test]
fn an_ocr_match_keeps_a_crop_of_where_it_was_read() {
    if common::skip_if_no_tesseract() {
        return;
    }
    let dir = common::temp_dir();
    let scan = common::scan_image(dir.path());
    let result = run_pipeline(&[scan], &default_rules(), true, None, None);
    let matches = matches_of(&result);
    assert!(!matches.is_empty());
    assert!(matches[0].crop_png.is_some());
    let crop = image::load_from_memory(matches[0].crop_png.as_ref().unwrap()).unwrap();
    assert!(crop.width() > 0 && crop.height() > 0);
}

#[test]
fn the_crop_is_the_region_the_amount_was_read_from() {
    if common::skip_if_no_tesseract() {
        return;
    }
    let dir = common::temp_dir();
    let scan = common::scan_image(dir.path());
    let result = run_pipeline(
        std::slice::from_ref(&scan),
        &default_rules(),
        true,
        None,
        None,
    );
    let m = matches_of(&result)[0];
    let crop = image::load_from_memory(m.crop_png.as_ref().unwrap()).unwrap();
    let full = image::open(&scan).unwrap();
    assert!(crop.width() < full.width());
    assert!(crop.width() >= m.bbox.unwrap().width as u32);
}

#[test]
fn a_text_layer_match_keeps_no_crop() {
    let dir = common::temp_dir();
    let docx = common::simple_docx(dir.path());
    let result = run_pipeline(&[docx], &default_rules(), true, None, None);
    assert!(matches_of(&result).iter().all(|m| m.crop_png.is_none()));
}

#[test]
fn amounts_inside_a_zip_still_keep_their_crop() {
    if common::skip_if_no_tesseract() {
        return;
    }
    let dir = common::temp_dir();
    let scan = common::scan_image(dir.path());
    let scan_bytes = fs::read(&scan).unwrap();
    let zip_path = dir.path().join("scans.zip");
    common::make_zip(&zip_path, &[("receipt.png", &scan_bytes)]);
    let result = run_pipeline(&[zip_path], &default_rules(), true, None, None);
    let matches = matches_of(&result);
    assert!(!matches.is_empty());
    assert!(matches.iter().all(|m| m.crop_png.is_some()));
}

// ---- evidence / corrections / summaries pure logic ----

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

#[test]
fn a_text_layer_match_has_no_confidence_and_needs_no_review() {
    let m = match_record("100.00", None);
    assert_eq!(m.provenance, Provenance::Text);
    assert!(m.confidence.is_none());
    assert!(m.bbox.is_none());
    assert!(!m.value_needs_review());
}

#[test]
fn low_confidence_amounts_are_totalled_apart_from_the_rest() {
    let result = result_from(vec![
        match_record("100.00", None),
        match_record("200.00", Some(95.0)),
        match_record("40.00", Some(31.0)),
    ]);
    assert_eq!(result.review_total(), dec("40.00"));
    assert_eq!(result.confident_total(), dec("300.00"));
    assert_eq!(result.grand_total, dec("340.00"));
    assert_eq!(result.effective_grand_total(), dec("340.00"));
}

#[test]
fn a_document_flags_itself_when_any_match_needs_review() {
    let doc = DocumentResult {
        display_name: "scan.pdf".into(),
        status: Status::Ok,
        message: None,
        matches: vec![
            match_record("200.00", Some(95.0)),
            match_record("40.00", Some(31.0)),
        ],
        subtotal: dec("240.00"),
        full_text: String::new(),
    };
    assert!(doc.needs_review());
    let trusted = DocumentResult {
        matches: vec![
            match_record("200.00", Some(95.0)),
            match_record("100.00", None),
        ],
        ..doc
    };
    assert!(!trusted.needs_review());
}

#[test]
fn a_match_exactly_at_the_threshold_is_trusted() {
    let m = match_record(
        "10.00",
        Some(cost_extractor::pipeline::LOW_CONFIDENCE_THRESHOLD),
    );
    assert!(!m.value_needs_review());
}

// ---- corrections ----

#[test]
fn a_correction_replaces_the_read_value_and_moves_totals() {
    let m = match_record("440.00", Some(84.0));
    let key_doc_match = m.clone();
    let result = result_from(vec![m]);
    assert_eq!(result.documents[0].effective_subtotal(), dec("440.00"));
    let mut result = result;
    let mut m = key_doc_match;
    cost_extractor::revisions::record_revision(&mut m.value_revisions, dec("940.00"), None, None);
    result.documents[0].matches = vec![m.clone()];
    assert_eq!(m.effective_value(), dec("940.00"));
    assert_eq!(m.value, dec("440.00"));
    assert_eq!(result.documents[0].effective_subtotal(), dec("940.00"));
    assert_eq!(result.grand_total, dec("440.00"));
    assert_eq!(result.effective_grand_total(), dec("940.00"));
}

#[test]
fn a_reviewed_match_no_longer_needs_review_and_totals_balance() {
    let mut m = match_record("40.00", Some(31.0));
    assert!(m.value_needs_review());
    cost_extractor::revisions::record_revision(&mut m.value_revisions, dec("940.00"), None, None);
    assert!(!m.value_needs_review());
    let result = result_from(vec![m]);
    assert_eq!(result.review_total(), Decimal::ZERO);
    assert_eq!(result.confident_total(), dec("940.00"));
    assert_eq!(
        result.confident_total() + result.review_total(),
        result.effective_grand_total()
    );
}

#[test]
fn confirming_a_reading_without_changing_it_clears_review() {
    let mut m = match_record("40.00", Some(31.0));
    let original = m.value;
    cost_extractor::revisions::record_revision(&mut m.value_revisions, original, None, None);
    assert!(!m.value_needs_review());
    assert_eq!(m.effective_value(), dec("40.00"));
}

#[test]
fn a_correction_of_zero_is_honoured() {
    let mut m = match_record("5340.00", Some(84.0));
    cost_extractor::revisions::record_revision(&mut m.value_revisions, Decimal::ZERO, None, None);
    assert_eq!(m.effective_value(), Decimal::ZERO);
    assert!(!m.value_needs_review());
}

// ---- categorization / spend dates counts ----

#[test]
fn uncategorized_count_counts_unreviewed_matches_only() {
    let m = match_record("100.00", None);
    assert_eq!(result_from(vec![m.clone()]).uncategorized_count(), 1);
    let mut reviewed = m.clone();
    cost_extractor::revisions::record_revision(
        &mut reviewed.category_revisions,
        Some("Materials".into()),
        None,
        None,
    );
    assert_eq!(result_from(vec![reviewed]).uncategorized_count(), 0);
}

#[test]
fn unreviewed_date_count_distinguishes_confirmed_no_date() {
    let m = match_record("100.00", None);
    assert_eq!(result_from(vec![m.clone()]).unreviewed_date_count(), 1);
    let mut reviewed = m.clone();
    cost_extractor::revisions::record_revision(
        &mut reviewed.spend_date_revisions,
        Some(chrono::NaiveDate::from_ymd_opt(2026, 6, 14).unwrap()),
        None,
        None,
    );
    assert_eq!(result_from(vec![reviewed]).unreviewed_date_count(), 0);
    let mut declined = m;
    cost_extractor::revisions::record_revision::<Option<chrono::NaiveDate>>(
        &mut declined.spend_date_revisions,
        None,
        Some("confirmed no associated date"),
        None,
    );
    assert!(declined.spend_date_reviewed());
    assert!(declined.effective_spend_date().is_none());
    assert_eq!(result_from(vec![declined]).unreviewed_date_count(), 0);
}

#[test]
fn process_extraction_captures_line_text_and_doc_offsets() {
    let segment_text = "Materials: $100.00\nLabor: $200.00\nTravel: $50.00";
    let extraction = ExtractionResult {
        status: Status::Ok,
        segments: vec![TextSegment::new(segment_text, "page 1")],
        error_message: None,
    };
    let discovered =
        DiscoveredFile::pending("fake.docx", std::path::PathBuf::from("x.docx"), ".docx");
    let doc = process_extraction(&discovered, &default_rules(), extraction);
    let by_value: std::collections::HashMap<&str, &str> = doc
        .matches
        .iter()
        .map(|m| (m.raw_text.as_str(), m.line_text.as_str()))
        .collect();
    assert_eq!(by_value["$100.00"], "Materials: $100.00");
    assert_eq!(by_value["$200.00"], "Labor: $200.00");
    assert_eq!(by_value["$50.00"], "Travel: $50.00");
}

#[test]
fn process_extraction_computes_doc_offset_and_full_text() {
    let s1 = "No amounts here.";
    let s2 = "Amount: $100.00 due.";
    let s3 = "Nothing else.";
    let extraction = ExtractionResult {
        status: Status::Ok,
        segments: vec![
            TextSegment::new(s1, "page 1"),
            TextSegment::new(s2, "page 2"),
            TextSegment::new(s3, "page 3"),
        ],
        error_message: None,
    };
    let discovered =
        DiscoveredFile::pending("fake.docx", std::path::PathBuf::from("x.docx"), ".docx");
    let doc = process_extraction(&discovered, &default_rules(), extraction);
    assert_eq!(doc.full_text, format!("{s1}\n\n{s2}\n\n{s3}"));
    assert_eq!(doc.matches.len(), 1);
    let expected = s1.len() + 2 + s2.find("$100.00").unwrap();
    assert_eq!(doc.matches[0].doc_offset, expected);
}

#[test]
fn process_extraction_single_segment_full_text() {
    let segment = "Just one segment, $50.00 total.";
    let extraction = ExtractionResult {
        status: Status::Ok,
        segments: vec![TextSegment::new(segment, "page 1")],
        error_message: None,
    };
    let discovered =
        DiscoveredFile::pending("fake.docx", std::path::PathBuf::from("x.docx"), ".docx");
    let doc = process_extraction(&discovered, &default_rules(), extraction);
    assert_eq!(doc.full_text, segment);
    assert_eq!(
        doc.matches[0].doc_offset,
        doc.full_text.find("$50.00").unwrap()
    );
}
