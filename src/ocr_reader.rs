//! OCR of a single bitmap into positioned, confidence-scored tokens.
//!
//! Shared by the PDF and image extractors. Uses Tesseract's TSV output rather
//! than plain text: the same recognition pass, but it also reports where each
//! word sat and how sure Tesseract was, which is what lets a money match be
//! traced back to a crop of the page for review.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{Condvar, Mutex, OnceLock};

use image::{ImageEncoder, RgbImage};

use crate::extractors::base::{BoundingBox, PositionedToken};
use crate::ocr_setup;

/// Maximum number of OCR render+recognise tasks running at once across the
/// whole process (all files and all PDF pages). Tesseract is CPU-heavy and
/// each in-flight page holds a ~25 MB bitmap, so this bounds both CPU
/// oversubscription and peak memory.
pub const MAX_CONCURRENT_OCR: usize = 4;

struct OcrLimiter {
    active: Mutex<usize>,
    available: Condvar,
}

static OCR_LIMITER: OnceLock<OcrLimiter> = OnceLock::new();

/// Held while rendering/OCR-ing a page. Releases a slot on drop.
pub struct OcrSlot {
    limiter: &'static OcrLimiter,
}

impl Drop for OcrSlot {
    fn drop(&mut self) {
        let mut active = self
            .limiter
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *active = active.saturating_sub(1);
        self.limiter.available.notify_one();
    }
}

/// Blocks until an OCR concurrency slot is available.
pub fn acquire_ocr_slot() -> OcrSlot {
    let limiter: &'static OcrLimiter = OCR_LIMITER.get_or_init(|| OcrLimiter {
        active: Mutex::new(0),
        available: Condvar::new(),
    });
    let mut active = limiter
        .active
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    while *active >= MAX_CONCURRENT_OCR {
        active = limiter
            .available
            .wait(active)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
    *active += 1;
    OcrSlot { limiter }
}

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

/// OCRs an RGB bitmap into text plus positioned tokens, respecting the
/// process-wide OCR concurrency limit.
pub fn read_image(image: &RgbImage) -> Result<(String, Vec<PositionedToken>), String> {
    let _slot = acquire_ocr_slot();
    read_image_under_slot(image)
}

/// OCRs an RGB bitmap when the caller already holds an `OcrSlot` (for
/// example, a PDF page worker that also needs the slot while rendering).
pub(crate) fn read_image_under_slot(
    image: &RgbImage,
) -> Result<(String, Vec<PositionedToken>), String> {
    let mut png_bytes = Vec::new();
    {
        let encoder = image::codecs::png::PngEncoder::new_with_quality(
            &mut png_bytes,
            image::codecs::png::CompressionType::Fast,
            image::codecs::png::FilterType::Adaptive,
        );
        encoder
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                image::ExtendedColorType::Rgb8,
            )
            .map_err(|e| format!("could not prepare image for OCR: {e}"))?;
    }

    let command = ocr_setup::tesseract_command();
    let mut child = Command::new(&command);
    child
        .arg("stdin")
        .arg("stdout")
        .arg("-l")
        .arg("eng")
        .arg("tsv");
    // Use the vendored tessdata when present; otherwise let a system
    // Tesseract install (CI / PATH fallback) use its own default tessdata.
    let tessdata = ocr_setup::get_tessdata_dir();
    if tessdata.is_dir() {
        child.arg("--tessdata-dir").arg(&tessdata);
    }
    let mut child = child
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run tesseract ({}): {e}", command.display()))?;
    let mut child_stdin = child
        .stdin
        .take()
        .ok_or_else(|| "could not open tesseract stdin".to_string())?;

    let output = std::thread::scope(|scope| {
        let writer = scope.spawn(move || -> std::io::Result<()> {
            child_stdin.write_all(&png_bytes)?;
            child_stdin.flush()
        });
        let output = child.wait_with_output();
        let _ = writer.join();
        output
    })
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
