//! A replacement of an EFS-encrypted page stays encrypted.

#![cfg(windows)]

use std::fs;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use logseq_graph_windows_replace::{encrypt_like, replace_with_backup, Outcome};

const FILE_ATTRIBUTE_ENCRYPTED: u32 = 0x4000;

fn encrypted(path: &Path) -> bool {
    fs::metadata(path).unwrap().file_attributes() & FILE_ATTRIBUTE_ENCRYPTED != 0
}

fn page(dir: &Path) -> (PathBuf, PathBuf) {
    drop(fs::remove_dir_all(dir));
    fs::create_dir_all(dir).unwrap();
    let target = dir.join("Page.md");
    fs::write(&target, "old").unwrap();
    let output = Command::new("cipher")
        .args(["/e", "/a"])
        .arg(&target)
        .output()
        .unwrap();
    assert!(
        encrypted(&target),
        "cipher could not encrypt the page: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (target, dir.join("candidate"))
}

#[test]
fn a_replacement_of_an_encrypted_page_is_encrypted_before_it_holds_the_text() {
    let dir = std::env::temp_dir().join(format!("windows-replace-efs-{}", std::process::id()));
    let (target, candidate) = page(&dir);
    fs::File::create_new(&candidate).unwrap();
    encrypt_like(&target, &candidate).unwrap();
    assert!(encrypted(&candidate));
    fs::write(&candidate, "new").unwrap();
    assert!(matches!(
        replace_with_backup(&target, &candidate, &dir.join("backup")).unwrap(),
        Outcome::Replaced
    ));
    assert!(encrypted(&target));
    assert_eq!(fs::read_to_string(&target).unwrap(), "new");
    assert_eq!(fs::read_to_string(dir.join("backup")).unwrap(), "old");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_plaintext_replacement_of_an_encrypted_page_is_refused() {
    let dir = std::env::temp_dir().join(format!(
        "windows-replace-efs-refused-{}",
        std::process::id()
    ));
    let (target, candidate) = page(&dir);
    fs::write(&candidate, "new").unwrap();
    replace_with_backup(&target, &candidate, &dir.join("backup")).unwrap_err();
    assert!(encrypted(&target));
    assert_eq!(fs::read_to_string(&target).unwrap(), "old");
    assert!(!dir.join("backup").exists());
    fs::remove_dir_all(dir).unwrap();
}
