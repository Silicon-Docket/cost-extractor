//! Extracts text segments from a PDF: text layer first, OCR fallback per page.

use std::collections::HashMap;
use std::fs;
use std::panic::{self, AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Once};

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

fn render_pixmap(
    pdf: &hayro::hayro_syntax::Pdf,
    page_index: usize,
    scale: f64,
) -> Result<hayro::vello_cpu::Pixmap, String> {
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
    Ok(hayro::render(
        page,
        &cache,
        &interpreter_settings,
        &render_settings,
        &pixmap_settings,
    ))
}

fn render_page(
    pdf: &hayro::hayro_syntax::Pdf,
    page_index: usize,
    scale: f64,
) -> Result<RgbImage, String> {
    let _render_slot = ocr_reader::acquire_render_slot();
    let pixmap = render_pixmap(pdf, page_index, scale)?;
    let width = pixmap.width() as u32;
    let height = pixmap.height() as u32;
    match pixmap.try_take_rgb8(hayro::vello_cpu::peniko::ImageAlphaType::Alpha) {
        hayro::vello_cpu::Pixels::Rgb8(data) => RgbImage::from_raw(width, height, data)
            .ok_or_else(|| "rendered page dimensions did not match pixel buffer".to_string()),
        hayro::vello_cpu::Pixels::Rgba8(data) => {
            let mut rgb = Vec::with_capacity((width as usize) * (height as usize) * 3);
            for px in data.as_chunks::<4>().0 {
                rgb.extend_from_slice(&px[..3]);
            }
            RgbImage::from_raw(width, height, rgb)
                .ok_or_else(|| "rendered page dimensions did not match pixel buffer".to_string())
        }
    }
}

/// Renders one page and flushes its PNG to a temp file on disk before OCR,
/// so only one raw raster is resident at a time and Tesseract reads from disk.
fn render_page_png_temp(
    pdf: &hayro::hayro_syntax::Pdf,
    page_index: usize,
    scale: f64,
) -> Result<tempfile::TempPath, String> {
    let _render_slot = ocr_reader::acquire_render_slot();
    let pixmap = render_pixmap(pdf, page_index, scale)?;
    let png = pixmap
        .into_png()
        .map_err(|e| format!("could not encode rendered page: {e:?}"))?;
    let path = ocr_reader::write_png_bytes_temp(&png)?;
    drop(png);
    Ok(path)
}

type Renderer = Arc<hayro::hayro_syntax::Pdf>;

fn load_renderer(bytes: Vec<u8>) -> Result<Renderer, String> {
    hayro::hayro_syntax::Pdf::new(bytes)
        .map(Arc::new)
        .map_err(|e| format!("could not open PDF for rendering: {e:?}"))
}

fn page_image_factory(pdf: Renderer, page_index: usize) -> PageImageFactory {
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

fn push_decoded_text(out: &mut String, saw_text: &mut bool, decoded: &str) {
    out.push_str(decoded);
    if decoded.chars().any(|c| !c.is_whitespace()) {
        *saw_text = true;
    }
}

fn recurse_form(
    doc: &Document,
    name: &[u8],
    resources: Option<&Dictionary>,
    depth: usize,
    out: &mut String,
    saw_text: &mut bool,
) {
    if depth >= 4 {
        return;
    }
    let Some(resources) = resources else { return };
    let Some(xobjects) = resources.get(b"XObject").ok() else {
        return;
    };
    let Some(xobjects) = resolve_dict(doc, xobjects) else {
        return;
    };
    let Ok(xobject) = xobjects.get(name) else {
        return;
    };
    let Some(stream) = resolve_stream(doc, xobject) else {
        return;
    };
    let is_form = stream
        .dict
        .get(b"Subtype")
        .ok()
        .and_then(|o| o.as_name().ok())
        == Some(b"Form");
    if !is_form {
        return;
    }
    let Ok(form_data) = stream.decompressed_content() else {
        return;
    };
    let form_resources = stream
        .dict
        .get(b"Resources")
        .ok()
        .and_then(|o| resolve_dict(doc, o))
        .or(Some(resources));
    extract_fallback_stream(doc, &form_data, form_resources, depth + 1, out, saw_text);
}

fn extract_decoded_ops(
    doc: &Document,
    data: &[u8],
    resources: Option<&Dictionary>,
    depth: usize,
    out: &mut String,
    saw_text: &mut bool,
) {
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
                    let decoded = decode_pdf_string(bytes);
                    push_decoded_text(out, saw_text, &decoded);
                }
            }
            "TJ" => {
                if let Some(array) = operation.operands.first().and_then(|o| o.as_array().ok()) {
                    for item in array {
                        if let Object::String(bytes, _) = item {
                            let decoded = decode_pdf_string(bytes);
                            push_decoded_text(out, saw_text, &decoded);
                        }
                    }
                }
            }
            "Do" => {
                if let Some(name) = operation.operands.first().and_then(|o| o.as_name().ok()) {
                    recurse_form(doc, name, resources, depth, out, saw_text);
                }
            }
            _ => {}
        }
    }
}

fn is_pdf_whitespace(byte: u8) -> bool {
    matches!(byte, 0 | 9 | 10 | 12 | 13 | 32)
}

fn is_pdf_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn is_number_token(token: &[u8]) -> bool {
    !token.is_empty()
        && token
            .iter()
            .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.'))
}

enum ScanOperand {
    Str(Vec<u8>),
    Name(Vec<u8>),
    Array(Vec<Vec<u8>>),
    Other,
}

/// Tolerant content-stream scanner used only when `lopdf`'s parser cannot
/// decode a stream (inline images, malformed operators, etc.). It extracts
/// string operands of text-showing operators so selectable text is not
/// mistaken for a scanned image.
struct ContentScanner<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ContentScanner<'a> {
    fn skip_ws_and_comments(&mut self) {
        while self.pos < self.data.len() {
            let byte = self.data[self.pos];
            if is_pdf_whitespace(byte) {
                self.pos += 1;
            } else if byte == b'%' {
                while self.pos < self.data.len() && !matches!(self.data[self.pos], b'\n' | b'\r') {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    fn parse_literal(&mut self) -> Vec<u8> {
        self.pos += 1; // '('
        let mut depth = 1usize;
        let mut out = Vec::new();
        while self.pos < self.data.len() {
            let byte = self.data[self.pos];
            self.pos += 1;
            match byte {
                b'(' => {
                    depth += 1;
                    out.push(byte);
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(byte);
                }
                b'\\' => {
                    if self.pos >= self.data.len() {
                        break;
                    }
                    let esc = self.data[self.pos];
                    self.pos += 1;
                    match esc {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'(' | b')' | b'\\' => out.push(esc),
                        b'\r' => {
                            if self.pos < self.data.len() && self.data[self.pos] == b'\n' {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut value = u32::from(esc - b'0');
                            for _ in 0..2 {
                                if self.pos < self.data.len()
                                    && (b'0'..=b'7').contains(&self.data[self.pos])
                                {
                                    value = value * 8 + u32::from(self.data[self.pos] - b'0');
                                    self.pos += 1;
                                } else {
                                    break;
                                }
                            }
                            out.push((value & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                }
                b'\r' => {
                    if self.pos < self.data.len() && self.data[self.pos] == b'\n' {
                        self.pos += 1;
                    }
                    out.push(b'\n');
                }
                other => out.push(other),
            }
        }
        out
    }

    fn parse_hex(&mut self) -> Vec<u8> {
        self.pos += 1; // '<'
        let mut nibbles = Vec::new();
        while self.pos < self.data.len() {
            let byte = self.data[self.pos];
            self.pos += 1;
            if byte == b'>' {
                break;
            }
            if let Some(nibble) = hex_nibble(byte) {
                nibbles.push(nibble);
            }
        }
        if nibbles.len() % 2 == 1 {
            nibbles.push(0);
        }
        nibbles
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| (pair[0] << 4) | pair[1])
            .collect()
    }

    fn parse_name(&mut self) -> Vec<u8> {
        self.pos += 1; // '/'
        let mut out = Vec::new();
        while self.pos < self.data.len() {
            let byte = self.data[self.pos];
            if is_pdf_whitespace(byte) || is_pdf_delimiter(byte) {
                break;
            }
            if byte == b'#'
                && self.pos + 2 < self.data.len()
                && let (Some(hi), Some(lo)) = (
                    hex_nibble(self.data[self.pos + 1]),
                    hex_nibble(self.data[self.pos + 2]),
                )
            {
                out.push((hi << 4) | lo);
                self.pos += 3;
                continue;
            }
            out.push(byte);
            self.pos += 1;
        }
        out
    }

    fn read_token(&mut self) -> &'a [u8] {
        let start = self.pos;
        while self.pos < self.data.len() {
            let byte = self.data[self.pos];
            if is_pdf_whitespace(byte) || is_pdf_delimiter(byte) {
                break;
            }
            self.pos += 1;
        }
        &self.data[start..self.pos]
    }

    fn parse_array(&mut self) -> Vec<Vec<u8>> {
        self.pos += 1; // '['
        let mut strings = Vec::new();
        while self.pos < self.data.len() {
            self.skip_ws_and_comments();
            if self.pos >= self.data.len() {
                break;
            }
            match self.data[self.pos] {
                b']' => {
                    self.pos += 1;
                    break;
                }
                b'(' => strings.push(self.parse_literal()),
                b'<' => {
                    if self.pos + 1 < self.data.len() && self.data[self.pos + 1] == b'<' {
                        self.pos += 2;
                    } else {
                        strings.push(self.parse_hex());
                    }
                }
                b'[' => strings.extend(self.parse_array()),
                b'/' => {
                    let _ = self.parse_name();
                }
                b'>' | b')' | b'}' => self.pos += 1,
                _ => {
                    let before = self.pos;
                    let _ = self.read_token();
                    if self.pos == before {
                        self.pos += 1;
                    }
                }
            }
        }
        strings
    }

    fn skip_inline_image(&mut self) {
        loop {
            self.skip_ws_and_comments();
            if self.pos >= self.data.len() {
                return;
            }
            let token = self.read_token();
            if token.is_empty() {
                self.pos += 1;
            } else if token == b"ID" {
                break;
            }
        }
        if self.pos < self.data.len() {
            self.pos += 1; // single whitespace after ID
        }
        while self.pos + 2 <= self.data.len() {
            if &self.data[self.pos..self.pos + 2] == b"EI"
                && (self.pos == 0 || is_pdf_whitespace(self.data[self.pos - 1]))
                && (self.pos + 2 == self.data.len()
                    || is_pdf_whitespace(self.data[self.pos + 2])
                    || is_pdf_delimiter(self.data[self.pos + 2]))
            {
                self.pos += 2;
                return;
            }
            self.pos += 1;
        }
        self.pos = self.data.len();
    }
}

fn fallback_scan_ops(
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
    let mut scanner = ContentScanner { data, pos: 0 };
    let mut operands: Vec<ScanOperand> = Vec::new();
    while scanner.pos < data.len() {
        scanner.skip_ws_and_comments();
        if scanner.pos >= data.len() {
            break;
        }
        let byte = data[scanner.pos];
        match byte {
            b'(' => {
                let bytes = scanner.parse_literal();
                operands.push(ScanOperand::Str(bytes));
            }
            b'<' => {
                if scanner.pos + 1 < data.len() && data[scanner.pos + 1] == b'<' {
                    scanner.pos += 2;
                    operands.push(ScanOperand::Other);
                } else {
                    let bytes = scanner.parse_hex();
                    operands.push(ScanOperand::Str(bytes));
                }
            }
            b'[' => operands.push(ScanOperand::Array(scanner.parse_array())),
            b'/' => operands.push(ScanOperand::Name(scanner.parse_name())),
            b')' | b']' | b'}' | b'>' => {
                scanner.pos += 1;
                if byte == b'>' && scanner.pos < data.len() && data[scanner.pos] == b'>' {
                    scanner.pos += 1;
                }
            }
            _ => {
                let before = scanner.pos;
                let token = scanner.read_token();
                if scanner.pos == before {
                    scanner.pos += 1;
                    continue;
                }
                if token == b"BI" {
                    scanner.skip_inline_image();
                    operands.clear();
                    continue;
                }
                if is_number_token(token) || matches!(token, b"true" | b"false" | b"null") {
                    operands.push(ScanOperand::Other);
                    continue;
                }
                match token {
                    b"BT" | b"ET" | b"Td" | b"TD" | b"T*" => out.push('\n'),
                    b"Tj" | b"'" | b"\"" => {
                        if token != b"Tj" {
                            out.push('\n');
                        }
                        if let Some(ScanOperand::Str(bytes)) = operands.last() {
                            let decoded = decode_pdf_string(bytes);
                            push_decoded_text(out, saw_text, &decoded);
                        }
                    }
                    b"TJ" => {
                        if let Some(ScanOperand::Array(strings)) = operands.last() {
                            for bytes in strings {
                                let decoded = decode_pdf_string(bytes);
                                push_decoded_text(out, saw_text, &decoded);
                            }
                        }
                    }
                    b"Do" => {
                        if let Some(ScanOperand::Name(name)) = operands.last() {
                            recurse_form(doc, name, resources, depth, out, saw_text);
                        }
                    }
                    _ => {}
                }
                operands.clear();
            }
        }
    }
}

fn extract_fallback_stream(
    doc: &Document,
    data: &[u8],
    resources: Option<&Dictionary>,
    depth: usize,
    out: &mut String,
    saw_text: &mut bool,
) {
    let mut stream_text = String::new();
    let mut stream_saw_text = false;
    extract_decoded_ops(
        doc,
        data,
        resources,
        depth,
        &mut stream_text,
        &mut stream_saw_text,
    );
    if !stream_saw_text {
        fallback_scan_ops(
            doc,
            data,
            resources,
            depth,
            &mut stream_text,
            &mut stream_saw_text,
        );
    }
    out.push_str(&stream_text);
    if stream_saw_text {
        *saw_text = true;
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
        extract_fallback_stream(doc, &data, resources, 0, &mut text, &mut saw_text);
    }
    (text, saw_text)
}

/// `pdf-extract` panics on several valid-but-unsupported PDF constructs
/// (e.g. GBK/CJK font encodings, malformed Type3 fonts). We catch those panics
/// per page and use the fallback extractor, so silence just those expected
/// panic messages instead of printing them to the console.
fn install_quiet_pdf_extract_panic_hook() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            let from_pdf_extract = info
                .location()
                .is_some_and(|location| location.file().contains("pdf-extract"));
            if !from_pdf_extract {
                previous(info);
            }
        }));
    });
}

fn text_layer_pages(bytes: &[u8]) -> Result<Vec<PageText>, String> {
    install_quiet_pdf_extract_panic_hook();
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
/// threads, sharing one parsed PDF. Each worker holds only its current page's
/// bitmap; results are just text and positioned tokens.
fn ocr_pages_parallel(
    pdf: &hayro::hayro_syntax::Pdf,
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
                for index in indices {
                    let result = catch_unwind(AssertUnwindSafe(|| -> PageOcrResult {
                        // Render to a temp PNG on disk first, release the raw
                        // raster, then wait for an OCR slot to run Tesseract
                        // against the file.
                        let page_file = render_page_png_temp(pdf, index, OCR_RENDER_SCALE)?;
                        let _slot = ocr_reader::acquire_ocr_slot();
                        ocr_reader::read_image_file_under_slot(&page_file)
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
    // Parse/render PDF once and share it across OCR workers and lazy crop
    // closures. `Pdf::new` takes ownership of the bytes, so no full-file copy
    // is needed now that text extraction is done.
    let renderer_result: Option<Result<Renderer, String>> = if ocr_indices.is_empty() {
        None
    } else {
        Some(load_renderer(bytes))
    };
    let parallel_results = if worker_count > 1 {
        renderer_result
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .map(|pdf| ocr_pages_parallel(pdf.as_ref(), &ocr_indices, worker_count))
    } else {
        None
    };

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

        let pdf = match &renderer_result {
            Some(Ok(pdf)) => Arc::clone(pdf),
            Some(Err(e)) => {
                warnings.push(format!("OCR failed on page {page_number}: {e}"));
                continue;
            }
            None => {
                warnings.push(format!(
                    "OCR failed on page {page_number}: renderer unavailable"
                ));
                continue;
            }
        };

        let (ocr_text, tokens) = if let Some(results) = &parallel_results {
            let result = results
                .get(&index)
                .cloned()
                .unwrap_or_else(|| Err("OCR worker produced no result".to_string()));
            match result {
                Ok(result) => result,
                Err(e) => {
                    warnings.push(format!("OCR failed on page {page_number}: {e}"));
                    continue;
                }
            }
        } else {
            let ocr_result = catch_unwind(AssertUnwindSafe(|| -> Result<_, String> {
                let page_file = render_page_png_temp(&pdf, index, OCR_RENDER_SCALE)?;
                let _slot = ocr_reader::acquire_ocr_slot();
                ocr_reader::read_image_file_under_slot(&page_file)
            }))
            .unwrap_or_else(|_| Err("OCR panicked".to_string()));
            match ocr_result {
                Ok(result) => result,
                Err(e) => {
                    warnings.push(format!("OCR failed on page {page_number}: {e}"));
                    continue;
                }
            }
        };

        if ocr_text.is_empty() {
            continue;
        }

        let page_image = page_image_factory(pdf, index);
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
    let (status, error_message) =
        extract_internal(path, ocr_enabled, &mut |segment| segments.push(segment));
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
    extract_internal(path, ocr_enabled, emit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_only_text_layer_is_not_mistaken_for_selectable_text() {
        let doc = Document::new();
        let mut out = String::new();
        let mut saw_text = false;
        extract_fallback_stream(
            &doc,
            b"BT /F1 12 Tf 72 700 Td [( )] TJ ET",
            None,
            0,
            &mut out,
            &mut saw_text,
        );
        assert!(!saw_text);
        assert!(out.trim().is_empty());
    }

    #[test]
    fn tolerant_scanner_recovers_text_after_inline_image() {
        let doc = Document::new();
        let mut out = String::new();
        let mut saw_text = false;
        let data = b"q BI /W 1 /H 1 /BPC 8 /CS /G ID \x00\x01 EI Q \
                     BT /F1 12 Tf 72 700 Td [(Invoice ) -20 (total: $42.00)] TJ ET";
        fallback_scan_ops(&doc, data, None, 0, &mut out, &mut saw_text);
        assert!(saw_text);
        assert!(out.contains("Invoice total: $42.00"), "{out:?}");
    }

    #[test]
    fn tolerant_scanner_decodes_hex_strings_and_literal_escapes() {
        let doc = Document::new();
        let mut out = String::new();
        let mut saw_text = false;
        let data = b"BT <546f74616c3a202434322e3030> Tj (\\(net\\)) Tj ET";
        fallback_scan_ops(&doc, data, None, 0, &mut out, &mut saw_text);
        assert!(saw_text);
        assert!(out.contains("Total: $42.00"), "{out:?}");
        assert!(out.contains("(net)"), "{out:?}");
    }
}
