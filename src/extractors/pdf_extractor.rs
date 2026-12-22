//! Extracts text segments from a PDF: text layer first, OCR fallback per page.

use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use image::RgbImage;

use crate::extractors::base::{
    ExtractionResult, PageImageFactory, PositionedToken, Provenance, Status, TextSegment,
};
use crate::ocr_reader;

/// ~300 DPI: bitmap pixels per PDF point.
const OCR_RENDER_SCALE: f64 = 300.0 / 72.0;

fn render_page(bytes: &[u8], page_index: usize, scale: f64) -> Result<RgbImage, String> {
    let pdf = hayro::hayro_syntax::Pdf::new(bytes.to_vec())
        .map_err(|e| format!("could not open PDF for rendering: {e:?}"))?;
    let pages = pdf.pages();
    let page = pages
        .get(page_index)
        .ok_or_else(|| format!("page {} not found", page_index + 1))?;

    let cache = hayro::RenderCache::new();
    let interpreter_settings = hayro::hayro_interpret::InterpreterSettings::default();
    let render_settings = hayro::RenderSettings::default();
    let pixmap_settings = hayro::PixmapSettings {
        x_scale: scale as f32,
        y_scale: scale as f32,
        bg_color: hayro::vello_cpu::color::palette::css::WHITE,
    };
    let pixmap = hayro::render(
        page,
        &cache,
        &interpreter_settings,
        &render_settings,
        &pixmap_settings,
    );
    let png = pixmap
        .into_png()
        .map_err(|e| format!("could not encode rendered page: {e:?}"))?;
    let image = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
        .map_err(|e| format!("could not decode rendered page: {e}"))?;
    Ok(image.to_rgb8())
}

fn ocr_page(
    bytes: &Arc<Vec<u8>>,
    page_index: usize,
) -> Result<(String, Vec<PositionedToken>), String> {
    let page = render_page(bytes, page_index, OCR_RENDER_SCALE)?;
    ocr_reader::read_image(&page)
}

fn text_layer_pages(bytes: &[u8]) -> Result<Vec<String>, String> {
    let document = pdf_extract::Document::load_mem(bytes)
        .map_err(|e| format!("corrupt or unreadable PDF: {e}"))?;
    if document.is_encrypted() {
        return Err("password-protected PDF".to_string());
    }

    let page_count = document.get_pages().len();
    let mut pages = Vec::with_capacity(page_count);
    for page_num in 1..=page_count as u32 {
        let extracted = catch_unwind(AssertUnwindSafe(|| {
            let mut text = String::new();
            {
                let mut output = pdf_extract::PlainTextOutput::new(&mut text);
                pdf_extract::output_doc_page(&document, &mut output, page_num)?;
            }
            Ok::<String, pdf_extract::OutputError>(text)
        }));
        match extracted {
            Ok(Ok(text)) => pages.push(text),
            // A page whose text layer can't be read falls through to OCR
            // rather than failing the whole document.
            Ok(Err(_)) | Err(_) => pages.push(String::new()),
        }
    }
    Ok(pages)
}

pub fn extract(path: &Path, ocr_enabled: bool) -> ExtractionResult {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            return ExtractionResult::error(format!("corrupt or unreadable PDF: {e}"));
        }
    };

    let page_texts = match text_layer_pages(&bytes) {
        Ok(pages) => pages,
        Err(message) => {
            let status = if message == "password-protected PDF" {
                Status::Error
            } else {
                Status::Error
            };
            return ExtractionResult {
                status,
                segments: Vec::new(),
                error_message: Some(message),
            };
        }
    };

    let bytes = Arc::new(bytes);
    let mut segments: Vec<TextSegment> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    for (index, page_text) in page_texts.iter().enumerate() {
        let page_number = index + 1;
        let text = page_text.trim();
        if !text.is_empty() {
            segments.push(TextSegment::new(text, format!("page {page_number}")));
            continue;
        }

        if !ocr_enabled {
            continue;
        }

        let ocr_result = catch_unwind(AssertUnwindSafe(|| ocr_page(&bytes, index)))
            .unwrap_or_else(|_| Err("OCR panicked".to_string()));
        let (ocr_text, tokens) = match ocr_result {
            Ok(result) => result,
            Err(e) => {
                warnings.push(format!("OCR failed on page {page_number}: {e}"));
                continue;
            }
        };

        if ocr_text.is_empty() {
            continue;
        }

        let bytes_for_page = Arc::clone(&bytes);
        let page_image: PageImageFactory =
            Rc::new(move || render_page(&bytes_for_page, index, OCR_RENDER_SCALE));

        segments.push(TextSegment {
            text: ocr_text,
            location: format!("page {page_number}"),
            provenance: Provenance::Ocr,
            tokens,
            render_scale: Some(OCR_RENDER_SCALE),
            page_image: Some(page_image),
        });
    }

    let status = if warnings.is_empty() {
        Status::Ok
    } else {
        Status::OkWithWarnings
    };
    ExtractionResult {
        status,
        segments,
        error_message: if warnings.is_empty() {
            None
        } else {
            Some(warnings.join("; "))
        },
    }
}
