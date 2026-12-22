mod common;

use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use cost_extractor::extractors::base::Status;
use cost_extractor::ingestion::{
    DiscoverLimits, MAX_ARCHIVE_UNCOMPRESSED_BYTES, TempWorkspace, discover_files,
    discover_files_with_limits,
};

fn make_docx_stub(path: &Path) {
    fs::write(path, b"stub docx bytes").unwrap();
}

#[test]
fn temp_workspace_cleans_up_on_normal_exit() {
    let path = {
        let workspace = TempWorkspace::new().unwrap();
        fs::write(workspace.path().join("leftover.txt"), "data").unwrap();
        assert!(workspace.path().exists());
        workspace.path().to_path_buf()
    };
    assert!(!path.exists());
}

#[test]
fn temp_workspace_cleans_up_even_on_panic() {
    let captured = std::sync::Arc::new(std::sync::Mutex::new(None));
    let captured_clone = captured.clone();
    let result = catch_unwind(AssertUnwindSafe(move || {
        let workspace = TempWorkspace::new().unwrap();
        *captured_clone.lock().unwrap() = Some(workspace.path().to_path_buf());
        panic!("boom");
    }));
    assert!(result.is_err());
    let path = captured.lock().unwrap().clone().unwrap();
    assert!(!path.exists());
}

#[test]
fn discover_files_finds_direct_docx_and_pdf() {
    let dir = common::temp_dir();
    let a = dir.path().join("a.docx");
    let b = dir.path().join("b.pdf");
    make_docx_stub(&a);
    make_docx_stub(&b);
    let workspace = TempWorkspace::new().unwrap();
    let found = discover_files(&[a, b], workspace.path());
    let mut names: Vec<String> = found.iter().map(|f| f.display_name.clone()).collect();
    names.sort();
    assert_eq!(names, vec!["a.docx", "b.pdf"]);
    assert!(found.iter().all(|f| f.status.is_none()));
}

#[test]
fn discover_files_expands_a_folder_recursively() {
    let dir = common::temp_dir();
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    make_docx_stub(&dir.path().join("top.docx"));
    make_docx_stub(&sub.join("nested.pdf"));
    let workspace = TempWorkspace::new().unwrap();
    let found = discover_files(&[dir.path().to_path_buf()], workspace.path());
    let mut names: Vec<String> = found.iter().map(|f| f.display_name.clone()).collect();
    names.sort();
    assert_eq!(names, vec!["nested.pdf", "top.docx"]);
}

#[test]
fn discover_files_reports_an_explicitly_listed_unsupported_file_as_skipped() {
    let dir = common::temp_dir();
    let unreadable = dir.path().join("scan_notes.heic");
    fs::write(&unreadable, b"stub heic bytes").unwrap();
    let supported = dir.path().join("invoice.pdf");
    make_docx_stub(&supported);
    let workspace = TempWorkspace::new().unwrap();
    let found = discover_files(&[unreadable, supported], workspace.path());
    let skipped: Vec<_> = found
        .iter()
        .filter(|f| f.status == Some(Status::Skipped))
        .collect();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].display_name, "scan_notes.heic");
    assert!(skipped[0].message.as_deref().unwrap().contains(".heic"));
    let ok: Vec<_> = found.iter().filter(|f| f.status.is_none()).collect();
    assert_eq!(ok.len(), 1);
    assert_eq!(ok[0].display_name, "invoice.pdf");
}

#[test]
fn discover_files_stays_quiet_about_unsupported_files_swept_from_a_folder() {
    let dir = common::temp_dir();
    make_docx_stub(&dir.path().join("a.docx"));
    fs::write(dir.path().join("notes.txt"), b"hello").unwrap();
    fs::write(dir.path().join("clip.mov"), b"stub movie bytes").unwrap();
    let workspace = TempWorkspace::new().unwrap();
    let found = discover_files(&[dir.path().to_path_buf()], workspace.path());
    assert_eq!(
        found
            .iter()
            .map(|f| f.display_name.as_str())
            .collect::<Vec<_>>(),
        vec!["a.docx"]
    );
}

#[test]
fn discover_files_extracts_simple_zip() {
    let dir = common::temp_dir();
    let zip_path = dir.path().join("simple.zip");
    common::make_zip(&zip_path, &[("a.docx", b"stub"), ("b.pdf", b"stub")]);
    let workspace = TempWorkspace::new().unwrap();
    let found = discover_files(&[zip_path], workspace.path());
    let mut names: Vec<String> = found.iter().map(|f| f.display_name.clone()).collect();
    names.sort();
    assert_eq!(names, vec!["simple.zip > a.docx", "simple.zip > b.pdf"]);
    assert!(found.iter().all(|f| f.status.is_none()));
    for f in &found {
        assert!(f.path.as_ref().unwrap().exists());
    }
}

#[test]
fn discover_files_extracts_nested_zip_with_lineage() {
    let dir = common::temp_dir();
    let inner_bytes_path = dir.path().join("_inner.zip");
    common::make_zip(&inner_bytes_path, &[("report.pdf", b"stub")]);
    let inner_bytes = fs::read(&inner_bytes_path).unwrap();
    let outer_zip = dir.path().join("outer.zip");
    common::make_zip(&outer_zip, &[("inner.zip", &inner_bytes)]);
    let workspace = TempWorkspace::new().unwrap();
    let found = discover_files(&[outer_zip], workspace.path());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].display_name, "outer.zip > inner.zip > report.pdf");
    assert!(found[0].status.is_none());
}

#[test]
fn discover_files_skips_unsupported_type_inside_zip() {
    let dir = common::temp_dir();
    let zip_path = dir.path().join("mixed.zip");
    common::make_zip(&zip_path, &[("a.docx", b"stub"), ("notes.txt", b"hello")]);
    let workspace = TempWorkspace::new().unwrap();
    let found = discover_files(&[zip_path], workspace.path());
    let skipped: Vec<_> = found
        .iter()
        .filter(|f| f.status == Some(Status::Skipped))
        .collect();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].display_name, "mixed.zip > notes.txt");
    assert!(skipped[0].message.as_deref().unwrap().contains(".txt"));
    let ok: Vec<_> = found.iter().filter(|f| f.status.is_none()).collect();
    assert_eq!(ok.len(), 1);
    assert_eq!(ok[0].display_name, "mixed.zip > a.docx");
}

#[test]
fn discover_files_rejects_recursion_past_max_depth() {
    let dir = common::temp_dir();
    let mut current = dir.path().join("level6.zip");
    common::make_zip(&current, &[("payload.pdf", b"stub")]);
    for level in (0..=5).rev() {
        let parent = dir.path().join(format!("level{level}.zip"));
        let member_name = format!("level{}.zip", level + 1);
        let payload = fs::read(&current).unwrap();
        common::make_zip(&parent, &[(&member_name, &payload)]);
        current = parent;
    }
    let workspace = TempWorkspace::new().unwrap();
    let found = discover_files(&[current], workspace.path());
    let errors: Vec<_> = found
        .iter()
        .filter(|f| f.status == Some(Status::Error))
        .collect();
    assert_eq!(errors.len(), 1);
    assert!(
        errors[0]
            .message
            .as_deref()
            .unwrap()
            .to_lowercase()
            .contains("depth")
    );
    assert!(!found.iter().any(|f| f.status.is_none()));
}

#[test]
fn discover_files_rejects_oversized_archive() {
    let dir = common::temp_dir();
    let zip_path = dir.path().join("huge.zip");
    common::make_zip(&zip_path, &[("huge.pdf", &vec![0u8; 4096])]);
    let workspace = TempWorkspace::new().unwrap();
    let limits = DiscoverLimits {
        max_uncompressed_bytes: 1024,
        ..Default::default()
    };
    let found = discover_files_with_limits(&[zip_path], workspace.path(), &limits);
    let errors: Vec<_> = found
        .iter()
        .filter(|f| f.status == Some(Status::Error))
        .collect();
    assert_eq!(errors.len(), 1);
    assert!(
        errors[0]
            .message
            .as_deref()
            .unwrap()
            .to_lowercase()
            .contains("size")
    );
    // The real default cap is 2 GB.
    assert_eq!(MAX_ARCHIVE_UNCOMPRESSED_BYTES, 2 * 1024 * 1024 * 1024);
}

#[test]
fn discover_files_rejects_archive_with_too_many_members() {
    let dir = common::temp_dir();
    let zip_path = dir.path().join("manyfiles.zip");
    let members: Vec<(String, Vec<u8>)> = (0..5)
        .map(|i| (format!("file{i}.pdf"), b"x".to_vec()))
        .collect();
    let member_refs: Vec<(&str, &[u8])> = members
        .iter()
        .map(|(name, data)| (name.as_str(), data.as_slice()))
        .collect();
    common::make_zip(&zip_path, &member_refs);
    let workspace = TempWorkspace::new().unwrap();
    let limits = DiscoverLimits {
        max_member_count: 3,
        ..Default::default()
    };
    let found = discover_files_with_limits(&[zip_path], workspace.path(), &limits);
    let errors: Vec<_> = found
        .iter()
        .filter(|f| f.status == Some(Status::Error))
        .collect();
    assert_eq!(errors.len(), 1);
    let msg = errors[0].message.as_deref().unwrap().to_lowercase();
    assert!(msg.contains("member") || msg.contains("count"), "{msg}");
}

#[test]
fn discover_files_ignores_directories_inside_zip() {
    let dir = common::temp_dir();
    let zip_path = dir.path().join("dirs.zip");
    common::make_zip(&zip_path, &[("folder/", b""), ("folder/a.docx", b"stub")]);
    let workspace = TempWorkspace::new().unwrap();
    let found = discover_files(&[zip_path], workspace.path());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].display_name, "dirs.zip > a.docx");
}
