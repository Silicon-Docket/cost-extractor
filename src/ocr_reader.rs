//! OCR of a single bitmap into positioned, confidence-scored tokens.
//!
//! Shared by the PDF and image extractors. Uses Tesseract's TSV output rather
//! than plain text: the same recognition pass, but it also reports where each
//! word sat and how sure Tesseract was, which is what lets a money match be
//! traced back to a crop of the page for review.

use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::sync::{Condvar, Mutex, OnceLock};

use image::{ImageEncoder, RgbImage};

use crate::extractors::base::{BoundingBox, PositionedToken};
use crate::ocr_setup;

/// Maximum number of OCR recognition tasks running at once across the whole
/// process.
pub const MAX_CONCURRENT_OCR: usize = 4;

/// Page rasterization is memory-heavy (~34 MB RGBA pixmap per 300 DPI page),
/// so render one page at a time while Tesseract runs up to 4 recognitions in
/// parallel from the PNGs flushed to disk.
const MAX_CONCURRENT_RENDERS: usize = 1;

struct Limiter {
    active: Mutex<usize>,
    available: Condvar,
}

static OCR_LIMITER: OnceLock<Limiter> = OnceLock::new();
static RENDER_LIMITER: OnceLock<Limiter> = OnceLock::new();

/// Held while OCR-ing a page. Releases a slot on drop.
pub struct OcrSlot {
    limiter: &'static Limiter,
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

/// Held while rasterizing a page (or image crop) into a bitmap.
pub struct RenderSlot {
    limiter: &'static Limiter,
}

impl Drop for RenderSlot {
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

fn acquire(limiter: &'static OnceLock<Limiter>, max: usize) -> &'static Limiter {
    let limiter: &'static Limiter = limiter.get_or_init(|| Limiter {
        active: Mutex::new(0),
        available: Condvar::new(),
    });
    let mut active = limiter
        .active
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    while *active >= max {
        active = limiter
            .available
            .wait(active)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
    *active += 1;
    limiter
}

/// Blocks until an OCR concurrency slot is available.
pub fn acquire_ocr_slot() -> OcrSlot {
    OcrSlot {
        limiter: acquire(&OCR_LIMITER, MAX_CONCURRENT_OCR),
    }
}

/// Blocks until a bitmap rendering slot is available.
pub fn acquire_render_slot() -> RenderSlot {
    RenderSlot {
        limiter: acquire(&RENDER_LIMITER, MAX_CONCURRENT_RENDERS),
    }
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

/// Encodes an RGB bitmap to a PNG file in the temp directory and returns its
/// path. The file is deleted automatically when the returned `TempPath` is
/// dropped.
pub(crate) fn write_png_temp(image: &RgbImage) -> Result<tempfile::TempPath, String> {
    let mut file = tempfile::Builder::new()
        .prefix("cx_ocr_")
        .suffix(".png")
        .tempfile()
        .map_err(|e| format!("could not create OCR temp file: {e}"))?;
    {
        let encoder = image::codecs::png::PngEncoder::new_with_quality(
            file.as_file_mut(),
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
        file.as_file_mut()
            .flush()
            .map_err(|e| format!("could not flush image for OCR: {e}"))?;
    }
    Ok(file.into_temp_path())
}

/// Writes already-encoded PNG bytes to a temp file on disk.
pub(crate) fn write_png_bytes_temp(bytes: &[u8]) -> Result<tempfile::TempPath, String> {
    let mut file = tempfile::Builder::new()
        .prefix("cx_page_")
        .suffix(".png")
        .tempfile()
        .map_err(|e| format!("could not create OCR temp file: {e}"))?;
    file.as_file_mut()
        .write_all(bytes)
        .map_err(|e| format!("could not flush image for OCR: {e}"))?;
    file.as_file_mut()
        .flush()
        .map_err(|e| format!("could not flush image for OCR: {e}"))?;
    Ok(file.into_temp_path())
}

fn run_tesseract_file(path: &Path) -> Result<(String, Vec<PositionedToken>), String> {
    let command = ocr_setup::tesseract_command();
    let mut cmd = Command::new(&command);
    cmd.arg(path).arg("stdout");
    // Use the vendored tessdata when present; otherwise let a system
    // Tesseract install (CI / PATH fallback) use its own default tessdata.
    let tessdata = ocr_setup::get_tessdata_dir();
    if tessdata.is_dir() {
        cmd.arg("--tessdata-dir").arg(&tessdata);
    }
    cmd.arg("-l").arg("eng").arg("tsv");
    let output = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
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

/// OCRs an RGB bitmap into text plus positioned tokens, respecting the
/// process-wide OCR concurrency limit. The bitmap is flushed to a temp PNG on
/// disk before Tesseract runs.
pub fn read_image(image: &RgbImage) -> Result<(String, Vec<PositionedToken>), String> {
    let _slot = acquire_ocr_slot();
    let temp = write_png_temp(image)?;
    run_tesseract_file(&temp)
}

/// OCRs a PNG temp file on disk, acquiring an OCR slot itself.
pub(crate) fn read_image_file(path: &Path) -> Result<(String, Vec<PositionedToken>), String> {
    let _slot = acquire_ocr_slot();
    run_tesseract_file(path)
}

/// OCRs a PNG temp file when the caller already holds an OCR slot.
pub(crate) fn read_image_file_under_slot(
    path: &Path,
) -> Result<(String, Vec<PositionedToken>), String> {
    run_tesseract_file(path)
}
