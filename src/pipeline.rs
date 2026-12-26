//! Orchestrates ingestion -> extraction -> money parsing -> aggregation.

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use chrono::NaiveDate;
use image::{DynamicImage, ImageFormat, RgbImage};
use rust_decimal::Decimal;

use crate::extractors::base::Provenance;
use crate::extractors::base::{
    BoundingBox, ExtractionResult, SpanEvidence, Status, evidence_for_span,
};
use crate::extractors::{docx_extractor, image_extractor, pdf_extractor};
use crate::ingestion::{DiscoveredFile, TempWorkspace, discover_files, is_image_suffix};
use crate::money_parser::{MoneyFormatRule, find_money_matches};
use crate::revisions::{Revision, latest_value};

/// Tesseract's confidence scale is 0-100. 60 is a starting point, not a
/// validated cutoff. Printed text routinely scores 90+; genuinely doubtful
/// readings sit well below this.
pub const LOW_CONFIDENCE_THRESHOLD: f64 = 60.0;

#[derive(Debug, Clone)]
pub struct MatchRecord {
    pub display_name: String,
    pub location: String,
    pub raw_text: String,
    pub rule_id: String,
    pub value: Decimal,
    pub provenance: Provenance,
    /// None means nothing was guessed (a text layer was read directly), which
    /// is different from a confidence of zero.
    pub confidence: Option<f64>,
    pub bbox: Option<BoundingBox>,
    pub render_scale: Option<f64>,
    pub crop_png: Option<Vec<u8>>,
    pub value_revisions: Vec<Revision<Decimal>>,
    /// The specific text line this amount was found on.
    pub line_text: String,
    pub category_revisions: Vec<Revision<Option<String>>>,
    /// This match's character offset within its DocumentResult's full_text.
    pub doc_offset: usize,
    pub spend_date_revisions: Vec<Revision<Option<NaiveDate>>>,
}

impl MatchRecord {
    pub fn new(
        display_name: impl Into<String>,
        location: impl Into<String>,
        raw_text: impl Into<String>,
        rule_id: impl Into<String>,
        value: Decimal,
    ) -> Self {
        Self {
            display_name: display_name.into(),
            location: location.into(),
            raw_text: raw_text.into(),
            rule_id: rule_id.into(),
            value,
            provenance: Provenance::Text,
            confidence: None,
            bbox: None,
            render_scale: None,
            crop_png: None,
            value_revisions: Vec::new(),
            line_text: String::new(),
            category_revisions: Vec::new(),
            doc_offset: 0,
            spend_date_revisions: Vec::new(),
        }
    }

    pub fn value_reviewed(&self) -> bool {
        !self.value_revisions.is_empty()
    }

    pub fn effective_value(&self) -> Decimal {
        latest_value(&self.value_revisions, self.value)
    }

    pub fn value_needs_review(&self) -> bool {
        if self.value_reviewed() || self.confidence.is_none() {
            return false;
        }
        self.confidence.unwrap_or(100.0) < LOW_CONFIDENCE_THRESHOLD
    }

    pub fn category_reviewed(&self) -> bool {
        !self.category_revisions.is_empty()
    }

    pub fn effective_category(&self) -> Option<String> {
        if self.category_revisions.is_empty() {
            None
        } else {
            self.category_revisions.last().unwrap().value.clone()
        }
    }

    pub fn spend_date_reviewed(&self) -> bool {
        !self.spend_date_revisions.is_empty()
    }

    pub fn effective_spend_date(&self) -> Option<NaiveDate> {
        self.spend_date_revisions.last().and_then(|r| r.value)
    }
}

#[derive(Debug, Clone)]
pub struct DocumentResult {
    pub display_name: String,
    pub status: Status,
    pub message: Option<String>,
    pub matches: Vec<MatchRecord>,
    pub subtotal: Decimal,
    /// All of this document's segments' text, concatenated with "\n\n".
    pub full_text: String,
}

impl DocumentResult {
    pub fn new(display_name: impl Into<String>, status: Status) -> Self {
        Self {
            display_name: display_name.into(),
            status,
            message: None,
            matches: Vec::new(),
            subtotal: Decimal::ZERO,
            full_text: String::new(),
        }
    }

    pub fn needs_review(&self) -> bool {
        self.matches.iter().any(|m| m.value_needs_review())
    }

    pub fn effective_subtotal(&self) -> Decimal {
        self.matches
            .iter()
            .fold(Decimal::ZERO, |acc, m| acc + m.effective_value())
    }
}

#[derive(Debug, Clone)]
pub struct PipelineResult {
    pub documents: Vec<DocumentResult>,
    /// Everything, exactly as read before corrections.
    pub grand_total: Decimal,
}

impl PipelineResult {
    pub fn from_documents(documents: Vec<DocumentResult>) -> Self {
        let grand_total = documents
            .iter()
            .fold(Decimal::ZERO, |acc, doc| acc + doc.subtotal);
        Self {
            documents,
            grand_total,
        }
    }

    pub fn review_total(&self) -> Decimal {
        self.documents
            .iter()
            .flat_map(|doc| doc.matches.iter())
            .filter(|m| m.value_needs_review())
            .fold(Decimal::ZERO, |acc, m| acc + m.effective_value())
    }

    pub fn effective_grand_total(&self) -> Decimal {
        self.documents
            .iter()
            .fold(Decimal::ZERO, |acc, doc| acc + doc.effective_subtotal())
    }

    /// The part of the total nobody has flagged as doubtful.
    pub fn confident_total(&self) -> Decimal {
        self.effective_grand_total() - self.review_total()
    }

    pub fn unreviewed_ocr_count(&self) -> usize {
        self.documents
            .iter()
            .flat_map(|doc| doc.matches.iter())
            .filter(|m| m.provenance == Provenance::Ocr && !m.value_reviewed())
            .count()
    }

    pub fn uncategorized_count(&self) -> usize {
        self.documents
            .iter()
            .flat_map(|doc| doc.matches.iter())
            .filter(|m| !m.category_reviewed())
            .count()
    }

    pub fn unreviewed_date_count(&self) -> usize {
        self.documents
            .iter()
            .flat_map(|doc| doc.matches.iter())
            .filter(|m| !m.spend_date_reviewed())
            .count()
    }
}

/// Pixels of surrounding page kept around a crop.
const CROP_MARGIN: i32 = 14;

fn crop_png(page: Option<&RgbImage>, bbox: Option<BoundingBox>) -> Option<Vec<u8>> {
    let page = page?;
    let bbox = bbox?;
    let page_w = page.width() as i32;
    let page_h = page.height() as i32;
    let x0 = (bbox.left - CROP_MARGIN).max(0).min(page_w);
    let y0 = (bbox.top - CROP_MARGIN).max(0).min(page_h);
    let x1 = (bbox.right() + CROP_MARGIN).min(page_w);
    let y1 = (bbox.bottom() + CROP_MARGIN).min(page_h);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let crop = image::imageops::crop_imm(
        page,
        x0 as u32,
        y0 as u32,
        (x1 - x0) as u32,
        (y1 - y0) as u32,
    )
    .to_image();
    let mut buffer = Vec::new();
    let mut cursor = Cursor::new(&mut buffer);
    DynamicImage::ImageRgb8(crop)
        .write_to(&mut cursor, ImageFormat::Png)
        .ok()?;
    Some(buffer)
}

/// The single line of `text` that offset `start` falls in.
pub fn line_bounds(text: &str, start: usize) -> (usize, usize) {
    let start = start.min(text.len());
    let line_start = text[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = text[start..]
        .find('\n')
        .map(|i| start + i)
        .unwrap_or(text.len());
    (line_start, line_end)
}

pub fn line_containing(text: &str, start: usize) -> &str {
    let (line_start, line_end) = line_bounds(text, start);
    &text[line_start..line_end]
}

fn extract_for(path: &std::path::Path, suffix: &str, ocr_enabled: bool) -> ExtractionResult {
    if suffix == ".docx" {
        return docx_extractor::extract(path);
    }
    if is_image_suffix(suffix) {
        return image_extractor::extract(path, ocr_enabled);
    }
    ExtractionResult::error(format!("unsupported file type: {suffix}"))
}

struct DocumentAccumulator<'a> {
    display_name: &'a str,
    rules: &'a [MoneyFormatRule],
    matches: Vec<MatchRecord>,
    doc_cursor: usize,
    full_text_parts: Vec<String>,
}

impl<'a> DocumentAccumulator<'a> {
    fn new(display_name: &'a str, rules: &'a [MoneyFormatRule]) -> Self {
        Self {
            display_name,
            rules,
            matches: Vec::new(),
            doc_cursor: 0,
            full_text_parts: Vec::new(),
        }
    }

    fn push_segment(&mut self, segment: crate::extractors::base::TextSegment) {
        let found = find_money_matches(&segment.text, self.rules);
        let evidences: Vec<Option<SpanEvidence>> = found
            .iter()
            .map(|m| evidence_for_span(&segment, m.start, m.end))
            .collect();

        // Render the page at most once per segment, and only if something on
        // it actually needs a picture.
        let page = match segment.page_image.as_ref() {
            Some(make_page) if evidences.iter().any(|e| e.is_some()) => make_page().ok(),
            _ => None,
        };

        // Matches are sorted by start offset, so consecutive matches on the
        // same line reuse the already-located bounds instead of rescanning
        // the segment text backwards and forwards per match.
        let mut cached_line: Option<(usize, usize)> = None;
        for (m, evidence) in found.into_iter().zip(evidences) {
            let bbox = evidence.map(|e| e.bbox);
            let crop = if let Some(e) = evidence {
                crop_png(page.as_ref(), Some(e.bbox))
            } else {
                None
            };
            let (line_start, line_end) = match cached_line {
                Some((start, end)) if m.start >= start && m.start < end => (start, end),
                _ => {
                    let bounds = line_bounds(&segment.text, m.start);
                    cached_line = Some(bounds);
                    bounds
                }
            };
            let mut record = MatchRecord::new(
                self.display_name.to_string(),
                segment.location.clone(),
                m.raw_text,
                m.rule_id,
                m.value,
            );
            record.provenance = segment.provenance;
            record.confidence = evidence.map(|e| e.confidence);
            record.bbox = bbox;
            record.render_scale = segment.render_scale;
            record.crop_png = crop;
            record.line_text = segment.text[line_start..line_end].to_string();
            record.doc_offset = self.doc_cursor + m.start;
            self.matches.push(record);
        }

        let text_length = segment.text.len();
        self.full_text_parts.push(segment.text);
        self.doc_cursor += text_length + 2;
    }

    fn finish(self, status: Status, message: Option<String>) -> DocumentResult {
        let subtotal = self
            .matches
            .iter()
            .fold(Decimal::ZERO, |acc, m| acc + m.value);
        DocumentResult {
            display_name: self.display_name.to_string(),
            status,
            message,
            matches: self.matches,
            subtotal,
            full_text: self.full_text_parts.join("\n\n"),
        }
    }
}

fn error_document(display_name: &str, message: Option<String>) -> DocumentResult {
    DocumentResult {
        display_name: display_name.to_string(),
        status: Status::Error,
        message,
        matches: Vec::new(),
        subtotal: Decimal::ZERO,
        full_text: String::new(),
    }
}

pub fn process_extraction(
    discovered: &DiscoveredFile,
    rules: &[MoneyFormatRule],
    extraction: ExtractionResult,
) -> DocumentResult {
    if extraction.status == Status::Error {
        return error_document(&discovered.display_name, extraction.error_message);
    }

    let mut accumulator = DocumentAccumulator::new(&discovered.display_name, rules);
    for segment in extraction.segments {
        accumulator.push_segment(segment);
    }
    accumulator.finish(extraction.status, extraction.error_message)
}

pub fn process_single_file(
    discovered: &DiscoveredFile,
    rules: &[MoneyFormatRule],
    ocr_enabled: bool,
) -> DocumentResult {
    if let Some(status) = discovered.status {
        return DocumentResult {
            display_name: discovered.display_name.clone(),
            status,
            message: discovered.message.clone(),
            matches: Vec::new(),
            subtotal: Decimal::ZERO,
            full_text: String::new(),
        };
    }

    let Some(path) = &discovered.path else {
        return error_document(
            &discovered.display_name,
            Some(format!("missing file path for {}", discovered.display_name)),
        );
    };

    if discovered.suffix == ".pdf" {
        let mut accumulator = DocumentAccumulator::new(&discovered.display_name, rules);
        let (status, message) =
            pdf_extractor::extract_streaming(path, ocr_enabled, &mut |segment| {
                accumulator.push_segment(segment)
            });
        if status == Status::Error {
            return error_document(&discovered.display_name, message);
        }
        return accumulator.finish(status, message);
    }

    let extraction = extract_for(path, &discovered.suffix, ocr_enabled);
    process_extraction(discovered, rules, extraction)
}

/// Independent files in a batch are processed concurrently (bounded to keep
/// memory/CPU predictable). Inside each file, multi-page OCR already fans out
/// and shares a global OCR slot limit with other files.
const MAX_FILE_WORKERS: usize = 4;

pub fn run_pipeline(
    paths: &[PathBuf],
    rules: &[MoneyFormatRule],
    ocr_enabled: bool,
    progress_cb: Option<&dyn Fn(&str)>,
    cancel_flag: Option<&AtomicBool>,
) -> PipelineResult {
    let Ok(workspace) = TempWorkspace::new() else {
        return PipelineResult::from_documents(Vec::new());
    };
    let discovered_files = discover_files(paths, workspace.path());
    let file_count = discovered_files.len();
    if file_count == 0 {
        return PipelineResult::from_documents(Vec::new());
    }

    let available_parallelism = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let worker_count = available_parallelism.min(MAX_FILE_WORKERS).min(file_count);
    let mut slots: Vec<Option<DocumentResult>> = (0..file_count).map(|_| None).collect();

    if worker_count <= 1 {
        for (index, discovered) in discovered_files.iter().enumerate() {
            if let Some(flag) = cancel_flag
                && flag.load(Ordering::Relaxed)
            {
                break;
            }
            if let Some(cb) = progress_cb {
                cb(&discovered.display_name);
            }
            slots[index] = Some(process_single_file(discovered, rules, ocr_enabled));
        }
    } else {
        let (job_tx, job_rx) = mpsc::channel::<(usize, DiscoveredFile)>();
        let job_rx = Mutex::new(job_rx);
        let (result_tx, result_rx) = mpsc::channel::<(usize, DocumentResult)>();

        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                let result_tx = result_tx.clone();
                let job_rx = &job_rx;
                scope.spawn(move || {
                    loop {
                        let job = {
                            let guard = match job_rx.lock() {
                                Ok(guard) => guard,
                                Err(poisoned) => poisoned.into_inner(),
                            };
                            guard.recv()
                        };
                        let Ok((index, discovered)) = job else {
                            break;
                        };
                        let document = process_single_file(&discovered, rules, ocr_enabled);
                        if result_tx.send((index, document)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(result_tx);

            let is_cancelled = || cancel_flag.is_some_and(|flag| flag.load(Ordering::Relaxed));
            let mut next_index = 0usize;
            let mut active = 0usize;
            while next_index < file_count || active > 0 {
                while active < worker_count && next_index < file_count && !is_cancelled() {
                    let discovered = discovered_files[next_index].clone();
                    if let Some(cb) = progress_cb {
                        cb(&discovered.display_name);
                    }
                    let index = next_index;
                    next_index += 1;
                    if job_tx.send((index, discovered)).is_ok() {
                        active += 1;
                    }
                }
                if active == 0 {
                    break;
                }
                match result_rx.recv() {
                    Ok((index, document)) => {
                        slots[index] = Some(document);
                        active -= 1;
                    }
                    Err(_) => break,
                }
            }
            drop(job_tx);
        });
    }

    let documents: Vec<DocumentResult> = slots.into_iter().flatten().collect();
    PipelineResult::from_documents(documents)
}
