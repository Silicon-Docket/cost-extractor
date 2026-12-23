#![allow(dead_code)]

use std::fs::{self, File};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use calamine::{Data, Range, Reader, open_workbook_auto};
use image::{Rgb, RgbImage};
use zip::write::SimpleFileOptions;

pub fn temp_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("cx_test_")
        .tempdir()
        .unwrap()
}

pub fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Builds a minimal but valid .docx with the given body paragraphs and an
/// optional single table.
pub fn write_docx_file(path: &Path, paragraphs: &[&str], table: Option<&[&[&str]]>) {
    let mut body = String::new();
    for p in paragraphs {
        body.push_str(&format!(
            "<w:p><w:r><w:t>{}</w:t></w:r></w:p>",
            xml_escape(p)
        ));
    }
    if let Some(rows) = table {
        body.push_str("<w:tbl>");
        for row in rows {
            body.push_str("<w:tr>");
            for cell in *row {
                body.push_str(&format!(
                    "<w:tc><w:p><w:r><w:t>{}</w:t></w:r></w:p></w:tc>",
                    xml_escape(cell)
                ));
            }
            body.push_str("</w:tr>");
        }
        body.push_str("</w:tbl>");
    }
    let document_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}</w:body></w:document>"#
    );
    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
    let rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;

    let file = File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, content) in [
        ("[Content_Types].xml", content_types),
        ("_rels/.rels", rels),
        ("word/document.xml", document_xml.as_str()),
    ] {
        zip.start_file(name, opts).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

pub fn simple_docx(dir: &Path) -> PathBuf {
    let path = dir.join("simple.docx");
    write_docx_file(
        &path,
        &[
            "Invoice total: $1,234.56 due on receipt.",
            "No money mentioned here.",
        ],
        Some(&[&["Item", "$500"]]),
    );
    path
}

pub fn docx_with_text(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    write_docx_file(&path, &[text], None);
    path
}

pub fn corrupt_docx(dir: &Path) -> PathBuf {
    let path = dir.join("corrupt.docx");
    fs::write(&path, b"not a real docx file, just garbage bytes").unwrap();
    path
}

pub fn password_protected_docx(dir: &Path) -> PathBuf {
    let path = dir.join("protected.docx");
    let mut bytes = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    bytes.extend_from_slice(&[0u8; 64]);
    fs::write(&path, bytes).unwrap();
    path
}

pub struct PdfBuilder {
    objects: Vec<Vec<u8>>,
}

impl PdfBuilder {
    pub fn new() -> Self {
        Self {
            objects: Vec::new(),
        }
    }

    /// Adds an object and returns its 1-based object number.
    pub fn add(&mut self, body: impl Into<Vec<u8>>) -> usize {
        self.objects.push(body.into());
        self.objects.len()
    }

    pub fn add_stream(&mut self, dict: &str, data: &[u8]) -> usize {
        let mut body = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\nendstream");
        self.add(body)
    }

    pub fn finish(self, root: usize, encrypt: Option<usize>) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
        let mut offsets = vec![0usize; self.objects.len() + 1];
        for (i, obj) in self.objects.iter().enumerate() {
            let num = i + 1;
            offsets[num] = out.len();
            out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            out.extend_from_slice(obj);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref_offset = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", self.objects.len() + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for offset in offsets.iter().skip(1) {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        let trailer_dict = match encrypt {
            Some(enc) => format!(
                "<< /Size {} /Root {root} 0 R /Encrypt {enc} 0 R >>",
                self.objects.len() + 1
            ),
            None => format!("<< /Size {} /Root {root} 0 R >>", self.objects.len() + 1),
        };
        out.extend_from_slice(
            format!("trailer\n{trailer_dict}\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes(),
        );
        out
    }
}

pub fn text_pdf(dir: &Path) -> PathBuf {
    let mut pdf = PdfBuilder::new();
    let catalog = pdf.add("<< /Type /Catalog /Pages 2 0 R >>");
    let _pages = pdf.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    let _page = pdf.add(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
    );
    let _font = pdf
        .add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    let content = b"BT /F1 12 Tf 72 700 Td (Invoice total: $1,234.56 due on receipt.) Tj 0 -20 Td (No money mentioned on this line.) Tj ET";
    let _contents = pdf.add_stream("", content);
    let bytes = pdf.finish(catalog, None);
    let path = dir.join("text.pdf");
    fs::write(&path, bytes).unwrap();
    path
}

/// A text PDF whose page lacks `/MediaBox`; `pdf-extract` panics on it,
/// exercising the fallback text extractor and the "do not OCR pages with a
/// selectable text layer" path.
pub fn text_pdf_without_mediabox(dir: &Path) -> PathBuf {
    let mut pdf = PdfBuilder::new();
    let catalog = pdf.add("<< /Type /Catalog /Pages 2 0 R >>");
    let _pages = pdf.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    let _page = pdf.add(
        "<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
    );
    let _font = pdf
        .add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    let content = b"BT /F1 12 Tf 72 700 Td (Invoice total: $1,234.56 due) Tj ET";
    let _contents = pdf.add_stream("", content);
    let bytes = pdf.finish(catalog, None);
    let path = dir.join("text_fallback.pdf");
    fs::write(&path, bytes).unwrap();
    path
}

pub fn password_protected_pdf(dir: &Path) -> PathBuf {
    let mut pdf = PdfBuilder::new();
    let catalog = pdf.add("<< /Type /Catalog /Pages 2 0 R >>");
    let _pages = pdf.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    let _page = pdf.add(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
    );
    let _font = pdf
        .add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    let content = b"BT /F1 12 Tf 72 700 Td (Secret total: $999.00) Tj ET";
    pdf.add_stream("", content);
    let hex40 = "0102030405060708090A0B0C0D0E0F101112131415161718191A1B1C1D1E1F20";
    let hex32 = "0102030405060708090A0B0C0D0E0F101112131415161718191A1B1C1D1E1F";
    let encrypt = pdf.add(format!(
        "<< /Filter /Standard /V 1 /R 2 /O <{hex40}> /U <{hex32}> /P -4 >>"
    ));
    let bytes = pdf.finish(catalog, Some(encrypt));
    let path = dir.join("protected.pdf");
    fs::write(&path, bytes).unwrap();
    path
}

fn load_font() -> Option<fontdue::Font> {
    let candidates = [
        r"C:\Windows\Fonts\arial.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "/Library/Fonts/Arial.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    ];
    for candidate in candidates {
        if let Ok(bytes) = fs::read(candidate) {
            if let Ok(font) =
                fontdue::Font::from_bytes(bytes.as_slice(), fontdue::FontSettings::default())
            {
                return Some(font);
            }
        }
    }
    None
}

/// Small 5x7 block font fallback used only if no system font is available.
const BLOCK_FONT: [[u8; 5]; 39] = [
    [0x0E, 0x11, 0x13, 0x15, 0x0E], // 0
    [0x04, 0x0C, 0x04, 0x04, 0x0E], // 1
    [0x0E, 0x11, 0x01, 0x02, 0x1F], // 2
    [0x1F, 0x02, 0x04, 0x02, 0x1F], // 3
    [0x02, 0x06, 0x0A, 0x1F, 0x02], // 4
    [0x1F, 0x10, 0x1E, 0x01, 0x1E], // 5
    [0x06, 0x08, 0x1E, 0x11, 0x0E], // 6
    [0x1F, 0x01, 0x02, 0x04, 0x04], // 7
    [0x0E, 0x11, 0x0E, 0x11, 0x0E], // 8
    [0x0E, 0x11, 0x0F, 0x01, 0x0E], // 9
    [0x0E, 0x11, 0x1F, 0x11, 0x11], // A
    [0x1E, 0x11, 0x1E, 0x11, 0x1E], // B
    [0x0E, 0x11, 0x10, 0x11, 0x0E], // C
    [0x1E, 0x11, 0x11, 0x11, 0x1E], // D
    [0x1F, 0x10, 0x1E, 0x10, 0x1F], // E
    [0x1F, 0x10, 0x1E, 0x10, 0x10], // F
    [0x0E, 0x10, 0x17, 0x11, 0x0E], // G
    [0x11, 0x11, 0x1F, 0x11, 0x11], // H
    [0x0E, 0x04, 0x04, 0x04, 0x0E], // I
    [0x07, 0x02, 0x02, 0x12, 0x0C], // J
    [0x11, 0x12, 0x1C, 0x12, 0x11], // K
    [0x10, 0x10, 0x10, 0x10, 0x1F], // L
    [0x11, 0x1B, 0x15, 0x11, 0x11], // M
    [0x11, 0x19, 0x15, 0x13, 0x11], // N
    [0x0E, 0x11, 0x11, 0x11, 0x0E], // O
    [0x1E, 0x11, 0x1E, 0x10, 0x10], // P
    [0x0E, 0x11, 0x11, 0x15, 0x0E], // Q
    [0x1E, 0x11, 0x1E, 0x14, 0x11], // R
    [0x0F, 0x10, 0x0E, 0x01, 0x1E], // S
    [0x1F, 0x04, 0x04, 0x04, 0x04], // T
    [0x11, 0x11, 0x11, 0x11, 0x0E], // U
    [0x11, 0x11, 0x11, 0x0A, 0x04], // V
    [0x11, 0x11, 0x15, 0x15, 0x0A], // W
    [0x11, 0x0A, 0x04, 0x0A, 0x11], // X
    [0x11, 0x0A, 0x04, 0x04, 0x04], // Y
    [0x1F, 0x02, 0x04, 0x08, 0x1F], // Z
    [0, 0, 0, 0, 0],                // to fill, unused letters handled below
    [0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0],
];

fn block_glyph(c: char) -> Option<[u8; 5]> {
    match c {
        '0'..='9' => Some(BLOCK_FONT[c as usize - '0' as usize]),
        'A'..='Z' => Some(BLOCK_FONT[c as usize - 'A' as usize + 10]),
        'a'..='z' => Some(BLOCK_FONT[c as usize - 'a' as usize + 10]),
        _ => None,
    }
}

pub fn draw_text_image(width: u32, height: u32, text: &str, x: i32, y: i32, px: f32) -> RgbImage {
    let mut img = RgbImage::from_pixel(width, height, Rgb([255, 255, 255]));
    if let Some(font) = load_font() {
        let mut cursor_x = x as f32;
        let baseline_y = y as f32 + px;
        for ch in text.chars() {
            let (metrics, bitmap) = font.rasterize(ch, px);
            let gx = cursor_x.round() as i32 + metrics.xmin;
            let gy = baseline_y.round() as i32 - metrics.height as i32 - metrics.ymin;
            for row in 0..metrics.height {
                for col in 0..metrics.width {
                    let coverage = bitmap[row * metrics.width + col];
                    if coverage == 0 {
                        continue;
                    }
                    let px_x = gx + col as i32;
                    let px_y = gy + row as i32;
                    if px_x >= 0 && px_y >= 0 && (px_x as u32) < width && (px_y as u32) < height {
                        let p = img.get_pixel_mut(px_x as u32, px_y as u32);
                        let v = 255 - coverage;
                        *p = Rgb([v, v, v]);
                    }
                }
            }
            cursor_x += metrics.advance_width;
        }
        return img;
    }

    // Block-font fallback
    let scale = ((px / 7.0).round() as i32).max(2);
    let mut cursor_x = x;
    for ch in text.chars() {
        if ch == ' ' {
            cursor_x += scale * 4;
            continue;
        }
        if let Some(glyph) = block_glyph(ch) {
            for (row, bits) in glyph.iter().enumerate() {
                for col in 0..5 {
                    if (bits >> (4 - col)) & 1 == 1 {
                        for dy in 0..scale {
                            for dx in 0..scale {
                                let px_x = cursor_x + col as i32 * scale + dx;
                                let px_y = y + row as i32 * scale + dy;
                                if px_x >= 0
                                    && px_y >= 0
                                    && (px_x as u32) < width
                                    && (px_y as u32) < height
                                {
                                    img.put_pixel(px_x as u32, px_y as u32, Rgb([0, 0, 0]));
                                }
                            }
                        }
                    }
                }
            }
        }
        cursor_x += scale * 6;
    }
    img
}

pub fn scan_image(dir: &Path) -> PathBuf {
    let img = draw_text_image(1700, 600, "Reimbursement due: $2,345.00", 100, 100, 48.0);
    let path = dir.join("receipt.png");
    img.save(&path).unwrap();
    path
}

pub fn blank_image(dir: &Path) -> PathBuf {
    let path = dir.join("blank.png");
    RgbImage::from_pixel(400, 200, Rgb([255, 255, 255]))
        .save(&path)
        .unwrap();
    path
}

pub fn corrupt_image(dir: &Path) -> PathBuf {
    let path = dir.join("broken.png");
    fs::write(&path, b"not a real png, just garbage bytes").unwrap();
    path
}

pub fn scanned_image_pdf(dir: &Path) -> PathBuf {
    scanned_image_pdf_pages(dir, 1)
}

pub fn scanned_image_pdf_pages(dir: &Path, pages: usize) -> PathBuf {
    let img = draw_text_image(1700, 2200, "Reimbursement due: $2,345.00", 100, 100, 60.0);
    let mut jpeg = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95);
    encoder.encode_image(&img).unwrap();

    let mut pdf = PdfBuilder::new();
    let catalog = pdf.add("<< /Type /Catalog /Pages 2 0 R >>");
    let _pages_placeholder = pdf.add("PAGES_PLACEHOLDER");
    for _ in 0..pages {
        pdf.add("PAGE_PLACEHOLDER");
    }
    let content_ids: Vec<usize> = (0..pages)
        .map(|_| pdf.add_stream("", b"q 612 0 0 792 0 0 cm /Im0 Do Q"))
        .collect();
    let img_dict = format!(
        "/Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode",
        img.width(),
        img.height()
    );
    let image_id = pdf.add_stream(&img_dict, &jpeg);

    let page_ids: Vec<usize> = (3..3 + pages).collect();
    let kids = page_ids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    pdf.objects[1] = format!("<< /Type /Pages /Kids [{kids}] /Count {pages} >>").into_bytes();
    for (i, page_id) in page_ids.iter().enumerate() {
        pdf.objects[*page_id - 1] = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /XObject << /Im0 {image_id} 0 R >> >> /Contents {} 0 R >>",
            content_ids[i]
        )
        .into_bytes();
    }
    let bytes = pdf.finish(catalog, None);
    let path = if pages == 1 {
        dir.join("scanned.pdf")
    } else {
        dir.join(format!("scanned_{pages}.pdf"))
    };
    fs::write(&path, bytes).unwrap();
    path
}

pub fn make_zip(zip_path: &Path, members: &[(&str, &[u8])]) {
    let file = File::create(zip_path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, content) in members {
        zip.start_file(*name, opts).unwrap();
        zip.write_all(content).unwrap();
    }
    zip.finish().unwrap();
}

pub fn tesseract_available() -> bool {
    cost_extractor::ocr_setup::is_tesseract_available()
        || std::process::Command::new(cost_extractor::ocr_setup::get_tesseract_executable_name())
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
}

/// Returns true when OCR can actually run (vendored binary or one on PATH).
pub fn skip_if_no_tesseract() -> bool {
    if tesseract_available() {
        return false;
    }
    eprintln!("skipping OCR-dependent test: vendored tesseract/ not populated");
    true
}

// ---- xlsx inspection helpers (calamine) ----

pub fn open_sheets(path: &Path) -> calamine::Sheets<std::io::BufReader<File>> {
    open_workbook_auto(path).unwrap()
}

pub fn sheet_names(path: &Path) -> Vec<String> {
    let wb = open_sheets(path);
    wb.sheet_names().to_vec()
}

pub fn sheet_range(path: &Path, name: &str) -> Range<Data> {
    let mut wb = open_sheets(path);
    wb.worksheet_range(name).unwrap()
}

pub fn data_string(data: &Data) -> Option<String> {
    match data {
        Data::Empty => None,
        Data::String(s) => Some(s.clone()),
        Data::Float(f) => Some(format!("{f}")),
        Data::Int(i) => Some(format!("{i}")),
        Data::Bool(b) => Some(format!("{b}")),
        Data::DateTime(d) => Some(format!("{d:?}")),
        Data::DateTimeIso(s) => Some(s.clone()),
        Data::DurationIso(s) => Some(s.clone()),
        Data::Error(e) => Some(format!("{e:?}")),
    }
}

pub fn cell_value(range: &Range<Data>, row: usize, col: usize) -> Option<Data> {
    range
        .get((row, col))
        .cloned()
        .filter(|d| !matches!(d, Data::Empty))
}

pub fn cell_string(range: &Range<Data>, row: usize, col: usize) -> Option<String> {
    cell_value(range, row, col).and_then(|d| data_string(&d))
}

pub fn cell_f64(range: &Range<Data>, row: usize, col: usize) -> Option<f64> {
    match cell_value(range, row, col)? {
        Data::Float(f) => Some(f),
        Data::Int(i) => Some(i as f64),
        _ => None,
    }
}

pub fn header_index(header: &[String], name: &str) -> usize {
    header
        .iter()
        .position(|h| h == name)
        .unwrap_or_else(|| panic!("missing header {name:?} in {header:?}"))
}

pub fn row_strings(range: &Range<Data>, row: usize) -> Vec<Option<String>> {
    (0..range.width())
        .map(|col| cell_string(range, row, col))
        .collect()
}

pub fn row_header_strings(range: &Range<Data>) -> Vec<String> {
    (0..range.width())
        .map(|col| cell_string(range, 0, col).unwrap_or_default())
        .collect()
}

/// A convenience for quick xlsx checks in tests that do not need a file
/// on disk (still writes to a temp file to exercise the real serializer).
pub fn workbook_to_path(
    result: &cost_extractor::pipeline::PipelineResult,
    category_rules: Option<&[cost_extractor::category_rules::CategoryRule]>,
    date_rules: Option<&[cost_extractor::date_rules::DateRule]>,
) -> (tempfile::TempDir, PathBuf) {
    let dir = temp_dir();
    let path = dir.path().join("report.xlsx");
    let mut wb =
        cost_extractor::report::build_workbook(result, category_rules, date_rules).unwrap();
    cost_extractor::report::save_workbook(&mut wb, &path).unwrap();
    (dir, path)
}

pub fn png_bytes(width: u32, height: u32) -> Vec<u8> {
    let img = RgbImage::from_pixel(width, height, Rgb([255, 255, 255]));
    let mut buf = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut buf, image::ImageFormat::Png)
        .unwrap();
    buf.into_inner()
}
