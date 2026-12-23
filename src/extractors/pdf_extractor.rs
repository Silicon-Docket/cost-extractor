//! Extracts text segments from a PDF: text layer first, OCR fallback per page.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc;

use image::RgbImage;

use crate::extractors::base::{
    ExtractionResult, PageImageFactory, PositionedToken, Provenance, Status, TextSegment,
};
use crate::ocr_reader;

/// ~300 DPI: bitmap pixels per PDF point.
const OCR_RENDER_SCALE: f64 = 300.0 / 72.0;

/// OCR is CPU-heavy and Tesseract runs as a subprocess, so several pages can
/// be recognised concurrently. Capped to bound peak memory (each in-flight
/// page holds a ~25 MB 300 DPI bitmap).
const MAX_OCR_WORKERS: usize = 4;

fn render_page(
    pdf: &hayro::hayro_syntax::Pdf,
    page_index: usize,
    scale: f64,
) -> Result<RgbImage, String> {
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

    // The pixmap is opaque (rendered over a white background), so its
    // premultiplied RGBA bytes are already the RGB pixels we need. Copying
    // them directly avoids a PNG encode/decode round-trip per page.
    let width = pixmap.width() as u32;
    let height = pixmap.height() as u32;
    let rgba = pixmap.data_as_u8_slice();
    let mut rgb = Vec::with_capacity((width as usize) * (height as usize) * 3);
    for px in rgba.chunks_exact(4) {
        rgb.extend_from_slice(&px[..3]);
    }
    RgbImage::from_raw(width, height, rgb)
        .ok_or_else(|| "rendered page dimensions did not match pixel buffer".to_string())
}

type Renderer = Rc<hayro::hayro_syntax::Pdf>;

fn load_renderer(slot: &mut Option<Renderer>, bytes: &[u8]) -> Result<Renderer, String> {
    if slot.is_none() {
        let pdf = hayro::hayro_syntax::Pdf::new(bytes.to_vec())
            .map_err(|e| format!("could not open PDF for rendering: {e:?}"))?;
        *slot = Some(Rc::new(pdf));
    }
    Ok(Rc::clone(slot.as_ref().unwrap()))
}

fn page_image_factory(
    pdf: Renderer,
    page_index: usize,
    rendered: Option<RgbImage>,
    retain_rendered: bool,
) -> PageImageFactory {
    if retain_rendered {
        if let Some(image) = rendered {
            let cache = Rc::new(RefCell::new(Some(image)));
            return Rc::new(move || {
                if let Some(image) = cache.borrow_mut().take() {
                    return Ok(image);
                }
                render_page(&pdf, page_index, OCR_RENDER_SCALE)
            });
        }
    }
    Rc::new(move || render_page(&pdf, page_index, OCR_RENDER_SCALE))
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

type PageOcrResult = Result<(String, Vec<PositionedToken>), String>;

/// Runs OCR for the given page indices across up to `MAX_OCR_WORKERS`
/// threads. Each worker parses the PDF once and holds only its current page's
/// bitmap; results are just text and positioned tokens.
fn ocr_pages_parallel(
    bytes: &[u8],
    ocr_indices: &[usize],
    worker_count: usize,
) -> HashMap<usize, PageOcrResult> {
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        for worker_id in 0..worker_count {
            let tx = tx.clone();
            let indices: Vec<usize> = ocr_indices
                .iter()
                .enumerate()
                .filter(|(pos, _)| pos % worker_count == worker_id)
                .map(|(_, &index)| index)
                .collect();
            scope.spawn(move || {
                let mut pdf: Option<hayro::hayro_syntax::Pdf> = None;
                for index in indices {
                    let result = catch_unwind(AssertUnwindSafe(|| -> PageOcrResult {
                        // Take the page bitmap only once an OCR slot is free,
                        // so queued workers do not pile up 25 MB bitmaps.
                        let _slot = ocr_reader::acquire_ocr_slot();
                        if pdf.is_none() {
                            let loaded = hayro::hayro_syntax::Pdf::new(bytes.to_vec())
                                .map_err(|e| format!("could not open PDF for rendering: {e:?}"))?;
                            pdf = Some(loaded);
                        }
                        let page = render_page(pdf.as_ref().unwrap(), index, OCR_RENDER_SCALE)?;
                        ocr_reader::read_image_under_slot(&page)
                    }))
                    .unwrap_or_else(|_| Err("OCR panicked".to_string()));
                    let _ = tx.send((index, result));
                }
            });
        }
        drop(tx);
    });
    rx.into_iter().collect()
}

fn extract_internal(
    path: &Path,
    ocr_enabled: bool,
    retain_rendered_page: bool,
    emit: &mut dyn FnMut(TextSegment),
) -> (Status, Option<String>) {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            return (
                Status::Error,
                Some(format!("corrupt or unreadable PDF: {e}")),
            );
        }
    };

    let page_texts = match text_layer_pages(&bytes) {
        Ok(pages) => pages,
        Err(message) => return (Status::Error, Some(message)),
    };

    let ocr_indices: Vec<usize> = if ocr_enabled {
        page_texts
            .iter()
            .enumerate()
            .filter(|(_, text)| text.trim().is_empty())
            .map(|(index, _)| index)
            .collect()
    } else {
        Vec::new()
    };
    let available_parallelism = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let worker_count = available_parallelism
        .min(MAX_OCR_WORKERS)
        .min(ocr_indices.len());
    let parallel_results = if worker_count > 1 {
        Some(ocr_pages_parallel(&bytes, &ocr_indices, worker_count))
    } else {
        None
    };

    let mut renderer: Option<Renderer> = None;
    let mut warnings: Vec<String> = Vec::new();

    for (index, page_text) in page_texts.iter().enumerate() {
        let page_number = index + 1;
        let text = page_text.trim();
        if !text.is_empty() {
            emit(TextSegment::new(text, format!("page {page_number}")));
            continue;
        }

        if !ocr_enabled {
            continue;
        }

        let (pdf, rendered_page, ocr_text, tokens) = if let Some(results) = &parallel_results {
            let result = results
                .get(&index)
                .cloned()
                .unwrap_or_else(|| Err("OCR worker produced no result".to_string()));
            let (ocr_text, tokens) = match result {
                Ok(result) => result,
                Err(e) => {
                    warnings.push(format!("OCR failed on page {page_number}: {e}"));
                    continue;
                }
            };
            let pdf = match load_renderer(&mut renderer, &bytes) {
                Ok(pdf) => pdf,
                Err(e) => {
                    warnings.push(format!("OCR failed on page {page_number}: {e}"));
                    continue;
                }
            };
            (pdf, None, ocr_text, tokens)
        } else {
            let ocr_result = catch_unwind(AssertUnwindSafe(|| -> Result<_, String> {
                let _slot = ocr_reader::acquire_ocr_slot();
                let pdf = load_renderer(&mut renderer, &bytes)?;
                let page = render_page(&pdf, index, OCR_RENDER_SCALE)?;
                let (text, tokens) = ocr_reader::read_image_under_slot(&page)?;
                Ok((pdf, page, text, tokens))
            }))
            .unwrap_or_else(|_| Err("OCR panicked".to_string()));
            match ocr_result {
                Ok((pdf, page, text, tokens)) => (pdf, Some(page), text, tokens),
                Err(e) => {
                    warnings.push(format!("OCR failed on page {page_number}: {e}"));
                    continue;
                }
            }
        };

        if ocr_text.is_empty() {
            continue;
        }

        let page_image = page_image_factory(pdf, index, rendered_page, retain_rendered_page);
        emit(TextSegment {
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
    let message = if warnings.is_empty() {
        None
    } else {
        Some(warnings.join("; "))
    };
    (status, message)
}

pub fn extract(path: &Path, ocr_enabled: bool) -> ExtractionResult {
    let mut segments: Vec<TextSegment> = Vec::new();
    let (status, error_message) = extract_internal(path, ocr_enabled, false, &mut |segment| {
        segments.push(segment)
    });
    ExtractionResult {
        status,
        segments,
        error_message,
    }
}

/// Streams segments to `emit` as each page is produced. Used by the pipeline
/// so an OCR page's rendered bitmap is consumed for its crop (when needed)
/// and released before the next page is processed, instead of being rendered
/// a second time or held for the whole document.
pub fn extract_streaming(
    path: &Path,
    ocr_enabled: bool,
    emit: &mut dyn FnMut(TextSegment),
) -> (Status, Option<String>) {
    extract_internal(path, ocr_enabled, true, emit)
}
