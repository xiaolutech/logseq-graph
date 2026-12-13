//! A replacement keeps the replaced page's security, attributes, streams and creation time.

#![cfg(windows)]

use std::fs::{self, File, FileTimes};
use std::os::windows::fs::{FileTimesExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use logseq_graph_windows_replace::{replace_with_backup, Outcome};

const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const GUESTS: &str = "*S-1-5-32-546";

fn created() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_000_000_000)
}

fn stream(path: &Path) -> PathBuf {
    let mut path = path.as_os_str().to_owned();
    path.push(":tag");
    path.into()
}

fn denies_guests(path: &Path) -> bool {
    let output = Command::new("icacls").arg(path).output().unwrap();
    String::from_utf8_lossy(&output.stdout).contains("(DENY)")
}

fn page(dir: &Path) -> (PathBuf, PathBuf) {
    drop(fs::remove_dir_all(dir));
    fs::create_dir_all(dir).unwrap();
    let target = dir.join("Page.md");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .attributes(FILE_ATTRIBUTE_HIDDEN)
        .open(&target)
        .unwrap();
    fs::write(&target, "old").unwrap();
    fs::write(stream(&target), "tag").unwrap();
    File::options()
        .write(true)
        .open(&target)
        .unwrap()
        .set_times(FileTimes::new().set_created(created()))
        .unwrap();
    let status = Command::new("icacls")
        .arg(&target)
        .args(["/deny", &format!("{GUESTS}:(R)")])
        .status()
        .unwrap();
    assert!(status.success());
    assert!(denies_guests(&target));
    let candidate = dir.join("candidate");
    fs::write(&candidate, "new").unwrap();
    (target, candidate)
}

fn lost(target: &Path) -> Vec<&'static str> {
    let metadata = fs::metadata(target).unwrap();
    let mut lost = Vec::new();
    if fs::read_to_string(target).unwrap() != "new" {
        lost.push("content");
    }
    if !denies_guests(target) {
        lost.push("explicit deny ACE");
    }
    if metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN == 0 {
        lost.push("hidden attribute");
    }
    if fs::read_to_string(stream(target)).ok().as_deref() != Some("tag") {
        lost.push("named stream");
    }
    if metadata.created().unwrap() != created() {
        lost.push("creation time");
    }
    lost
}

#[test]
fn a_replacement_keeps_the_page_metadata() {
    let dir = std::env::temp_dir().join(format!("windows-replace-meta-{}", std::process::id()));
    let (target, candidate) = page(&dir);
    assert!(matches!(
        replace_with_backup(&target, &candidate, &dir.join("backup")).unwrap(),
        Outcome::Replaced
    ));
    assert_eq!(lost(&target), Vec::<&str>::new());
    assert_eq!(fs::read_to_string(dir.join("backup")).unwrap(), "old");
    fs::remove_dir_all(dir).unwrap();
}
