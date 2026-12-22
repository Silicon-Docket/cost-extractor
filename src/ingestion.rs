//! File discovery + recursive, hardened zip extraction into a temp workspace.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::extractors::base::Status;

pub const DOCUMENT_SUFFIXES: &[&str] = &[".docx", ".pdf"];
/// Formats a phone camera or flatbed scanner actually produces.
pub const IMAGE_SUFFIXES: &[&str] = &[".png", ".jpg", ".jpeg", ".tif", ".tiff", ".bmp"];
pub const SUPPORTED_SUFFIXES: &[&str] = &[
    ".bmp", ".docx", ".jpeg", ".jpg", ".pdf", ".png", ".tif", ".tiff",
];
pub const ARCHIVE_SUFFIX: &str = ".zip";

pub const MAX_ZIP_DEPTH: usize = 5;
pub const MAX_ARCHIVE_UNCOMPRESSED_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GB
pub const MAX_ARCHIVE_MEMBER_COUNT: usize = 50_000;

pub fn is_image_suffix(suffix: &str) -> bool {
    IMAGE_SUFFIXES.contains(&suffix)
}

pub fn is_supported_suffix(suffix: &str) -> bool {
    SUPPORTED_SUFFIXES.contains(&suffix)
}

#[derive(Debug, Clone)]
pub struct DiscoveredFile {
    pub display_name: String,
    pub path: Option<PathBuf>,
    pub suffix: String,
    /// None = needs extraction; Some(_) = already resolved (SKIPPED or ERROR).
    pub status: Option<Status>,
    pub message: Option<String>,
}

impl DiscoveredFile {
    pub fn pending(
        display_name: impl Into<String>,
        path: PathBuf,
        suffix: impl Into<String>,
    ) -> Self {
        Self {
            display_name: display_name.into(),
            path: Some(path),
            suffix: suffix.into(),
            status: None,
            message: None,
        }
    }
}

/// A temporary directory that cleans itself up on drop.
pub struct TempWorkspace {
    dir: tempfile::TempDir,
}

impl TempWorkspace {
    pub fn new() -> io::Result<Self> {
        tempfile::Builder::new()
            .prefix("cx_")
            .tempdir()
            .map(|dir| Self { dir })
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}

#[derive(Debug, Clone)]
pub struct DiscoverLimits {
    pub max_zip_depth: usize,
    pub max_uncompressed_bytes: u64,
    pub max_member_count: usize,
}

impl Default for DiscoverLimits {
    fn default() -> Self {
        Self {
            max_zip_depth: MAX_ZIP_DEPTH,
            max_uncompressed_bytes: MAX_ARCHIVE_UNCOMPRESSED_BYTES,
            max_member_count: MAX_ARCHIVE_MEMBER_COUNT,
        }
    }
}

fn unsupported_reason(suffix: &str) -> String {
    let shown = if suffix.is_empty() {
        "(no extension)"
    } else {
        suffix
    };
    format!("unsupported file type: {shown}")
}

fn suffix_of(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_lowercase()))
        .unwrap_or_default()
}

fn display_name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn collect_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files_recursive(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

/// Flattens the selection, tagging each file as explicitly listed or not.
fn iter_input_files(paths: &[PathBuf]) -> Vec<(PathBuf, bool)> {
    let mut files: Vec<(PathBuf, bool)> = Vec::new();
    for p in paths {
        if p.is_dir() {
            let mut found = Vec::new();
            collect_files_recursive(p, &mut found);
            found.sort();
            files.extend(found.into_iter().map(|f| (f, false)));
        } else {
            files.push((p.clone(), true));
        }
    }
    files
}

static EXTRACT_DIR_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn make_extract_dir(workspace: &Path) -> PathBuf {
    loop {
        let n = EXTRACT_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = workspace.join(format!("z{n}"));
        if fs::create_dir(&candidate).is_ok() {
            return candidate;
        }
    }
}

fn extract_zip(
    zip_path: &Path,
    display_prefix: &str,
    workspace: &Path,
    limits: &DiscoverLimits,
    depth: usize,
    out: &mut Vec<DiscoveredFile>,
) {
    if depth > limits.max_zip_depth {
        out.push(DiscoveredFile {
            display_name: display_prefix.to_string(),
            path: None,
            suffix: String::new(),
            status: Some(Status::Error),
            message: Some(format!(
                "archive exceeded max recursion depth of {}",
                limits.max_zip_depth
            )),
        });
        return;
    }

    let file = match File::open(zip_path) {
        Ok(f) => f,
        Err(e) => {
            out.push(DiscoveredFile {
                display_name: display_prefix.to_string(),
                path: None,
                suffix: String::new(),
                status: Some(Status::Error),
                message: Some(format!("corrupt or unreadable archive: {e}")),
            });
            return;
        }
    };
    let mut archive = match zip::ZipArchive::new(file) {
        Ok(a) => a,
        Err(e) => {
            out.push(DiscoveredFile {
                display_name: display_prefix.to_string(),
                path: None,
                suffix: String::new(),
                status: Some(Status::Error),
                message: Some(format!("corrupt or unreadable archive: {e}")),
            });
            return;
        }
    };

    let member_count = archive.len();
    if member_count > limits.max_member_count {
        out.push(DiscoveredFile {
            display_name: display_prefix.to_string(),
            path: None,
            suffix: String::new(),
            status: Some(Status::Error),
            message: Some(format!(
                "archive exceeded member count limit ({} > {}): {}",
                member_count, limits.max_member_count, display_prefix
            )),
        });
        return;
    }

    struct MemberInfo {
        index: usize,
        name: String,
    }
    let mut members: Vec<MemberInfo> = Vec::with_capacity(member_count);
    let mut total_size: u64 = 0;
    for i in 0..member_count {
        match archive.by_index(i) {
            Ok(entry) => {
                let name = entry.name().map(|n| n.to_string()).unwrap_or_default();
                total_size = total_size.saturating_add(entry.size());
                members.push(MemberInfo { index: i, name });
            }
            Err(e) => {
                out.push(DiscoveredFile {
                    display_name: display_prefix.to_string(),
                    path: None,
                    suffix: String::new(),
                    status: Some(Status::Error),
                    message: Some(format!("corrupt or unreadable archive: {e}")),
                });
                return;
            }
        }
    }
    if total_size > limits.max_uncompressed_bytes {
        out.push(DiscoveredFile {
            display_name: display_prefix.to_string(),
            path: None,
            suffix: String::new(),
            status: Some(Status::Error),
            message: Some(format!(
                "archive exceeded uncompressed size limit ({} > {} bytes): {}",
                total_size, limits.max_uncompressed_bytes, display_prefix
            )),
        });
        return;
    }

    let extract_dir = make_extract_dir(workspace);

    for member in members {
        let is_dir = member.name.ends_with('/') || member.name.ends_with('\\');
        if is_dir {
            continue;
        }
        let member_name = member
            .name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&member.name)
            .to_string();
        let display_name = format!("{display_prefix} > {member_name}");
        let suffix = suffix_of(Path::new(&member_name));

        let is_supported = is_supported_suffix(&suffix);
        if !is_supported && suffix != ARCHIVE_SUFFIX {
            out.push(DiscoveredFile {
                display_name,
                path: None,
                suffix: suffix.clone(),
                status: Some(Status::Skipped),
                message: Some(unsupported_reason(&suffix)),
            });
            continue;
        }

        let dest = extract_dir.join(format!("{}{}", member.index, suffix));
        let copy_result = (|| -> Result<(), String> {
            let mut entry = archive.by_index(member.index).map_err(|e| e.to_string())?;
            let mut dst = File::create(&dest).map_err(|e| e.to_string())?;
            io::copy(&mut entry, &mut dst).map_err(|e| e.to_string())?;
            Ok(())
        })();
        if let Err(e) = copy_result {
            out.push(DiscoveredFile {
                display_name,
                path: None,
                suffix,
                status: Some(Status::Error),
                message: Some(format!("corrupt or unreadable archive: {e}")),
            });
            continue;
        }

        if suffix == ARCHIVE_SUFFIX {
            extract_zip(&dest, &display_name, workspace, limits, depth + 1, out);
        } else {
            out.push(DiscoveredFile {
                display_name,
                path: Some(dest),
                suffix,
                status: None,
                message: None,
            });
        }
    }
}

pub fn discover_files(paths: &[PathBuf], workspace: &Path) -> Vec<DiscoveredFile> {
    discover_files_with_limits(paths, workspace, &DiscoverLimits::default())
}

pub fn discover_files_with_limits(
    paths: &[PathBuf],
    workspace: &Path,
    limits: &DiscoverLimits,
) -> Vec<DiscoveredFile> {
    let mut found = Vec::new();
    for (path, explicitly_listed) in iter_input_files(paths) {
        let suffix = suffix_of(&path);
        if is_supported_suffix(&suffix) {
            found.push(DiscoveredFile::pending(
                display_name_of(&path),
                path,
                suffix,
            ));
        } else if suffix == ARCHIVE_SUFFIX {
            let display_name = display_name_of(&path);
            extract_zip(&path, &display_name, workspace, limits, 1, &mut found);
        } else if explicitly_listed {
            found.push(DiscoveredFile {
                display_name: display_name_of(&path),
                path: None,
                suffix: suffix.clone(),
                status: Some(Status::Skipped),
                message: Some(unsupported_reason(&suffix)),
            });
        }
    }
    found
}
