//! Resolves the bundled portable Tesseract-OCR install, dev vs. packaged.

use std::path::{Path, PathBuf};

pub fn current_platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

/// The vendor subdirectory name for a given platform.
///
/// Windows keeps the original "tesseract" name; macOS gets its own subdir
/// since the vendored binary and its bundled dylibs are entirely different
/// artifacts and must never be mixed up if both happen to exist.
pub fn vendor_subdir_for(platform: &str) -> &'static str {
    if platform == "darwin" {
        "tesseract-macos"
    } else {
        "tesseract"
    }
}

pub fn executable_name_for(platform: &str) -> &'static str {
    if platform == "win32" {
        "tesseract.exe"
    } else {
        "tesseract"
    }
}

pub fn get_tesseract_executable_name() -> &'static str {
    executable_name_for(current_platform())
}

fn dev_project_root() -> Option<PathBuf> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    if !manifest.join("Cargo.toml").exists() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let target_dir = manifest.join("target");
    if exe.starts_with(&target_dir) {
        Some(manifest.to_path_buf())
    } else {
        None
    }
}

fn packaged_tesseract_dir(subdir: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    let direct = exe_dir.join(subdir);
    if direct.is_dir() {
        return Some(direct);
    }
    // macOS .app bundle: Contents/MacOS/<bin> and Contents/Resources/<subdir>.
    if let Some(contents) = exe_dir.parent() {
        let resources = contents.join("Resources").join(subdir);
        if resources.is_dir() {
            return Some(resources);
        }
    }
    None
}

/// Where the vendored Tesseract lives: next to the executable for packaged
/// builds, or `<project root>/vendor/<subdir>` when running from a checkout.
pub fn get_tesseract_dir() -> PathBuf {
    let subdir = vendor_subdir_for(current_platform());
    if let Some(dev_root) = dev_project_root() {
        return dev_root.join("vendor").join(subdir);
    }
    if let Some(packaged) = packaged_tesseract_dir(subdir) {
        return packaged;
    }
    // Fall back to next to the executable; callers check whether it exists.
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|p| p.join(subdir)))
        .unwrap_or_else(|| PathBuf::from("vendor").join(subdir))
}

pub fn get_tessdata_dir() -> PathBuf {
    get_tesseract_dir().join("tessdata")
}

pub fn get_tessdata_config() -> String {
    format!("--tessdata-dir {}", get_tessdata_dir().display())
}

/// The command to run for OCR: the vendored binary when present, otherwise
/// `tesseract` from PATH (handy for development when nothing is vendored).
pub fn tesseract_command() -> PathBuf {
    let vendored = get_tesseract_dir().join(get_tesseract_executable_name());
    if vendored.is_file() {
        vendored
    } else {
        PathBuf::from(get_tesseract_executable_name())
    }
}

pub fn is_tesseract_available() -> bool {
    get_tesseract_dir()
        .join(get_tesseract_executable_name())
        .is_file()
}
