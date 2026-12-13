//! A file another writer creates while a page is being replaced must survive the replacement.

#![cfg(windows)]

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use logseq_graph_windows_replace::replace_with_backup;

fn scratch() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("windows-replace-{}", std::process::id()));
    drop(fs::remove_dir_all(&dir));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn contents(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| fs::read_to_string(entry.unwrap().path()).ok())
        .collect()
}

#[test]
fn a_page_created_during_the_replacement_is_never_overwritten() {
    let dir = scratch();
    let target = dir.join("Page.md");
    fs::write(&target, "base").unwrap();
    let created = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let (target, created, stop) = (target.clone(), Arc::clone(&created), Arc::clone(&stop));
        std::thread::spawn(move || {
            let mut serial = 0_u64;
            while !stop.load(Ordering::Relaxed) {
                // Succeeds only while the page is missing, which is the replacement's window.
                let Ok(mut file) = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&target)
                else {
                    continue;
                };
                let text = format!("external {serial}");
                file.write_all(text.as_bytes()).unwrap();
                drop(file);
                created.lock().unwrap().push(text);
                serial += 1;
            }
        })
    };

    let started = Instant::now();
    let mut round = 0_u64;
    while started.elapsed() < Duration::from_secs(3) {
        let candidate = dir.join(format!("candidate-{round}"));
        let backup = dir.join(format!("backup-{round}"));
        fs::write(&candidate, format!("replacement {round}")).unwrap();
        drop(replace_with_backup(&target, &candidate, &backup));
        round += 1;
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();

    let kept = contents(&dir);
    let created = created.lock().unwrap();
    let lost: Vec<_> = created.iter().filter(|text| !kept.contains(text)).collect();
    assert!(
        lost.is_empty(),
        "{} of {} external pages lost over {round} replacements: {lost:?}",
        lost.len(),
        created.len()
    );
    eprintln!(
        "{} external pages kept over {round} replacements",
        created.len()
    );
    fs::remove_dir_all(dir).unwrap();
}
