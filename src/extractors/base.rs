//! Shared contract every extractor (docx, pdf, image, ...) produces.

use std::fmt;
use std::rc::Rc;

use image::RgbImage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    OkWithWarnings,
    Error,
    Skipped,
}

impl Status {
    pub fn as_str(&self) -> &'static str {
        match self {
            Status::Ok => "OK",
            Status::OkWithWarnings => "OK_WITH_WARNINGS",
            Status::Error => "ERROR",
            Status::Skipped => "SKIPPED",
        }
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether text was read directly from a text layer or recognised from pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Provenance {
    #[default]
    Text,
    Ocr,
}

impl Provenance {
    pub fn as_str(&self) -> &'static str {
        match self {
            Provenance::Text => "text",
            Provenance::Ocr => "ocr",
        }
    }
}

impl fmt::Display for Provenance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A rectangle in rendered-bitmap pixel space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BoundingBox {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl BoundingBox {
    pub fn new(left: i32, top: i32, width: i32, height: i32) -> Self {
        Self {
            left,
            top,
            width,
            height,
        }
    }

    pub fn right(&self) -> i32 {
        self.left + self.width
    }

    pub fn bottom(&self) -> i32 {
        self.top + self.height
    }

    pub fn union(&self, other: &BoundingBox) -> BoundingBox {
        let left = self.left.min(other.left);
        let top = self.top.min(other.top);
        BoundingBox {
            left,
            top,
            width: self.right().max(other.right()) - left,
            height: self.bottom().max(other.bottom()) - top,
        }
    }
}

/// One OCR-recognised word, tied to where it sat and how sure OCR was.
#[derive(Debug, Clone, PartialEq)]
pub struct PositionedToken {
    pub text: String,
    pub start: usize,
    pub end: usize,
    pub bbox: BoundingBox,
    /// Tesseract's 0-100 scale.
    pub confidence: f64,
}

/// Where a span of text physically came from, and how much to trust it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpanEvidence {
    pub bbox: BoundingBox,
    pub confidence: f64,
}

pub type PageImageFactory = Rc<dyn Fn() -> Result<RgbImage, String>>;

pub struct TextSegment {
    pub text: String,
    pub location: String,
    pub provenance: Provenance,
    pub tokens: Vec<PositionedToken>,
    /// Bitmap pixels per PDF point at the scale the page was rendered for OCR.
    pub render_scale: Option<f64>,
    /// Reproduces the exact bitmap the token boxes index into, on demand.
    pub page_image: Option<PageImageFactory>,
}

impl TextSegment {
    pub fn new(text: impl Into<String>, location: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            location: location.into(),
            provenance: Provenance::Text,
            tokens: Vec::new(),
            render_scale: None,
            page_image: None,
        }
    }
}

impl fmt::Debug for TextSegment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextSegment")
            .field("text", &self.text)
            .field("location", &self.location)
            .field("provenance", &self.provenance)
            .field("tokens", &self.tokens)
            .field("render_scale", &self.render_scale)
            .field("has_page_image", &self.page_image.is_some())
            .finish()
    }
}

/// Maps a character span onto the OCR tokens that produced it.
///
/// Returns the union of their boxes and the *worst* confidence among them.
/// Returns None when the segment carries no tokens or when the span touches
/// none, which is meaningfully different from a confidence of zero.
pub fn evidence_for_span(segment: &TextSegment, start: usize, end: usize) -> Option<SpanEvidence> {
    let overlapping: Vec<&PositionedToken> = segment
        .tokens
        .iter()
        .filter(|t| t.start < end && start < t.end)
        .collect();
    if overlapping.is_empty() {
        return None;
    }

    let mut bbox = overlapping[0].bbox;
    for token in &overlapping[1..] {
        bbox = bbox.union(&token.bbox);
    }
    let confidence = overlapping
        .iter()
        .map(|t| t.confidence)
        .fold(f64::INFINITY, f64::min);
    Some(SpanEvidence { bbox, confidence })
}

#[derive(Debug)]
pub struct ExtractionResult {
    pub status: Status,
    pub segments: Vec<TextSegment>,
    pub error_message: Option<String>,
}

impl ExtractionResult {
    pub fn ok() -> Self {
        Self {
            status: Status::Ok,
            segments: Vec::new(),
            error_message: None,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            status: Status::Error,
            segments: Vec::new(),
            error_message: Some(message.into()),
        }
    }
}
