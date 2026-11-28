//! Measure shadow rebuild lock hold, concurrent writer wait, and total rebuild time.
//!
//! `cargo run --release --example shadow_publish -- <page-count> [--work-dir <dir>]`
//!
//! Generates a deterministic synthetic graph of `<page-count>` flat Markdown pages plus one writer
//! target page (or reuses an existing graph in `--work-dir` when already populated), opens it once
//! to build the initial index, then toggles `logseq/config.edn` to force a full shadow rebuild via
//! `Graph::rescan`.
//!
//! While the rebuild runs:
//! - A lock-probe thread samples `WriteLock::acquire(..., None)` every 500 us to measure the
//!   longest continuous write-lock hold.
//! - A concurrent writer performs one mid-build append (verifying writes do not wait for shadow
//!   build) and then fires a publication-window append as soon as the probe observes the final
//!   publish lock, measuring worst-case writer wait.
//! - A concurrent reader continuously reads `page-0000000` and asserts revision monotonicity and
//!   complete generation visibility.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use logseq_graph::engine::{Graph, OpenOptions};
use logseq_graph::source::WriteLock;

struct TempDir {
    path: PathBuf,
    cleanup: bool,
}

impl TempDir {
    fn new(custom: Option<PathBuf>, page_count: usize) -> Result<Self, Box<dyn std::error::Error>> {
        if let Some(path) = custom {
            fs::create_dir_all(&path)?;
            return Ok(Self {
                path,
                cleanup: false,
            });
        }
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = std::env::temp_dir().join(format!(
            "logseq-shadow-publish-{page_count}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self {
            path,
            cleanup: true,
        })
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn generate_graph(root: &Path, page_count: usize) -> Result<bool, Box<dyn std::error::Error>> {
    let pages_dir = root.join("pages");
    let logseq_dir = root.join("logseq");
    let sentinel = pages_dir.join(format!("page-{:07}.md", page_count.saturating_sub(1)));
    if page_count > 0 && sentinel.exists() && pages_dir.join("writer-target.md").exists() {
        return Ok(false);
    }
    fs::create_dir_all(&pages_dir)?;
    fs::create_dir_all(&logseq_dir)?;
    fs::write(pages_dir.join("writer-target.md"), "- initial\n")?;
    for i in 0..page_count {
        let name = format!("page-{i:07}.md");
        let content = format!("- block {i}\n");
        fs::write(pages_dir.join(name), content)?;
    }
    Ok(true)
}

fn toggle_config(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let config_path = root.join("logseq/config.edn");
    let current = fs::read_to_string(&config_path).unwrap_or_default();
    let next = if current.contains("yyyy-MM-dd") {
        "{:journal/page-title-format \"yyyy/MM/dd\"}"
    } else {
        "{:journal/page-title-format \"yyyy-MM-dd\"}"
    };
    fs::write(config_path, next)?;
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return Err("usage: shadow_publish <page-count> [--work-dir <dir>]".into());
    }
    let page_count: usize = args[0].parse()?;
    let work_dir = match args.get(1).map(String::as_str) {
        Some("--work-dir") => Some(PathBuf::from(
            args.get(2).ok_or("--work-dir requires a path")?,
        )),
        Some(other) => return Err(format!("unknown argument: {other}").into()),
        None => None,
    };

    let dir = TempDir::new(work_dir, page_count)?;
    let graph_root = dir.path.join("graph");
    let index_path = dir.path.join("index.db");

    let gen_start = Instant::now();
    let generated = generate_graph(&graph_root, page_count)?;
    let gen_ms = gen_start.elapsed().as_secs_f64() * 1000.0;

    let open_start = Instant::now();
    let mut scanner = Graph::open(OpenOptions::new(&graph_root, &index_path))?;
    let open_ms = open_start.elapsed().as_secs_f64() * 1000.0;

    let mut writer = Graph::open(OpenOptions::new(&graph_root, &index_path))?;
    let mut reader = Graph::open(OpenOptions::new(&graph_root, &index_path))?;
    let lock_dir = fs::canonicalize(&graph_root)?;
    let initial_blocks = writer
        .page_metadata("writer-target")?
        .present()
        .ok_or("writer-target missing")?
        .block_count();

    toggle_config(&graph_root)?;

    let done = Arc::new(AtomicBool::new(false));
    let mid_write_done = Arc::new(AtomicBool::new(false));
    let (publish_tx, publish_rx) = mpsc::channel::<()>();

    // 1. Lock-hold sampler thread (500 us polling of WriteLock::acquire(..., None)).
    let probe_done = Arc::clone(&done);
    let probe_mid_done = Arc::clone(&mid_write_done);
    let probe_lock_dir = lock_dir.clone();
    let probe = thread::spawn(move || {
        let mut busy_since: Option<Instant> = None;
        let mut max_hold = Duration::ZERO;
        let mut total_busy = Duration::ZERO;
        let mut fired_publish_write = false;
        while !probe_done.load(Ordering::Acquire) {
            match WriteLock::acquire(&probe_lock_dir, None) {
                Ok(guard) => {
                    drop(guard);
                    if let Some(since) = busy_since.take() {
                        let hold = since.elapsed();
                        total_busy += hold;
                        if hold > max_hold {
                            max_hold = hold;
                        }
                    }
                }
                Err(_) => {
                    busy_since.get_or_insert_with(Instant::now);
                    if !fired_publish_write && probe_mid_done.load(Ordering::Acquire) {
                        fired_publish_write = true;
                        let _ = publish_tx.send(());
                    }
                }
            }
            thread::sleep(Duration::from_micros(500));
        }
        if let Some(since) = busy_since.take() {
            let hold = since.elapsed();
            total_busy += hold;
            if hold > max_hold {
                max_hold = hold;
            }
        }
        (max_hold, total_busy, fired_publish_write)
    });

    // 2. Concurrent writer: one mid-build write + one publish-window write triggered by the probe.
    let writer_mid_done = Arc::clone(&mid_write_done);
    let writer_thread = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        let mid_start = Instant::now();
        let mid_ok = writer
            .append_block("writer-target", "mid-build write")
            .is_ok();
        let mid_ms = mid_start.elapsed().as_secs_f64() * 1000.0;
        writer_mid_done.store(true, Ordering::Release);

        let mut publish_write_ms = None;
        let mut publish_write_ok = None;
        if publish_rx.recv().is_ok() {
            let started = Instant::now();
            let ok = writer
                .append_block("writer-target", "publish-window write")
                .is_ok();
            publish_write_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
            publish_write_ok = Some(ok);
        }
        (writer, mid_ok, mid_ms, publish_write_ok, publish_write_ms)
    });

    // 3. Concurrent reader verifying generation monotonicity and completeness.
    let reader_done = Arc::clone(&done);
    let reader_thread = thread::spawn(move || {
        let mut reads = 0usize;
        let mut prev_rev = 0u64;
        while !reader_done.load(Ordering::Acquire) {
            if let Ok(meta) = reader.page_metadata("page-0000000") {
                assert!(meta.meta().revision() >= prev_rev);
                prev_rev = meta.meta().revision();
                if let Some(page) = meta.present() {
                    assert_eq!(page.block_count(), 1);
                }
                reads += 1;
            }
            thread::sleep(Duration::from_millis(5));
        }
        reads
    });

    let rebuild_start = Instant::now();
    let rebuild_result = scanner.rescan();
    let rebuild_ms = rebuild_start.elapsed().as_secs_f64() * 1000.0;
    done.store(true, Ordering::Release);

    let (max_hold, total_busy, saw_publish_lock) = probe.join().expect("probe thread");
    let (mut writer, mid_ok, mid_ms, pub_ok, pub_ms) = writer_thread.join().expect("writer thread");
    let reader_reads = reader_thread.join().expect("reader thread");

    rebuild_result?;

    let expected_added = usize::from(mid_ok) + usize::from(pub_ok.unwrap_or(false));
    let final_blocks = writer
        .page_metadata("writer-target")?
        .present()
        .ok_or("writer-target missing")?
        .block_count();
    assert_eq!(
        usize::try_from(final_blocks)?,
        usize::try_from(initial_blocks)? + expected_added,
        "all concurrent writes must survive publication"
    );

    println!(
        "pages={page_count} generated={generated} gen_ms={gen_ms:.1} open_ms={open_ms:.1} \
         rebuild_ms={rebuild_ms:.1} max_lock_hold_ms={:.2} total_lock_busy_ms={:.2} \
         saw_publish_lock={saw_publish_lock} mid_write_ok={mid_ok} mid_write_ms={mid_ms:.2} \
         pub_write_ok={pub_ok:?} pub_write_ms={:.2} reader_reads={reader_reads}",
        max_hold.as_secs_f64() * 1000.0,
        total_busy.as_secs_f64() * 1000.0,
        pub_ms.unwrap_or(0.0),
    );
    Ok(())
}
