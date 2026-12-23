mod common;

use cost_extractor::extractors::base::{Provenance, Status, evidence_for_span};
use cost_extractor::extractors::docx_extractor;
use cost_extractor::extractors::image_extractor;
use cost_extractor::extractors::pdf_extractor;
use cost_extractor::ingestion::{IMAGE_SUFFIXES, SUPPORTED_SUFFIXES};
use cost_extractor::money_parser::{default_rules, find_money_matches};
use rust_decimal::Decimal;
use std::str::FromStr;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

// ---- docx ----

#[test]
fn docx_extract_returns_ok_for_valid_docx() {
    let dir = common::temp_dir();
    let path = common::simple_docx(dir.path());
    let result = docx_extractor::extract(&path);
    assert_eq!(result.status, Status::Ok);
}

#[test]
fn docx_extract_captures_paragraph_and_table_text() {
    let dir = common::temp_dir();
    let path = common::simple_docx(dir.path());
    let result = docx_extractor::extract(&path);
    let texts: Vec<&str> = result.segments.iter().map(|s| s.text.as_str()).collect();
    assert!(texts.iter().any(|t| t.contains("$1,234.56")));
    assert!(texts.iter().any(|t| t.contains("$500")));
    let money = result
        .segments
        .iter()
        .find(|s| s.text.contains("$1,234.56"))
        .unwrap();
    assert!(money.location.to_lowercase().contains("paragraph"));
    let table = result
        .segments
        .iter()
        .find(|s| s.text.contains("$500"))
        .unwrap();
    assert!(table.location.to_lowercase().contains("table"));
}

#[test]
fn docx_extract_corrupt_returns_error() {
    let dir = common::temp_dir();
    let path = common::corrupt_docx(dir.path());
    let result = docx_extractor::extract(&path);
    assert_eq!(result.status, Status::Error);
    let msg = result.error_message.unwrap().to_lowercase();
    assert!(msg.contains("corrupt"), "{msg}");
}

#[test]
fn docx_extract_password_protected_returns_distinct_error() {
    let dir = common::temp_dir();
    let path = common::password_protected_docx(dir.path());
    let result = docx_extractor::extract(&path);
    assert_eq!(result.status, Status::Error);
    let msg = result.error_message.unwrap().to_lowercase();
    assert!(msg.contains("password"), "{msg}");
}

// ---- pdf ----

#[test]
fn pdf_extract_returns_ok_for_text_pdf() {
    let dir = common::temp_dir();
    let path = common::text_pdf(dir.path());
    let result = pdf_extractor::extract(&path, false);
    assert_eq!(result.status, Status::Ok, "{:?}", result.error_message);
}

#[test]
fn pdf_extract_captures_text_layer_content_and_provenance() {
    let dir = common::temp_dir();
    let path = common::text_pdf(dir.path());
    let result = pdf_extractor::extract(&path, false);
    let texts: Vec<&str> = result.segments.iter().map(|s| s.text.as_str()).collect();
    assert!(
        texts.iter().any(|t| t.contains("$1,234.56")),
        "texts={texts:?}"
    );
    let segment = result
        .segments
        .iter()
        .find(|s| s.text.contains("$1,234.56"))
        .unwrap();
    assert_eq!(segment.provenance, Provenance::Text);
    assert!(segment.tokens.is_empty());
    assert!(segment.render_scale.is_none());
}

#[test]
fn pdf_with_selectable_text_still_extracts_when_primary_extractor_fails() {
    let dir = common::temp_dir();
    let path = common::text_pdf_without_mediabox(dir.path());
    let result = pdf_extractor::extract(&path, true);
    assert_eq!(result.status, Status::Ok, "{:?}", result.error_message);
    assert_eq!(result.segments.len(), 1);
    let segment = &result.segments[0];
    assert_eq!(segment.provenance, Provenance::Text);
    assert!(segment.text.contains("$1,234.56"), "{}", segment.text);
    let matches = find_money_matches(&segment.text, &default_rules());
    assert!(matches.iter().any(|m| m.value == dec("1234.56")));
}

#[test]
fn pdf_extract_password_protected_returns_distinct_error() {
    let dir = common::temp_dir();
    let path = common::password_protected_pdf(dir.path());
    let result = pdf_extractor::extract(&path, false);
    assert_eq!(result.status, Status::Error);
    let msg = result.error_message.unwrap().to_lowercase();
    assert!(msg.contains("password"), "{msg}");
}

#[test]
fn pdf_extract_scanned_without_ocr_yields_no_text_segments() {
    let dir = common::temp_dir();
    let path = common::scanned_image_pdf(dir.path());
    let result = pdf_extractor::extract(&path, false);
    assert_eq!(result.status, Status::Ok, "{:?}", result.error_message);
    assert!(result.segments.is_empty());
}

#[test]
fn pdf_extract_scanned_with_ocr_falls_back_and_finds_amount() {
    if common::skip_if_no_tesseract() {
        return;
    }
    let dir = common::temp_dir();
    let path = common::scanned_image_pdf(dir.path());
    let result = pdf_extractor::extract(&path, true);
    assert_eq!(result.status, Status::Ok, "{:?}", result.error_message);
    let ocr_segments: Vec<_> = result
        .segments
        .iter()
        .filter(|s| s.provenance == Provenance::Ocr)
        .collect();
    assert!(
        !ocr_segments.is_empty(),
        "expected at least one OCR-derived segment"
    );
    let all_text = ocr_segments
        .iter()
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let matches = find_money_matches(&all_text, &default_rules());
    assert!(
        matches.iter().any(|m| m.value == dec("2345.00")),
        "{all_text:?}"
    );
}

#[test]
fn pdf_multipage_scan_ocr_preserves_page_order() {
    if common::skip_if_no_tesseract() {
        return;
    }
    let dir = common::temp_dir();
    let path = common::scanned_image_pdf_pages(dir.path(), 3);
    let result = pdf_extractor::extract(&path, true);
    assert_eq!(result.status, Status::Ok, "{:?}", result.error_message);
    let locations: Vec<&str> = result
        .segments
        .iter()
        .map(|s| s.location.as_str())
        .collect();
    assert_eq!(locations, vec!["page 1", "page 2", "page 3"]);
    for segment in &result.segments {
        assert_eq!(segment.provenance, Provenance::Ocr);
        let matches = find_money_matches(&segment.text, &default_rules());
        assert!(
            matches.iter().any(|m| m.value == dec("2345.00")),
            "page {:?} missing amount: {:?}",
            segment.location,
            segment.text
        );
    }
}

#[test]
fn pdf_ocr_segment_carries_positioned_tokens_and_scale() {
    if common::skip_if_no_tesseract() {
        return;
    }
    let dir = common::temp_dir();
    let path = common::scanned_image_pdf(dir.path());
    let result = pdf_extractor::extract(&path, true);
    let segment = result
        .segments
        .iter()
        .find(|s| s.provenance == Provenance::Ocr)
        .unwrap();
    assert!(!segment.tokens.is_empty());
    assert!(
        segment
            .tokens
            .iter()
            .all(|t| t.bbox.width > 0 && t.bbox.height > 0)
    );
    assert!((segment.render_scale.unwrap() - 300.0 / 72.0).abs() < 1e-9);
    let m = find_money_matches(&segment.text, &default_rules())
        .into_iter()
        .find(|m| m.value == dec("2345.00"))
        .unwrap();
    let evidence = evidence_for_span(segment, m.start, m.end).unwrap();
    assert!(evidence.bbox.width > 0 && evidence.bbox.height > 0);
    assert!(evidence.confidence > 0.0 && evidence.confidence <= 100.0);
}

// ---- images ----

#[test]
fn image_extract_ocr_disabled_yields_no_segments_rather_than_error() {
    let dir = common::temp_dir();
    let path = common::scan_image(dir.path());
    let result = image_extractor::extract(&path, false);
    assert_eq!(result.status, Status::Ok);
    assert!(result.segments.is_empty());
}

#[test]
fn image_extract_corrupt_image_is_a_hard_error() {
    let dir = common::temp_dir();
    let path = common::corrupt_image(dir.path());
    let result = image_extractor::extract(&path, true);
    assert_eq!(result.status, Status::Error);
    let msg = result.error_message.unwrap().to_lowercase();
    assert!(msg.contains("unreadable"), "{msg}");
}

#[test]
fn image_extract_reads_amount_and_marks_ocr() {
    if common::skip_if_no_tesseract() {
        return;
    }
    let dir = common::temp_dir();
    let path = common::scan_image(dir.path());
    let result = image_extractor::extract(&path, true);
    assert_eq!(result.status, Status::Ok, "{:?}", result.error_message);
    let segment = &result.segments[0];
    assert_eq!(segment.provenance, Provenance::Ocr);
    assert_eq!(segment.location, "image");
    assert_eq!(segment.render_scale, Some(1.0));
    let matches = find_money_matches(&segment.text, &default_rules());
    assert!(matches.iter().any(|m| m.value == dec("2345.00")));
    let m = matches.iter().find(|m| m.value == dec("2345.00")).unwrap();
    let evidence = evidence_for_span(segment, m.start, m.end).unwrap();
    assert!(evidence.bbox.width > 0 && evidence.bbox.height > 0);
}

#[test]
fn image_extract_blank_yields_no_segments() {
    if common::skip_if_no_tesseract() {
        return;
    }
    let dir = common::temp_dir();
    let path = common::blank_image(dir.path());
    let result = image_extractor::extract(&path, true);
    assert_eq!(result.status, Status::Ok, "{:?}", result.error_message);
    assert!(result.segments.is_empty());
}

#[test]
fn common_scan_formats_are_supported() {
    for suffix in [".png", ".jpg", ".jpeg", ".tif", ".tiff", ".bmp"] {
        assert!(SUPPORTED_SUFFIXES.contains(&suffix));
        assert!(IMAGE_SUFFIXES.contains(&suffix));
    }
}
