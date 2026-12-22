use cost_extractor::ocr_setup;

#[test]
fn vendor_subdir_is_platform_specific() {
    assert_eq!(ocr_setup::vendor_subdir_for("win32"), "tesseract");
    assert_eq!(ocr_setup::vendor_subdir_for("darwin"), "tesseract-macos");
    assert_eq!(ocr_setup::vendor_subdir_for("linux"), "tesseract");
}

#[test]
fn executable_name_is_platform_specific() {
    assert_eq!(ocr_setup::executable_name_for("win32"), "tesseract.exe");
    assert_eq!(ocr_setup::executable_name_for("darwin"), "tesseract");
    assert_eq!(ocr_setup::executable_name_for("linux"), "tesseract");
}

#[test]
fn dev_mode_resolves_to_project_vendor_dir() {
    let tess_dir = ocr_setup::get_tesseract_dir();
    let project_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let expected_subdir = ocr_setup::vendor_subdir_for(ocr_setup::current_platform());
    assert_eq!(tess_dir, project_root.join("vendor").join(expected_subdir));
}

#[test]
fn tessdata_config_uses_platform_specific_vendor_dir() {
    let config = ocr_setup::get_tessdata_config();
    let tessdata = ocr_setup::get_tesseract_dir().join("tessdata");
    assert!(config.contains("--tessdata-dir"));
    assert!(config.contains(&tessdata.to_string_lossy().to_string()));
}
