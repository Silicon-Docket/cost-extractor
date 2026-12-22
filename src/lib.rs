//! Cost Extractor — extract USD amounts from documents and export an Excel report.

pub mod category_rules;
pub mod date_rules;
pub mod extractors;
pub mod gui;
pub mod handwriting;
pub mod ingestion;
pub mod money_parser;
pub mod ocr_reader;
pub mod ocr_setup;
pub mod pipeline;
pub mod report;
pub mod revisions;
pub mod selftest;

pub use selftest::run_selftest;
