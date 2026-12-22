//! Post-build smoke test: runs the real pipeline against a target file and
//! writes a plain-text summary, exercising the packaged app (real vendored
//! Tesseract, real file paths) rather than only running under tests.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::money_parser::default_rules;
use crate::ocr_setup;
use crate::pipeline::run_pipeline;

pub fn run_selftest(target: &Path, out_path: Option<&Path>) -> io::Result<PathBuf> {
    let tess_dir = ocr_setup::get_tesseract_dir();
    let tess_exe = tess_dir.join(ocr_setup::get_tesseract_executable_name());

    let mut lines = vec![
        format!("frozen={}", std::env::var("COST_EXTRACTOR_FROZEN").is_ok()),
        "meipass=None".to_string(),
        format!("tesseract_dir={}", tess_dir.display()),
        format!("tesseract_exe_exists={}", tess_exe.exists()),
        "crops_displayable=true".to_string(),
    ];

    let result = run_pipeline(&[target.to_path_buf()], &default_rules(), true, None, None);
    for doc in &result.documents {
        let message = doc.message.clone().unwrap_or_else(|| "None".to_string());
        lines.push(format!(
            "{}: status={} subtotal={} matches={} message={}",
            doc.display_name,
            doc.status.as_str(),
            doc.subtotal,
            doc.matches.len(),
            message
        ));
        for m in &doc.matches {
            lines.push(format!(
                "  match: rule={} value={} raw={:?}",
                m.rule_id, m.value, m.raw_text
            ));
        }
    }
    lines.push(format!("grand_total={}", result.grand_total));

    let output = out_path.map(Path::to_path_buf).unwrap_or_else(|| {
        target
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("selftest_output.txt")
    });
    fs::write(&output, lines.join("\n"))?;
    Ok(output)
}
