//! Extracts text segments (paragraphs + table cells) from a .docx file.

use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;

use roxmltree::{Document, Node};

use crate::extractors::base::{ExtractionResult, Status, TextSegment};

const OLE_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

fn error(message: impl Into<String>) -> ExtractionResult {
    ExtractionResult {
        status: Status::Error,
        segments: Vec::new(),
        error_message: Some(message.into()),
    }
}

fn is_zip_file(bytes: &[u8]) -> bool {
    // A zip local file header begins with "PK\x03\x04" (or an empty archive's
    // end-of-central-directory signature).
    bytes.len() >= 4 && bytes[0] == b'P' && bytes[1] == b'K'
}

fn collect_paragraph_text(node: Node, in_run: bool, out: &mut String) {
    for child in node.children() {
        if !child.is_element() {
            continue;
        }
        let el = child;
        let name = el.tag_name().name();
        if name == "r" {
            collect_paragraph_text(el, true, out);
            continue;
        }
        if in_run {
            match name {
                "t" => {
                    if let Some(text) = el.text() {
                        out.push_str(text);
                    }
                }
                "tab" => out.push('\t'),
                "br" | "cr" => out.push('\n'),
                _ => {}
            }
        }
        if !matches!(name, "t" | "tab" | "br" | "cr") {
            collect_paragraph_text(el, in_run, out);
        }
    }
}

fn paragraph_text(node: Node) -> String {
    let mut out = String::new();
    collect_paragraph_text(node, false, &mut out);
    out
}

fn cell_text(cell: Node) -> String {
    let mut parts = Vec::new();
    for child in cell.children() {
        if child.is_element() && child.tag_name().name() == "p" {
            parts.push(paragraph_text(child));
        }
    }
    parts.join("\n")
}

fn extract_from_xml(xml: &str) -> Result<Vec<TextSegment>, String> {
    let document = Document::parse(xml).map_err(|e| format!("corrupt or unreadable .docx: {e}"))?;
    let root = document.root_element();
    let body = root
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "body")
        .ok_or_else(|| "corrupt or unreadable .docx: missing document body".to_string())?;

    let mut segments = Vec::new();
    let mut paragraph_index = 0usize;
    let mut table_index = 0usize;

    for child in body.children() {
        if !child.is_element() {
            continue;
        }
        let el = child;
        match el.tag_name().name() {
            "p" => {
                paragraph_index += 1;
                let text = paragraph_text(el);
                if !text.trim().is_empty() {
                    segments.push(TextSegment::new(
                        text,
                        format!("paragraph {paragraph_index}"),
                    ));
                }
            }
            "tbl" => {
                table_index += 1;
                let mut row_index = 0usize;
                for row in el.children().filter(|n| n.is_element()) {
                    if row.tag_name().name() != "tr" {
                        continue;
                    }
                    row_index += 1;
                    let mut col_index = 0usize;
                    for cell in row.children().filter(|n| n.is_element()) {
                        if cell.tag_name().name() != "tc" {
                            continue;
                        }
                        col_index += 1;
                        let text = cell_text(cell);
                        if !text.trim().is_empty() {
                            segments.push(TextSegment::new(
                                text,
                                format!("table {table_index}, row {row_index}, col {col_index}"),
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(segments)
}

pub fn extract(path: &Path) -> ExtractionResult {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) => return error(format!("corrupt or unreadable .docx: {e}")),
    };

    if !is_zip_file(&bytes) && bytes.starts_with(&OLE_MAGIC) {
        return error("password-protected .docx");
    }

    let mut archive = match zip::ZipArchive::new(Cursor::new(&bytes)) {
        Ok(a) => a,
        Err(e) => {
            if bytes.starts_with(&OLE_MAGIC) {
                return error("password-protected .docx");
            }
            return error(format!("corrupt or unreadable .docx: {e}"));
        }
    };

    let mut xml = String::new();
    match archive.by_name("word/document.xml") {
        Ok(mut file) => {
            if let Err(e) = file.read_to_string(&mut xml) {
                return error(format!("corrupt or unreadable .docx: {e}"));
            }
        }
        Err(e) => return error(format!("corrupt or unreadable .docx: {e}")),
    }

    match extract_from_xml(&xml) {
        Ok(segments) => ExtractionResult {
            status: Status::Ok,
            segments,
            error_message: None,
        },
        Err(message) => error(message),
    }
}
