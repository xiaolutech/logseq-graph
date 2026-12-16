//! Integration tests for typed page filtering.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use logseq_graph::domain::{
    DateBound, DateSelection, JournalDate, PageFilter, PageFilterError, PageKind,
    PagePropertyDateFilter,
};
use logseq_graph::engine::{EngineError, Freshness, Graph, OpenOptions, SharedGraph};

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(label: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "logseq-graph-page-filter-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("pages")).expect("pages dir");
        fs::create_dir_all(root.join("journals")).expect("journals dir");
        fs::create_dir_all(root.join("logseq")).expect("logseq dir");
        Self { root }
    }

    fn write(&self, relative: &str, content: &str) {
        let path = self.root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parent dir");
        }
        fs::write(path, content).expect("write file");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn day(year: i64, month: u32, day: u32) -> JournalDate {
    JournalDate::new(year, month, day).expect("valid day")
}

#[test]
fn filters_regular_journals_derived_and_custom_journal_title_format() {
    let fixture = Fixture::new("custom-format");
    fixture.write(
        "logseq/config.edn",
        "{:journal/page-title-format \"yyyy/MM/dd\"}\n",
    );
    fixture.write(
        "pages/Stale.md",
        "verified:: [[2026/01/05]]\n\n- references [[GhostPage]]\n",
    );
    fixture.write(
        "pages/Fresh.md",
        "verified:: [[2026/03/20]]\nverified:: [[2026/01/01]]\n\n- latest is March\n",
    );
    fixture.write("pages/Unverified.md", "owner:: ops\n\n- missing verified\n");
    fixture.write(
        "pages/PlainText.md",
        "verified:: 2026/01/05\n\n- plain text, not a ref\n",
    );
    fixture.write("journals/2026_03_20.md", "- journal entry\n");

    let mut graph = Graph::open(OpenOptions::new(
        &fixture.root,
        fixture.root.join(".cache/index.sqlite"),
    ))
    .expect("open graph");

    // Regular file-backed pages missing `verified`.
    let missing = graph
        .filter_pages(
            &PageFilter::new(20)
                .with_kind(PageKind::Page)
                .with_has_file(true)
                .without_property("Verified"),
        )
        .expect("missing verified");
    let names: Vec<_> = missing
        .into_value()
        .pages()
        .iter()
        .map(|p| p.name().to_owned())
        .collect();
    assert_eq!(names, vec!["Unverified"]);

    // Regular file-backed pages whose latest `verified` journal date is <= 2026-02-01.
    // Note: [[2026/01/05]] has NO journal file on disk, so this proves Plan B projection resolved
    // the custom `:journal/page-title-format` at projection time.
    let stale = graph
        .filter_pages(
            &PageFilter::new(20)
                .with_kind(PageKind::Page)
                .with_has_file(true)
                .with_date_filter(PagePropertyDateFilter::new(
                    "verified",
                    DateSelection::Latest,
                    None,
                    Some(DateBound::inclusive(day(2026, 2, 1))),
                )),
        )
        .expect("stale verified");
    let stale_names: Vec<_> = stale
        .into_value()
        .pages()
        .iter()
        .map(|p| p.name().to_owned())
        .collect();
    assert_eq!(stale_names, vec!["Stale"]);

    // Derived no-file pages via `reads(Freshness::CheckNow)` and `SharedGraph::read`.
    let derived = graph
        .reads(Freshness::CheckNow)
        .filter_pages(&PageFilter::new(20).with_has_file(false))
        .expect("derived pages");
    let derived_names: Vec<_> = derived
        .into_value()
        .pages()
        .iter()
        .map(|p| p.name().to_owned())
        .collect();
    assert!(derived_names.contains(&"GhostPage".to_owned()));

    let shared = SharedGraph::new(graph).expect("shared graph");
    let pooled = shared
        .read(|handle| {
            handle
                .default_reads()
                .filter_pages(&PageFilter::new(20).with_kind(PageKind::Journal))
        })
        .expect("pooled read");
    assert_eq!(
        pooled
            .into_value()
            .pages()
            .iter()
            .map(|p| p.name().to_owned())
            .collect::<Vec<_>>(),
        vec!["2026/03/20"]
    );
}

#[test]
fn validates_invalid_filter_before_freshness_scan() {
    let fixture = Fixture::new("validate-first");
    fixture.write("pages/Alpha.md", "- hello\n");
    let mut graph = Graph::open(OpenOptions::new(
        &fixture.root,
        fixture.root.join(".cache/index.sqlite"),
    ))
    .expect("open graph");

    let invalid = PageFilter::new(10).with_date_filter(PagePropertyDateFilter::new(
        "verified",
        DateSelection::Latest,
        Some(DateBound::inclusive(day(2026, 5, 1))),
        Some(DateBound::inclusive(day(2026, 4, 1))),
    ));
    let err = graph
        .reads(Freshness::CheckNow)
        .filter_pages(&invalid)
        .expect_err("reversed bounds must fail");
    assert!(matches!(
        err,
        EngineError::InvalidPageFilter(PageFilterError::InvalidDateBounds { .. })
    ));
}
