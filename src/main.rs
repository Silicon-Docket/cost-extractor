//! Entrypoint: launches the GUI, or runs headless export/selftest modes.
//!
//! CLI:
//!   CostExtractor --export <report.xlsx> [--no-ocr] <input>...
//!   CostExtractor --selftest <target>
//!   CostExtractor --version

use std::path::{Path, PathBuf};

use cost_extractor::category_rules;
use cost_extractor::date_rules;
use cost_extractor::gui::run_gui;
use cost_extractor::money_parser::default_rules;
use cost_extractor::pipeline::run_pipeline;
use cost_extractor::report::{build_workbook, save_workbook};
use cost_extractor::run_selftest;

const USAGE: &str = "\
Cost Extractor

Usage:
  CostExtractor                         Launch the desktop app
  CostExtractor --export <out.xlsx> [--no-ocr] <input>...
                                        Parse files/folders/zips and export an Excel report
  CostExtractor --selftest <target>     Run the pipeline and write selftest_output.txt
  CostExtractor --version               Print the version";

fn run_export(out_path: &Path, inputs: &[PathBuf], ocr_enabled: bool) -> Result<(), String> {
    if inputs.is_empty() {
        return Err("no input files, folders, or zips were given".to_string());
    }
    let progress = |name: &str| eprintln!("Processing: {name}");
    let result = run_pipeline(inputs, &default_rules(), ocr_enabled, Some(&progress), None);
    let category_rules = category_rules::default_rules();
    let date_rules = date_rules::default_rules();
    let mut workbook = build_workbook(&result, Some(&category_rules), Some(&date_rules))?;
    save_workbook(&mut workbook, out_path)?;

    for doc in &result.documents {
        let message = match &doc.message {
            Some(m) => format!(" message={m}"),
            None => String::new(),
        };
        println!(
            "{}: status={} subtotal={} matches={}{}",
            doc.display_name,
            doc.status.as_str(),
            doc.subtotal,
            doc.matches.len(),
            message
        );
    }
    println!("Grand total: {}", result.effective_grand_total());
    println!("Report saved to {}", out_path.display());
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.first().map(String::as_str) == Some("--selftest") {
        let Some(target) = args.get(1) else {
            eprintln!("--selftest requires a target file");
            std::process::exit(2);
        };
        if let Err(e) = run_selftest(Path::new(target), None) {
            eprintln!("selftest failed: {e}");
            std::process::exit(1);
        }
        return;
    }

    if args.iter().any(|a| a == "--export") {
        let mut out_path: Option<PathBuf> = None;
        let mut inputs: Vec<PathBuf> = Vec::new();
        let mut ocr_enabled = true;
        let mut iter = args.into_iter();
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--export" => {
                    let Some(value) = iter.next() else {
                        eprintln!("--export requires an output .xlsx path");
                        std::process::exit(2);
                    };
                    out_path = Some(PathBuf::from(value));
                }
                "--no-ocr" => ocr_enabled = false,
                "--help" | "-h" => {
                    println!("{USAGE}");
                    return;
                }
                other if other.starts_with('-') => {
                    eprintln!("unknown option: {other}\n\n{USAGE}");
                    std::process::exit(2);
                }
                other => inputs.push(PathBuf::from(other)),
            }
        }
        let Some(out_path) = out_path else {
            eprintln!("--export requires an output .xlsx path");
            std::process::exit(2);
        };
        if let Err(e) = run_export(&out_path, &inputs, ocr_enabled) {
            eprintln!("Export failed: {e}");
            std::process::exit(1);
        }
        return;
    }

    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return;
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("CostExtractor {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    if let Err(e) = run_gui() {
        eprintln!("Cost Extractor failed to start: {e}");
        std::process::exit(1);
    }
}
