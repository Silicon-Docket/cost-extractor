mod common;

use std::fs;

use cost_extractor::extractors::base::Status;
use cost_extractor::gui::AppState;
use cost_extractor::pipeline::DocumentResult;

#[test]
fn selftest_writes_output_file_with_grand_total() {
    let dir = common::temp_dir();
    let docx = common::simple_docx(dir.path());
    let out_path = dir.path().join("out.txt");
    let result_path = cost_extractor::run_selftest(&docx, Some(&out_path)).unwrap();
    assert_eq!(result_path, out_path);
    let content = fs::read_to_string(&out_path).unwrap();
    assert!(content.contains("grand_total=1734.56"), "{content}");
    assert!(content.contains("simple.docx"), "{content}");
    assert!(content.contains("status=OK"), "{content}");
    assert!(content.contains("frozen="), "{content}");
    assert!(content.contains("tesseract_dir="), "{content}");
    assert!(content.contains("tesseract_exe_exists="), "{content}");
    assert!(content.contains("crops_displayable=true"), "{content}");
}

#[test]
fn selftest_defaults_output_next_to_target() {
    let dir = common::temp_dir();
    let docx = common::simple_docx(dir.path());
    let result_path = cost_extractor::run_selftest(&docx, None).unwrap();
    assert_eq!(result_path, dir.path().join("selftest_output.txt"));
    assert!(result_path.exists());
}

#[test]
fn app_state_export_writes_report_after_loading_result() {
    let mut app = AppState::new();
    let dir = common::temp_dir();
    let docx = common::simple_docx(dir.path());
    let result = cost_extractor::pipeline::run_pipeline(
        &[docx],
        &cost_extractor::money_parser::default_rules(),
        true,
        None,
        None,
    );
    app.set_result(result);
    let out_path = dir.path().join("report.xlsx");
    assert!(app.export_report(&out_path).is_none());
    assert!(out_path.exists());

    let mut doc = DocumentResult::new("scan.pdf", Status::Ok);
    doc.subtotal = rust_decimal::Decimal::ZERO;
    assert!(doc.matches.is_empty());
}

#[test]
fn selftest_ocr_scanned_pdf_produces_expected_total() {
    if common::skip_if_no_tesseract() {
        return;
    }
    let dir = common::temp_dir();
    let pdf = common::scanned_image_pdf(dir.path());
    let out = cost_extractor::run_selftest(&pdf, None).unwrap();
    let content = fs::read_to_string(&out).unwrap();
    assert!(content.contains("grand_total=2345.00"), "{content}");
    assert!(content.contains("crops_displayable=true"), "{content}");
}

#[test]
fn cli_exports_a_spreadsheet_without_the_gui() {
    let dir = common::temp_dir();
    let docx = common::simple_docx(dir.path());
    let out_path = dir.path().join("cli_report.xlsx");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_CostExtractor"))
        .arg("--export")
        .arg(&out_path)
        .arg("--no-ocr")
        .arg(&docx)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Grand total: 1734.56"), "{stdout}");
    assert!(out_path.exists());

    let summary = common::sheet_range(&out_path, "Summary");
    let grand_total = (1..summary.height())
        .filter(|&r| common::cell_string(&summary, r, 0).as_deref() == Some("Grand Total"))
        .filter_map(|r| common::cell_f64(&summary, r, 3))
        .next()
        .unwrap();
    assert!((grand_total - 1734.56).abs() < 1e-9);

    let details = common::sheet_range(&out_path, "Details");
    assert_eq!(details.height(), 3); // header + two matches
}
