//! OCR of a single bitmap into positioned, confidence-scored tokens.
//!
//! Shared by the PDF and image extractors. Uses Tesseract's TSV output rather
//! than plain text: the same recognition pass, but it also reports where each
//! word sat and how sure Tesseract was, which is what lets a money match be
//! traced back to a crop of the page for review.

use std::process::Command;

use image::RgbImage;

use crate::extractors::base::{BoundingBox, PositionedToken};
use crate::ocr_setup;

/// One synthetic OCR row, mirroring the fields Tesseract's `image_to_data`
/// produces. Kept for tests and for the TSV parser to build into.
#[derive(Debug, Clone)]
pub struct OcrRow {
    pub text: String,
    pub confidence: f64,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub block_num: i32,
    pub par_num: i32,
    pub line_num: i32,
}

impl OcrRow {
    pub fn word(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            confidence: 90.0,
            left: 0,
            top: 0,
            width: 10,
            height: 10,
            block_num: 1,
            par_num: 1,
            line_num: 1,
        }
    }
}

fn as_float(value: &str) -> f64 {
    // Tesseract reports `conf` as ints in some versions and strings in others.
    value.trim().parse::<f64>().unwrap_or(-1.0)
}

/// Turns OCR word rows into one string plus tokens whose character offsets
/// index into that string.
pub fn tokens_from_ocr_rows(rows: &[OcrRow]) -> (String, Vec<PositionedToken>) {
    let mut parts: Vec<String> = Vec::new();
    let mut tokens: Vec<PositionedToken> = Vec::new();
    let mut cursor = 0usize;
    let mut previous_line: Option<(i32, i32, i32)> = None;

    for row in rows {
        let word = row.text.trim();
        if word.is_empty() {
            continue;
        }
        if row.confidence < 0.0 {
            continue;
        }

        let line = (row.block_num, row.par_num, row.line_num);
        if let Some(prev) = previous_line {
            let separator = if line == prev { " " } else { "\n" };
            parts.push(separator.to_string());
            cursor += separator.len();
        }
        previous_line = Some(line);

        let start = cursor;
        parts.push(word.to_string());
        cursor += word.len();

        tokens.push(PositionedToken {
            text: word.to_string(),
            start,
            end: cursor,
            bbox: BoundingBox::new(row.left, row.top, row.width, row.height),
            confidence: row.confidence,
        });
    }

    (parts.concat(), tokens)
}

/// Parses Tesseract's TSV output (`tesseract input stdout tsv`).
pub fn tokens_from_tsv(tsv: &str) -> (String, Vec<PositionedToken>) {
    let mut rows = Vec::new();
    for line in tsv.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with("level\t") {
            continue;
        }
        let fields: Vec<&str> = line.splitn(12, '\t').collect();
        if fields.len() < 12 {
            continue;
        }
        let parse_i32 = |s: &str| s.trim().parse::<i32>().unwrap_or(0);
        let confidence = as_float(fields[10]);
        rows.push(OcrRow {
            text: fields[11].to_string(),
            confidence,
            left: parse_i32(fields[6]),
            top: parse_i32(fields[7]),
            width: parse_i32(fields[8]),
            height: parse_i32(fields[9]),
            block_num: parse_i32(fields[2]),
            par_num: parse_i32(fields[3]),
            line_num: parse_i32(fields[4]),
        });
    }
    tokens_from_ocr_rows(&rows)
}

/// OCRs an RGB bitmap into text plus positioned tokens.
pub fn read_image(image: &RgbImage) -> Result<(String, Vec<PositionedToken>), String> {
    let temp_dir = tempfile::Builder::new()
        .prefix("cx_ocr_")
        .tempdir()
        .map_err(|e| format!("could not create OCR temp dir: {e}"))?;
    let input_path = temp_dir.path().join("input.png");
    image
        .save(&input_path)
        .map_err(|e| format!("could not prepare image for OCR: {e}"))?;

    let command = ocr_setup::tesseract_command();
    let tessdata = ocr_setup::get_tessdata_dir();
    let output = Command::new(&command)
        .arg(&input_path)
        .arg("stdout")
        .arg("--tessdata-dir")
        .arg(&tessdata)
        .arg("-l")
        .arg("eng")
        .arg("tsv")
        .output()
        .map_err(|e| format!("could not run tesseract ({}): {e}", command.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "tesseract exited with {}: {}",
            output.status,
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(tokens_from_tsv(&stdout))
}
