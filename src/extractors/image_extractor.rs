//! Extracts text from a standalone image (a photographed or scanned page).
//!
//! There is no text layer to try first: OCR is the only path, so an image with
//! OCR disabled simply yields nothing rather than erroring.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::extractors::base::{ExtractionResult, Provenance, Status, TextSegment};
use crate::ocr_reader;

/// The file already IS the bitmap OCR reads, so boxes are in its native
/// pixels and a crop means reopening it at full size.
const NATIVE_SCALE: f64 = 1.0;

fn reopen(path: &Path) -> Result<image::RgbImage, String> {
    image::open(path)
        .map(|img| img.to_rgb8())
        .map_err(|e| e.to_string())
}

pub fn extract(path: &Path, ocr_enabled: bool) -> ExtractionResult {
    if !ocr_enabled {
        return ExtractionResult::ok();
    }

    let rgb = match image::open(path) {
        Ok(img) => img.to_rgb8(),
        Err(e) => {
            return ExtractionResult::error(format!("corrupt or unreadable image: {e}"));
        }
    };

    let (text, tokens) = match ocr_reader::read_image(&rgb) {
        Ok(result) => result,
        Err(e) => {
            return ExtractionResult::error(format!("OCR failed: {e}"));
        }
    };

    if text.is_empty() {
        return ExtractionResult::ok();
    }

    let owned_path: PathBuf = path.to_path_buf();
    let cached_image = Rc::new(std::cell::RefCell::new(Some(rgb)));
    let page_image: crate::extractors::base::PageImageFactory = Rc::new(move || {
        if let Some(image) = cached_image.borrow_mut().take() {
            return Ok(image);
        }
        reopen(&owned_path)
    });

    ExtractionResult {
        status: Status::Ok,
        segments: vec![TextSegment {
            text,
            location: "image".to_string(),
            provenance: Provenance::Ocr,
            tokens,
            render_scale: Some(NATIVE_SCALE),
            page_image: Some(page_image),
        }],
        error_message: None,
    }
}
