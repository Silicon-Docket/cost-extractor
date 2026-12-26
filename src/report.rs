//! Builds the .xlsx report (Summary, Details, Categories, Revisions, and
//! Spend By Month sheets) from a PipelineResult.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use chrono::NaiveDate;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_xlsxwriter::{Workbook, Worksheet, XlsxError};

use crate::category_rules::{self, CategoryRule};
use crate::date_rules::{self, DateMatch, DateRule};
use crate::pipeline::{DocumentResult, MatchRecord, PipelineResult};
use crate::revisions::format_revision_timestamp;

const SUMMARY_HEADER: &[&str] = &[
    "Document",
    "Status",
    "Amounts Found",
    "Subtotal",
    "Message",
    "Review",
];
const DETAILS_HEADER: &[&str] = &[
    "Source File",
    "Location",
    "Matched Text",
    "Rule",
    "Value",
    "Source",
    "Confidence",
    "Review",
    "Read As Text",
    "Category",
    "Category Review",
    "Spend Date",
    "Spend Date Review",
];
const REVISIONS_HEADER: &[&str] = &[
    "Source File",
    "Location",
    "Matched Text",
    "Rule",
    "Dimension",
    "Revised From",
    "Revised To",
    "Timestamp",
    "Note",
];
const CATEGORIES_HEADER: &[&str] = &["Category", "Status", "Amount", "Match Count"];
const SPEND_BY_MONTH_HEADER: &[&str] = &["Month", "Amount", "Match Count"];

/// Written where a value would otherwise be silently trustworthy-looking.
pub const REVIEW_FLAG: &str = "REVIEW";

/// What to say about one amount's trustworthiness, in one place.
/// Current-state label: answers "does the number differ from the machine
/// reading right now".
pub fn review_label(m: &MatchRecord) -> Option<&'static str> {
    if m.value_reviewed() {
        return Some(if m.effective_value() != m.value {
            "corrected"
        } else {
            "checked"
        });
    }
    if m.value_needs_review() {
        Some(REVIEW_FLAG)
    } else {
        None
    }
}

pub fn category_label(m: &MatchRecord, rules: &[CategoryRule]) -> String {
    if m.category_reviewed() {
        return m
            .effective_category()
            .unwrap_or_else(|| "Uncategorized".to_string());
    }
    match category_rules::suggest_category(&m.line_text, rules) {
        Some(suggestion) => format!("{suggestion} (suggested, unconfirmed)"),
        None => "Uncategorized".to_string(),
    }
}

pub fn spend_date_label(
    m: &MatchRecord,
    doc: &DocumentResult,
    rules: &[DateRule],
    candidates: Option<&[DateMatch]>,
) -> String {
    if m.spend_date_reviewed() {
        return match m.effective_spend_date() {
            Some(d) => d.format("%Y-%m-%d").to_string(),
            None => "No Date (confirmed)".to_string(),
        };
    }
    let owned;
    let candidates = match candidates {
        Some(c) => c,
        None => {
            owned = date_rules::find_dates(&doc.full_text, rules);
            &owned
        }
    };
    let nearest = date_rules::nearest_date(candidates, m.doc_offset);
    match nearest.and_then(|n| n.value) {
        Some(d) => format!("{} (suggested, unconfirmed)", d.format("%Y-%m-%d")),
        None => "Undated".to_string(),
    }
}

fn as_number(value: Decimal) -> f64 {
    value.to_f64().unwrap_or(0.0)
}

#[derive(Debug, Clone)]
enum Cell {
    Text(String),
    Num(f64),
    Blank,
}

impl Cell {
    fn text(value: impl Into<String>) -> Self {
        Cell::Text(value.into())
    }

    fn opt_text(value: Option<impl Into<String>>) -> Self {
        match value {
            Some(v) => Cell::Text(v.into()),
            None => Cell::Blank,
        }
    }

    fn num(value: f64) -> Self {
        Cell::Num(value)
    }

    fn decimal(value: Decimal) -> Self {
        Cell::Num(as_number(value))
    }

    fn count(value: usize) -> Self {
        Cell::Num(value as f64)
    }
}

fn error_string(e: XlsxError) -> String {
    e.to_string()
}

fn write_row(ws: &mut Worksheet, row: u32, cells: &[Cell]) -> Result<(), String> {
    for (col, cell) in cells.iter().enumerate() {
        match cell {
            Cell::Text(value) => {
                ws.write_string(row, col as u16, value)
                    .map_err(error_string)?;
            }
            Cell::Num(value) => {
                ws.write_number(row, col as u16, *value)
                    .map_err(error_string)?;
            }
            Cell::Blank => {}
        }
    }
    Ok(())
}

fn header_cells(header: &[&str]) -> Vec<Cell> {
    header.iter().map(|h| Cell::text(*h)).collect()
}

fn category_summary_rows(result: &PipelineResult, rules: &[CategoryRule]) -> Vec<Vec<Cell>> {
    let mut confirmed: BTreeMap<String, (Decimal, usize)> = BTreeMap::new();
    let mut unconfirmed: BTreeMap<String, (Decimal, usize)> = BTreeMap::new();
    let mut uncategorized_total = Decimal::ZERO;
    let mut uncategorized_count = 0usize;

    for doc in &result.documents {
        for m in &doc.matches {
            if m.category_reviewed() {
                let key = m
                    .effective_category()
                    .unwrap_or_else(|| "Uncategorized".to_string());
                let entry = confirmed.entry(key).or_insert((Decimal::ZERO, 0));
                entry.0 += m.effective_value();
                entry.1 += 1;
            } else {
                match category_rules::suggest_category(&m.line_text, rules) {
                    None => {
                        uncategorized_total += m.effective_value();
                        uncategorized_count += 1;
                    }
                    Some(suggestion) => {
                        let entry = unconfirmed.entry(suggestion).or_insert((Decimal::ZERO, 0));
                        entry.0 += m.effective_value();
                        entry.1 += 1;
                    }
                }
            }
        }
    }

    let categories: BTreeSet<String> = confirmed
        .keys()
        .chain(unconfirmed.keys())
        .cloned()
        .collect();
    let mut rows = Vec::new();
    for category in categories {
        if let Some((total, count)) = confirmed.get(&category) {
            rows.push(vec![
                Cell::text(category.clone()),
                Cell::text("Confirmed"),
                Cell::decimal(*total),
                Cell::count(*count),
            ]);
        }
        if let Some((total, count)) = unconfirmed.get(&category) {
            rows.push(vec![
                Cell::text(category.clone()),
                Cell::text("Unconfirmed"),
                Cell::decimal(*total),
                Cell::count(*count),
            ]);
        }
    }
    if uncategorized_count > 0 {
        rows.push(vec![
            Cell::text("Uncategorized"),
            Cell::text("(no signal)"),
            Cell::decimal(uncategorized_total),
            Cell::count(uncategorized_count),
        ]);
    }
    rows
}

fn spend_by_month_rows(result: &PipelineResult) -> Vec<Vec<Cell>> {
    let mut by_month: BTreeMap<String, (Decimal, usize)> = BTreeMap::new();
    let mut no_date_total = Decimal::ZERO;
    let mut no_date_count = 0usize;
    let mut unreviewed_total = Decimal::ZERO;
    let mut unreviewed_count = 0usize;

    for doc in &result.documents {
        for m in &doc.matches {
            if !m.spend_date_reviewed() {
                unreviewed_total += m.effective_value();
                unreviewed_count += 1;
            } else if let Some(date) = m.effective_spend_date() {
                let key = date.format("%Y-%m").to_string();
                let entry = by_month.entry(key).or_insert((Decimal::ZERO, 0));
                entry.0 += m.effective_value();
                entry.1 += 1;
            } else {
                no_date_total += m.effective_value();
                no_date_count += 1;
            }
        }
    }

    let mut rows: Vec<Vec<Cell>> = by_month
        .into_iter()
        .map(|(month, (total, count))| {
            vec![Cell::text(month), Cell::decimal(total), Cell::count(count)]
        })
        .collect();
    if no_date_count > 0 {
        rows.push(vec![
            Cell::text("No Date (confirmed)"),
            Cell::decimal(no_date_total),
            Cell::count(no_date_count),
        ]);
    }
    if unreviewed_count > 0 {
        rows.push(vec![
            Cell::text("Not Yet Reviewed"),
            Cell::decimal(unreviewed_total),
            Cell::count(unreviewed_count),
        ]);
    }
    rows
}

fn revision_rows_for_match(m: &MatchRecord) -> Vec<Vec<Cell>> {
    let mut rows = Vec::new();

    let mut previous = m.value;
    for revision in &m.value_revisions {
        rows.push(vec![
            Cell::text(m.display_name.clone()),
            Cell::text(m.location.clone()),
            Cell::text(m.raw_text.clone()),
            Cell::text(m.rule_id.clone()),
            Cell::text("Value"),
            Cell::decimal(previous),
            Cell::decimal(revision.value),
            Cell::text(format_revision_timestamp(&revision.at)),
            Cell::opt_text(revision.note.clone()),
        ]);
        previous = revision.value;
    }

    let mut previous_category: Option<String> = None;
    for revision in &m.category_revisions {
        let from = previous_category
            .clone()
            .unwrap_or_else(|| "Uncategorized".to_string());
        let to = revision
            .value
            .clone()
            .unwrap_or_else(|| "Uncategorized".to_string());
        rows.push(vec![
            Cell::text(m.display_name.clone()),
            Cell::text(m.location.clone()),
            Cell::text(m.raw_text.clone()),
            Cell::text(m.rule_id.clone()),
            Cell::text("Category"),
            Cell::text(from),
            Cell::text(to),
            Cell::text(format_revision_timestamp(&revision.at)),
            Cell::opt_text(revision.note.clone()),
        ]);
        previous_category = revision.value.clone();
    }

    let mut previous_date: Option<NaiveDate> = None;
    for revision in &m.spend_date_revisions {
        let from = previous_date
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| "Undated".to_string());
        let to = revision
            .value
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| "Undated".to_string());
        rows.push(vec![
            Cell::text(m.display_name.clone()),
            Cell::text(m.location.clone()),
            Cell::text(m.raw_text.clone()),
            Cell::text(m.rule_id.clone()),
            Cell::text("Spend Date"),
            Cell::text(from),
            Cell::text(to),
            Cell::text(format_revision_timestamp(&revision.at)),
            Cell::opt_text(revision.note.clone()),
        ]);
        previous_date = revision.value;
    }

    rows
}

pub fn build_workbook(
    result: &PipelineResult,
    category_rules: Option<&[CategoryRule]>,
    date_rules: Option<&[DateRule]>,
) -> Result<Workbook, String> {
    let active_category_rules = category_rules.unwrap_or(&[]);
    let active_date_rules = date_rules.unwrap_or(&[]);

    let mut workbook = Workbook::new();

    {
        let ws = workbook
            .add_worksheet_with_constant_memory()
            .map_err(error_string)?;
        ws.set_name("Summary").map_err(error_string)?;
        write_row(ws, 0, &header_cells(SUMMARY_HEADER))?;
        let mut row = 1u32;
        for doc in &result.documents {
            write_row(
                ws,
                row,
                &[
                    Cell::text(doc.display_name.clone()),
                    Cell::text(doc.status.as_str()),
                    Cell::count(doc.matches.len()),
                    Cell::decimal(doc.effective_subtotal()),
                    Cell::opt_text(doc.message.clone()),
                    if doc.needs_review() {
                        Cell::text(REVIEW_FLAG)
                    } else {
                        Cell::Blank
                    },
                ],
            )?;
            row += 1;
        }
        write_row(
            ws,
            row,
            &[
                Cell::text("Grand Total"),
                Cell::Blank,
                Cell::Blank,
                Cell::decimal(result.effective_grand_total()),
                Cell::Blank,
            ],
        )?;
        row += 1;
        write_row(
            ws,
            row,
            &[
                Cell::text("Of which needs review"),
                Cell::Blank,
                Cell::Blank,
                Cell::decimal(result.review_total()),
                Cell::Blank,
            ],
        )?;
        row += 1;
        write_row(
            ws,
            row,
            &[
                Cell::text("Confidently read"),
                Cell::Blank,
                Cell::Blank,
                Cell::decimal(result.confident_total()),
                Cell::Blank,
            ],
        )?;
        row += 1;
        write_row(
            ws,
            row,
            &[
                Cell::text("Guessed amounts not yet checked"),
                Cell::Blank,
                Cell::count(result.unreviewed_ocr_count()),
                Cell::Blank,
                Cell::Blank,
            ],
        )?;
        row += 1;
        write_row(
            ws,
            row,
            &[
                Cell::text("Amounts not yet categorized"),
                Cell::Blank,
                Cell::count(result.uncategorized_count()),
                Cell::Blank,
                Cell::Blank,
            ],
        )?;
        row += 1;
        write_row(
            ws,
            row,
            &[
                Cell::text("Dates Not Yet Reviewed"),
                Cell::Blank,
                Cell::count(result.unreviewed_date_count()),
                Cell::Blank,
                Cell::Blank,
            ],
        )?;
    }

    {
        let ws = workbook
            .add_worksheet_with_constant_memory()
            .map_err(error_string)?;
        ws.set_name("Details").map_err(error_string)?;
        write_row(ws, 0, &header_cells(DETAILS_HEADER))?;
        let mut row = 1u32;
        for doc in &result.documents {
            let date_candidates = date_rules::find_dates(&doc.full_text, active_date_rules);
            for m in &doc.matches {
                let confidence_cell = match m.confidence {
                    Some(conf) => Cell::num(conf),
                    None => Cell::Blank,
                };
                let read_as_text = if m.value_reviewed() {
                    Cell::text(m.raw_text.clone())
                } else {
                    Cell::Blank
                };
                write_row(
                    ws,
                    row,
                    &[
                        Cell::text(m.display_name.clone()),
                        Cell::text(m.location.clone()),
                        Cell::text(m.raw_text.clone()),
                        Cell::text(m.rule_id.clone()),
                        Cell::decimal(m.effective_value()),
                        Cell::text(m.provenance.as_str()),
                        confidence_cell,
                        Cell::opt_text(review_label(m)),
                        read_as_text,
                        Cell::text(category_label(m, active_category_rules)),
                        if m.category_reviewed() {
                            Cell::Blank
                        } else {
                            Cell::text(REVIEW_FLAG)
                        },
                        Cell::text(spend_date_label(
                            m,
                            doc,
                            active_date_rules,
                            Some(&date_candidates),
                        )),
                        if m.spend_date_reviewed() {
                            Cell::Blank
                        } else {
                            Cell::text(REVIEW_FLAG)
                        },
                    ],
                )?;
                row += 1;
            }
        }
    }

    {
        let ws = workbook
            .add_worksheet_with_constant_memory()
            .map_err(error_string)?;
        ws.set_name("Categories").map_err(error_string)?;
        write_row(ws, 0, &header_cells(CATEGORIES_HEADER))?;
        for (i, row_cells) in category_summary_rows(result, active_category_rules)
            .into_iter()
            .enumerate()
        {
            write_row(ws, (i + 1) as u32, &row_cells)?;
        }
    }

    {
        let ws = workbook
            .add_worksheet_with_constant_memory()
            .map_err(error_string)?;
        ws.set_name("Revisions").map_err(error_string)?;
        write_row(ws, 0, &header_cells(REVISIONS_HEADER))?;
        let mut row = 1u32;
        for doc in &result.documents {
            for m in &doc.matches {
                for row_cells in revision_rows_for_match(m) {
                    write_row(ws, row, &row_cells)?;
                    row += 1;
                }
            }
        }
    }

    {
        let ws = workbook
            .add_worksheet_with_constant_memory()
            .map_err(error_string)?;
        ws.set_name("Spend By Month").map_err(error_string)?;
        write_row(ws, 0, &header_cells(SPEND_BY_MONTH_HEADER))?;
        for (i, row_cells) in spend_by_month_rows(result).into_iter().enumerate() {
            write_row(ws, (i + 1) as u32, &row_cells)?;
        }
    }

    Ok(workbook)
}

pub fn save_workbook(workbook: &mut Workbook, path: &Path) -> Result<(), String> {
    workbook.save(path).map_err(error_string)
}
