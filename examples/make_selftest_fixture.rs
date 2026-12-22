//! Generates a scanned-image-style PDF (no text layer) for CI to run the
//! packaged app's `--selftest` flag against, proving the OCR fallback works
//! inside the genuinely packaged build.
//!
//! Usage: cargo run --example make_selftest_fixture -- <output.pdf>

use std::env;
use std::fs;
use std::path::Path;

use image::{Rgb, RgbImage};

const TEXT: &str = "Reimbursement due: $2,345.00";
const WIDTH: u32 = 1700;
const HEIGHT: u32 = 2200;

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

fn draw_text(font: Option<fontdue::Font>, px: f32) -> RgbImage {
    let mut img = RgbImage::from_pixel(WIDTH, HEIGHT, Rgb([255, 255, 255]));
    if let Some(font) = font {
        let mut cursor_x = 100f32;
        let baseline_y = 100f32 + px;
        for ch in TEXT.chars() {
            let (metrics, bitmap) = font.rasterize(ch, px);
            let gx = cursor_x.round() as i32 + metrics.xmin;
            let gy = baseline_y.round() as i32 - metrics.height as i32 - metrics.ymin;
            for row in 0..metrics.height {
                for col in 0..metrics.width {
                    let coverage = bitmap[row * metrics.width + col];
                    if coverage == 0 {
                        continue;
                    }
                    let x = gx + col as i32;
                    let y = gy + row as i32;
                    if x >= 0 && y >= 0 && (x as u32) < WIDTH && (y as u32) < HEIGHT {
                        let v = 255 - coverage;
                        img.put_pixel(x as u32, y as u32, Rgb([v, v, v]));
                    }
                }
            }
            cursor_x += metrics.advance_width;
        }
    }
    img
}

struct PdfBuilder {
    objects: Vec<Vec<u8>>,
}

impl PdfBuilder {
    fn new() -> Self {
        Self {
            objects: Vec::new(),
        }
    }

    fn add(&mut self, body: impl Into<Vec<u8>>) -> usize {
        self.objects.push(body.into());
        self.objects.len()
    }

    fn add_stream(&mut self, dict: &str, data: &[u8]) -> usize {
        let mut body = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\nendstream");
        self.add(body)
    }

    fn finish(self, root: usize) -> Vec<u8> {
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
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root {root} 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                self.objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }
}

fn make_scanned_pdf(pdf_path: &Path) {
    let img = draw_text(load_font(), 60.0);
    let mut jpeg = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95);
    encoder.encode_image(&img).expect("encode JPEG");

    let mut pdf = PdfBuilder::new();
    let catalog = pdf.add("<< /Type /Catalog /Pages 2 0 R >>");
    let _pages = pdf.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    let _page = pdf.add(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /XObject << /Im0 5 0 R >> >> /Contents 4 0 R >>",
    );
    pdf.add_stream("", b"q 612 0 0 792 0 0 cm /Im0 Do Q");
    let image_dict = format!(
        "/Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode",
        img.width(),
        img.height()
    );
    pdf.add_stream(&image_dict, &jpeg);
    fs::write(pdf_path, pdf.finish(catalog)).expect("write PDF");
}

fn main() {
    let Some(output) = env::args().nth(1) else {
        eprintln!("usage: make_selftest_fixture <output.pdf>");
        std::process::exit(2);
    };
    make_scanned_pdf(Path::new(&output));
}
