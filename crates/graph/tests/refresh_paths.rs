//! Refreshing the index from a set of changed paths, one file at a time.
//!
//! A scan re-lists the graph and stats every file; a refresh is given the paths a caller already
//! knows changed. These tests pin the two properties that make that worth doing: a refresh touches
//! only the paths it was given (other pages keep their revision), and it refuses to run when
//! `logseq/config.edn` changed, because page names are derived from the configuration and only a
//! full scan can re-derive them.
//!
//! Every read here uses `Freshness::LastScan`: a refresh must leave the index answerable at its own
//! result, so a read that does not scan is the assertion that the refresh itself applied the change.

use std::path::PathBuf;
use std::time::SystemTime;

use logseq_graph::engine::{EngineError, Freshness, Graph};
use logseq_graph::index::Index;

mod support;

use support::TempGraph;

/// One path, in the coordinate system a refresh takes.
fn path(relative: &str) -> PathBuf {
    PathBuf::from(relative)
}

/// Block count of a page as the index holds it, without scanning the files again.
fn block_count_without_scan(graph: &mut Graph, page: &str) -> u32 {
    graph
        .reads(Freshness::LastScan)
        .page_tree(page)
        .expect("query the page tree")
        .present()
        .expect("the page is projected")
        .page()
        .block_count()
}

/// Revision the index is at, read without scanning the files again.
fn revision_without_scan(graph: &mut Graph) -> u64 {
    graph
        .reads(Freshness::LastScan)
        .metadata()
        .expect("read metadata")
        .value()
        .revision()
}

/// Revision of one page's rows, read without scanning the files again.
fn page_revision(graph: &mut Graph, page: &str) -> u64 {
    graph
        .reads(Freshness::LastScan)
        .page_metadata(page)
        .expect("query page metadata")
        .present()
        .expect("the page is projected")
        .revision()
}

fn page_path(graph: &mut Graph, page: &str) -> PathBuf {
    let index = graph
        .index_storage_path()
        .expect("index path")
        .expect("file index");
    Index::open_at(index)
        .expect("open index")
        .page_file(page)
        .expect("find page file")
        .expect("file-backed page")
}

#[test]
fn case_only_rename_transfers_ownership_on_watcher_refresh_and_rescan() {
    for watcher in [true, false] {
        let fixture = TempGraph::new("refresh-case-only-rename");
        fixture.write("pages/lowercase.md", "- a\n");
        let mut graph = fixture.open();
        let generation = graph
            .index_storage_path()
            .expect("index path")
            .expect("file index")
            .to_owned();
        fixture.rename("pages/lowercase.md", "pages/swap.md");
        fixture.rename("pages/swap.md", "pages/LowerCase.md");

        if watcher {
            graph
                .refresh_paths(&[path("pages/LowerCase.md"), path("pages/lowercase.md")])
                .expect("refresh rename, even when the new path arrives first");
        } else {
            graph.rescan().expect("rescan the case-only rename");
            assert_eq!(
                graph.index_storage_path().expect("index path"),
                Some(generation.as_path())
            );
        }
        assert_eq!(
            page_path(&mut graph, "lowercase"),
            path("pages/LowerCase.md")
        );
        assert_eq!(block_count_without_scan(&mut graph, "lowercase"), 1);
    }
}

#[test]
fn duplicate_page_titles_keep_logseqs_first_file_and_promote_the_other_on_removal() {
    let fixture = TempGraph::new("refresh-duplicate-title");
    fixture.write("pages/z.md", "- one\n- two\n");
    let mut graph = fixture.open();
    fixture.write("pages/a.md", "title:: Z\n\n- winner\n");
    graph
        .refresh_paths(&[path("pages/a.md")])
        .expect("refresh the duplicate title");
    assert_eq!(page_path(&mut graph, "z"), path("pages/a.md"));
    assert_eq!(block_count_without_scan(&mut graph, "z"), 1);

    graph
        .reads(Freshness::VerifyContent)
        .pages()
        .expect("rebuild with both files");
    assert_eq!(page_path(&mut graph, "z"), path("pages/a.md"));

    fixture.remove("pages/a.md");
    graph
        .refresh_paths(&[path("pages/a.md")])
        .expect("refresh after the winning file was deleted");
    assert_eq!(page_path(&mut graph, "z"), path("pages/z.md"));
    assert_eq!(block_count_without_scan(&mut graph, "z"), 2);
}

#[test]
fn encoded_names_and_journal_titles_collide_without_breaking_projection() {
    let fixture = TempGraph::new("refresh-filename-collisions");
    fixture.write("pages/a___b.md", "- other\n- blocks\n");
    fixture.write("pages/a%2Fb.md", "- winner\n");
    fixture.write("pages/Aug 13th, 2026.md", "- regular page\n");
    fixture.write("journals/2026_08_13.md", "- journal\n");
    let mut graph = fixture.open();
    assert_eq!(page_path(&mut graph, "a/b"), path("pages/a%2Fb.md"));
    assert_eq!(
        page_path(&mut graph, "Aug 13th, 2026"),
        path("journals/2026_08_13.md")
    );
}

#[test]
fn pages_can_exchange_titles_in_one_rescan() {
    let fixture = TempGraph::new("refresh-title-swap");
    fixture.write("pages/a.md", "title:: One\n\n- one\n");
    fixture.write("pages/b.md", "title:: Two\n\n- two\n");
    let mut graph = fixture.open();
    let one = graph.page_blocks("One").unwrap().into_value().unwrap()[0]
        .selector()
        .clone();
    let two = graph.page_blocks("Two").unwrap().into_value().unwrap()[0]
        .selector()
        .clone();
    fixture.write("pages/a.md", "title:: Two\n\n- one\n");
    fixture.write("pages/b.md", "title:: One\n\n- two\n");
    graph.rescan().expect("rescan both title changes");
    assert_eq!(page_path(&mut graph, "One"), path("pages/b.md"));
    assert_eq!(page_path(&mut graph, "Two"), path("pages/a.md"));
    assert_eq!(
        graph.page_blocks("Two").unwrap().into_value().unwrap()[0].selector(),
        &one
    );
    assert_eq!(
        graph.page_blocks("One").unwrap().into_value().unwrap()[0].selector(),
        &two
    );
}

#[test]
fn a_case_only_title_edit_and_a_reference_only_page_do_not_need_reconciliation() {
    let fixture = TempGraph::new("refresh-title-case-and-reference");
    fixture.write("pages/a.md", "title:: lowercase\n\n- [[ref only]]\n");
    let mut graph = fixture.open();
    let revision = revision_without_scan(&mut graph);
    fixture.write(
        "pages/a.md",
        "title:: LowerCase\n\n- changed [[ref only]]\n",
    );
    fixture.write("pages/ref only.md", "- materialized\n");
    let report = graph
        .refresh_paths(&[path("pages/a.md"), path("pages/ref only.md")])
        .expect("refresh independent page rows");
    assert_eq!(report.projected(), 2);
    assert_eq!(revision_without_scan(&mut graph), revision + 2);
    assert_eq!(page_path(&mut graph, "lowercase"), path("pages/a.md"));
    assert_eq!(page_path(&mut graph, "ref only"), path("pages/ref only.md"));
}

#[test]
fn distinct_case_variants_keep_the_first_file_on_case_sensitive_filesystems() {
    let fixture = TempGraph::new("refresh-distinct-case");
    fixture.write("pages/example.md", "- lowercase\n");
    if fixture.graph_root().join("pages/Example.md").exists() {
        return;
    }

    let mut graph = fixture.open();
    fixture.write("pages/Example.md", "- uppercase\n");
    graph.rescan().expect("rescan distinct case variants");
    assert_eq!(page_path(&mut graph, "example"), path("pages/Example.md"));
    assert_eq!(
        graph.skipped_pages().collect::<Vec<_>>(),
        [path("pages/example.md")]
    );
}

#[test]
fn refreshing_a_changed_file_projects_only_that_page() {
    let graph = TempGraph::new("refresh-changed");
    graph.write("pages/alpha.md", "- a\n");
    graph.write("pages/beta.md", "- b\n");
    let mut opened = graph.open();
    assert_eq!(revision_without_scan(&mut opened), 2);
    let alpha_revision = page_revision(&mut opened, "alpha");
    let beta_revision = page_revision(&mut opened, "beta");

    graph.write("pages/alpha.md", "- a\n\t- a2\n");
    let report = opened
        .refresh_paths(&[path("pages/alpha.md")])
        .expect("refresh the changed file");

    assert_eq!(report.paths(), 1);
    assert_eq!(report.projected(), 1);
    assert_eq!(report.baseline_refreshed(), 0);
    assert_eq!(report.removed(), 0);
    assert_eq!(report.unchanged(), 0);
    assert_eq!(report.absent(), 0);

    // The page the refresh projected advanced once, and it is the one the read sees.
    assert_eq!(block_count_without_scan(&mut opened, "alpha"), 2);
    assert_eq!(revision_without_scan(&mut opened), 3);
    assert!(
        page_revision(&mut opened, "alpha") > alpha_revision,
        "the refreshed page must carry a newer revision"
    );
    assert_eq!(
        page_revision(&mut opened, "beta"),
        beta_revision,
        "a page the refresh did not name must keep its revision"
    );
}

#[test]
fn a_touched_file_with_unchanged_bytes_only_refreshes_its_baseline() {
    let graph = TempGraph::new("refresh-baseline");
    graph.write("pages/alpha.md", "- a\n");
    let mut opened = graph.open();
    assert_eq!(revision_without_scan(&mut opened), 1);

    // Same bytes, different stat: the baseline no longer matches, so the file is read and
    // fingerprinted, and only its baseline moves.
    graph.set_modified("pages/alpha.md", SystemTime::UNIX_EPOCH);

    let report = opened
        .refresh_paths(&[path("pages/alpha.md")])
        .expect("refresh the touched file");

    assert_eq!(report.projected(), 1);
    assert_eq!(
        report.baseline_refreshed(),
        1,
        "the report must say the projection only moved the baseline"
    );
    assert_eq!(
        revision_without_scan(&mut opened),
        1,
        "an unchanged page must not advance the revision"
    );
}

#[test]
fn refreshing_a_file_the_index_already_matches_changes_nothing() {
    let graph = TempGraph::new("refresh-unchanged");
    graph.write("pages/alpha.md", "- a\n");
    let mut opened = graph.open();
    let revision = revision_without_scan(&mut opened);

    let report = opened
        .refresh_paths(&[path("pages/alpha.md")])
        .expect("refresh the untouched file");

    assert_eq!(report.unchanged(), 1);
    assert_eq!(report.projected(), 0);
    assert_eq!(revision_without_scan(&mut opened), revision);
}

#[test]
fn refreshing_a_deleted_file_removes_its_page() {
    let graph = TempGraph::new("refresh-deleted");
    graph.write("pages/alpha.md", "- a\n");
    graph.write("pages/beta.md", "- b\n");
    let mut opened = graph.open();
    assert_eq!(revision_without_scan(&mut opened), 2);
    let beta_revision = page_revision(&mut opened, "beta");

    graph.remove("pages/alpha.md");
    let report = opened
        .refresh_paths(&[path("pages/alpha.md")])
        .expect("refresh the deleted file");

    assert_eq!(report.removed(), 1);
    assert_eq!(report.projected(), 0);
    assert!(
        opened
            .reads(Freshness::LastScan)
            .page_tree("alpha")
            .expect("query the removed page")
            .present()
            .is_none(),
        "the removed page must be gone from the index"
    );
    assert_eq!(
        revision_without_scan(&mut opened),
        3,
        "removing a page advances the revision once"
    );
    assert_eq!(
        page_revision(&mut opened, "beta"),
        beta_revision,
        "a page the refresh did not name must keep its revision"
    );
}

#[test]
fn refreshing_a_new_file_projects_it() {
    let graph = TempGraph::new("refresh-new");
    graph.write("pages/alpha.md", "- a\n");
    let mut opened = graph.open();
    assert_eq!(revision_without_scan(&mut opened), 1);

    graph.write("pages/gamma.md", "- g\n");
    let report = opened
        .refresh_paths(&[path("pages/gamma.md")])
        .expect("refresh the new file");

    assert_eq!(report.projected(), 1);
    assert_eq!(block_count_without_scan(&mut opened, "gamma"), 1);
    assert_eq!(revision_without_scan(&mut opened), 2);
}

#[test]
#[cfg(windows)]
fn either_windows_separator_refreshes_created_modified_and_deleted_pages() {
    let graph = TempGraph::new("refresh-windows-separators");
    let mut opened = graph.open();
    let relative = "pages/alpha.md";

    for spelling in [relative, r"pages\alpha.md"] {
        let paths = [path(spelling)];
        graph.write(relative, "- first\n");
        let report = opened.refresh_paths(&paths).expect("refresh creation");
        assert_eq!(report.projected(), 1);
        assert_eq!(block_count_without_scan(&mut opened, "alpha"), 1);

        graph.write(relative, "- first\n- second\n");
        let report = opened.refresh_paths(&paths).expect("refresh modification");
        assert_eq!(report.projected(), 1);
        assert_eq!(block_count_without_scan(&mut opened, "alpha"), 2);

        graph.remove(relative);
        let report = opened.refresh_paths(&paths).expect("refresh deletion");
        assert_eq!(report.removed(), 1, "{spelling}");
        assert!(opened
            .reads(Freshness::LastScan)
            .page_tree("alpha")
            .expect("query the removed page")
            .present()
            .is_none());
    }
}

#[test]
fn one_call_with_a_changed_and_an_unchanged_path_advances_the_revision_once() {
    let graph = TempGraph::new("refresh-mixed");
    graph.write("pages/alpha.md", "- a\n");
    graph.write("pages/beta.md", "- b\n");
    let mut opened = graph.open();
    assert_eq!(revision_without_scan(&mut opened), 2);
    let beta_revision = page_revision(&mut opened, "beta");

    graph.write("pages/alpha.md", "- a\n- a2\n");
    let report = opened
        .refresh_paths(&[path("pages/alpha.md"), path("pages/beta.md")])
        .expect("refresh both paths");

    assert_eq!(report.paths(), 2);
    assert_eq!(report.projected(), 1);
    assert_eq!(report.unchanged(), 1);
    assert_eq!(
        revision_without_scan(&mut opened),
        3,
        "only the changed path may advance the revision, and only once"
    );
    assert_eq!(page_revision(&mut opened, "beta"), beta_revision);
}

#[test]
fn two_changed_paths_advance_the_revision_once_each() {
    let graph = TempGraph::new("refresh-two-changed");
    graph.write("pages/alpha.md", "- a\n");
    graph.write("pages/beta.md", "- b\n");
    let mut opened = graph.open();
    assert_eq!(revision_without_scan(&mut opened), 2);

    graph.write("pages/alpha.md", "- a\n- a2\n");
    graph.write("pages/beta.md", "- b\n- b2\n");
    let report = opened
        .refresh_paths(&[path("pages/alpha.md"), path("pages/beta.md")])
        .expect("refresh both changed paths");

    assert_eq!(report.projected(), 2);
    assert_eq!(
        revision_without_scan(&mut opened),
        4,
        "one replacement per path, not one per call"
    );
}

#[test]
fn a_path_that_was_never_projected_is_reported_absent_and_changes_nothing() {
    let graph = TempGraph::new("refresh-absent");
    graph.write("pages/alpha.md", "- a\n");
    let mut opened = graph.open();
    assert_eq!(revision_without_scan(&mut opened), 1);

    let report = opened
        .refresh_paths(&[path("pages/never.md"), path("pages/also-never.md")])
        .expect("refresh paths nothing ever backed");

    assert_eq!(report.paths(), 2);
    assert_eq!(report.absent(), 2);
    assert_eq!(revision_without_scan(&mut opened), 1);
}

#[test]
fn a_configuration_change_refuses_the_refresh_and_leaves_every_row_alone() {
    let graph = TempGraph::new("refresh-config");
    graph.write("journals/2026_08_13.md", "- j\n");
    let mut opened = graph.open();
    // Logseq's default `:journal/page-title-format` renders the date as a title.
    assert_eq!(block_count_without_scan(&mut opened, "Aug 13th, 2026"), 1);

    // The journal file is untouched; only the configuration moved, which renames the page.
    graph.write_config("{:journal/page-title-format \"yyyy-MM-dd\"}");

    let failure = opened
        .refresh_paths(&[path("journals/2026_08_13.md")])
        .expect_err("a refresh under a changed configuration must be refused");
    assert!(
        matches!(failure, EngineError::ConfigurationChanged),
        "expected a configuration refusal, got {failure:?}"
    );

    // Nothing was projected under the new name and nothing was deleted: the refusal precedes every
    // write, so the index still holds exactly the rows the old configuration produced. The refusal
    // marks the handle stale, so the rows are read as they are with `AllowStale`.
    assert_eq!(
        opened
            .reads(Freshness::AllowStale)
            .page_tree("Aug 13th, 2026")
            .expect("query the old title")
            .present()
            .expect("the old page is still projected")
            .page()
            .block_count(),
        1
    );
    assert!(
        opened
            .reads(Freshness::AllowStale)
            .page_tree("2026-08-13")
            .expect("query the new title")
            .present()
            .is_none(),
        "the refused refresh must not project anything under the new name"
    );
    assert_eq!(
        opened
            .reads(Freshness::AllowStale)
            .metadata()
            .expect("read metadata")
            .value()
            .revision(),
        1,
        "the refused refresh must not advance the revision"
    );

    // A full scan is the documented fallback, and it re-derives the name.
    assert_eq!(
        opened
            .reads(Freshness::CheckNow)
            .page_tree("2026-08-13")
            .expect("the check must succeed")
            .present()
            .expect("the journal is projected under its new name")
            .page()
            .block_count(),
        1
    );
    assert!(
        opened
            .page_tree("Aug 13th, 2026")
            .expect("query the old title")
            .present()
            .is_none(),
        "the title the old configuration produced must be gone"
    );
}
