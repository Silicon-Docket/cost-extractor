//! Extracts text segments from a PDF: text layer first, OCR fallback per page.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc;

use image::RgbImage;
use pdf_extract::{Dictionary, Document, Object, ObjectId};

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
    for px in rgba.as_chunks::<4>().0 {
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
    if retain_rendered && let Some(image) = rendered {
        let cache = Rc::new(RefCell::new(Some(image)));
        return Rc::new(move || {
            if let Some(image) = cache.borrow_mut().take() {
                return Ok(image);
            }
            render_page(&pdf, page_index, OCR_RENDER_SCALE)
        });
    }
    Rc::new(move || render_page(&pdf, page_index, OCR_RENDER_SCALE))
}

struct PageText {
    text: String,
    /// True when the page visibly carries text operators/fonts, even if no
    /// extractor could decode their characters. Such a page must not be
    /// mistaken for a scanned image-only page.
    has_text_layer: bool,
}

fn resolve_dict<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Dictionary> {
    match object {
        Object::Dictionary(dict) => Some(dict),
        Object::Reference(id) => doc.get_dictionary(*id).ok(),
        _ => None,
    }
}

fn resolve_stream<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a pdf_extract::Stream> {
    match object {
        Object::Stream(stream) => Some(stream),
        Object::Reference(id) => doc.get_object(*id).ok().and_then(|o| o.as_stream().ok()),
        _ => None,
    }
}

fn page_resources(doc: &Document, page_id: ObjectId) -> Option<&Dictionary> {
    let mut current = page_id;
    for _ in 0..64 {
        let page = doc.get_dictionary(current).ok()?;
        if let Ok(resources) = page.get(b"Resources")
            && let Some(dict) = resolve_dict(doc, resources)
        {
            return Some(dict);
        }
        current = page.get(b"Parent").ok()?.as_reference().ok()?;
    }
    None
}

fn cp1252_char(byte: u8) -> char {
    match byte {
        0x80 => '€',
        0x82 => '‚',
        0x83 => 'ƒ',
        0x84 => '„',
        0x85 => '…',
        0x86 => '†',
        0x87 => '‡',
        0x88 => 'ˆ',
        0x89 => '‰',
        0x8A => 'Š',
        0x8B => '‹',
        0x8C => 'Œ',
        0x8E => 'Ž',
        0x91 => '‘',
        0x92 => '’',
        0x93 => '“',
        0x94 => '”',
        0x95 => '•',
        0x96 => '–',
        0x97 => '—',
        0x98 => '˜',
        0x99 => '™',
        0x9A => 'š',
        0x9B => '›',
        0x9C => 'œ',
        0x9E => 'ž',
        0x9F => 'Ÿ',
        b if b < 0x20 && b != b'\n' && b != b'\r' && b != b'\t' => ' ',
        b => char::from(b),
    }
}

fn decode_pdf_string(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    bytes.iter().map(|&b| cp1252_char(b)).collect()
}

fn extract_fallback_ops(
    doc: &Document,
    data: &[u8],
    resources: Option<&Dictionary>,
    depth: usize,
    out: &mut String,
    saw_text: &mut bool,
) {
    if depth > 4 {
        return;
    }
    let Ok(content) = pdf_extract::content::Content::decode(data) else {
        return;
    };
    for operation in &content.operations {
        match operation.operator.as_str() {
            "BT" | "ET" | "Td" | "TD" | "T*" => out.push('\n'),
            "Tj" | "'" | "\"" => {
                if operation.operator != "Tj" {
                    out.push('\n');
                }
                if let Some(Object::String(bytes, _)) = operation.operands.last() {
                    out.push_str(&decode_pdf_string(bytes));
                    *saw_text = true;
                } else if !operation.operands.is_empty() {
                    *saw_text = true;
                }
            }
            "TJ" => {
                if let Some(array) = operation.operands.first().and_then(|o| o.as_array().ok()) {
                    for item in array {
                        if let Object::String(bytes, _) = item {
                            out.push_str(&decode_pdf_string(bytes));
                            *saw_text = true;
                        }
                    }
                } else if !operation.operands.is_empty() {
                    *saw_text = true;
                }
            }
            "Do" => {
                let Some(name) = operation.operands.first().and_then(|o| o.as_name().ok()) else {
                    continue;
                };
                let Some(resources) = resources else { continue };
                let Some(xobjects) = resources.get(b"XObject").ok() else {
                    continue;
                };
                let Some(xobjects) = resolve_dict(doc, xobjects) else {
                    continue;
                };
                let Ok(xobject) = xobjects.get(name) else {
                    continue;
                };
                let Some(stream) = resolve_stream(doc, xobject) else {
                    continue;
                };
                let is_form = stream
                    .dict
                    .get(b"Subtype")
                    .ok()
                    .and_then(|o| o.as_name().ok())
                    == Some(b"Form");
                if !is_form {
                    continue;
                }
                let Ok(form_data) = stream.decompressed_content() else {
                    continue;
                };
                let form_resources = stream
                    .dict
                    .get(b"Resources")
                    .ok()
                    .and_then(|o| resolve_dict(doc, o))
                    .or(Some(resources));
                extract_fallback_ops(doc, &form_data, form_resources, depth + 1, out, saw_text);
            }
            _ => {}
        }
    }
}

fn fallback_page_text(doc: &Document, page_id: ObjectId) -> (String, bool) {
    let mut text = String::new();
    let mut saw_text = false;
    let resources = page_resources(doc, page_id);
    // Decode each content stream separately: a single combined stream can
    // stop a parser early on an oddity in one stream, skipping later streams
    // that contain the page's text.
    for stream_id in doc.get_page_contents(page_id) {
        let Ok(stream) = doc
            .get_object(stream_id)
            .and_then(|object| object.as_stream())
        else {
            continue;
        };
        let data = stream
            .decompressed_content()
            .unwrap_or_else(|_| stream.content.clone());
        extract_fallback_ops(doc, &data, resources, 0, &mut text, &mut saw_text);
    }
    (text, saw_text)
}

fn text_layer_pages(bytes: &[u8]) -> Result<Vec<PageText>, String> {
    let document = pdf_extract::Document::load_mem(bytes)
        .map_err(|e| format!("corrupt or unreadable PDF: {e}"))?;
    if document.is_encrypted() {
        return Err("password-protected PDF".to_string());
    }

    let page_map = document.get_pages();
    let mut pages = Vec::with_capacity(page_map.len());
    for (page_num, page_id) in page_map {
        let mut text = String::new();
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let mut output = pdf_extract::PlainTextOutput::new(&mut text);
            pdf_extract::output_doc_page(&document, &mut output, page_num)
        }));

        let mut has_text_layer = !text.trim().is_empty();
        if !has_text_layer {
            // pdf-extract can return nothing (or fail/panic) on some valid
            // text-bearing PDFs. Decode the text operators directly instead
            // of misclassifying such a page as scanned and OCR-ing it.
            let (fallback, saw_text_ops) = fallback_page_text(&document, page_id);
            if !fallback.trim().is_empty() {
                text = fallback;
                has_text_layer = true;
            } else if saw_text_ops {
                has_text_layer = true;
            }
        }
        pages.push(PageText {
            text,
            has_text_layer,
        });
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
            .filter(|(_, page)| page.text.trim().is_empty() && !page.has_text_layer)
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

    for (index, page_info) in page_texts.iter().enumerate() {
        let page_number = index + 1;
        let text = page_info.text.trim();
        if !text.is_empty() {
            emit(TextSegment::new(text, format!("page {page_number}")));
            continue;
        }

        if !ocr_enabled {
            continue;
        }

        if page_info.has_text_layer {
            warnings.push(format!(
                "page {page_number} has a text layer that could not be decoded; OCR skipped"
            ));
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
