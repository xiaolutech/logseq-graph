//! Differential tests against the official Logseq graph parser's answers.
//!
//! Two pinned fixtures live under `fixtures/corpus/`:
//!
//! 1. `fixtures/corpus/docs-v0.9.2.json` — what `logseq/og` (`6e7afa8eb040686ff057156ee877193b581dd369`)
//!    answered for `logseq/docs` at tag `v0.9.2` (274 Markdown pages, 5,189 content blocks),
//!    captured by `scripts/capture_corpus_parity.sh`. Because `logseq/docs` is AGPL-3.0 and this
//!    repository is MIT, this fixture holds digests and counts only, never corpus text. The tests
//!    against it run when `LOGSEQ_GRAPH_CORPUS` names a checkout of `logseq/docs@v0.9.2` and print
//!    `SKIP=` otherwise.
//! 2. `fixtures/corpus/public-graph/` + `fixtures/corpus/public-graph.json` — a small, MIT-licensed
//!    public file-graph committed in this repository and captured with the exact same pinned parser
//!    (`scripts/capture_corpus_parity.sh --public-fixture`). It covers Unicode, duplicate blocks,
//!    empty boundaries, deep nesting, bare/multi-word tags, orphan refs, paths/aliases, and no-file
//!    entities, and runs unconditionally in `cargo test`.
//!
//! Normalization invariants shared byte for byte with `scripts/corpus_parity.cljs`:
//!
//! - **A leading Markdown heading marker (`#{1,6} `) is removed from every block's text.**
//! - **A page's pre-block is not a content block.**
//! - **Ordered block trees are reconstructed from `(:block/parent, :block/left)`** on the official
//!   side and compared against `blocks ORDER BY preorder` here via both explicit node-by-node checks
//!   (on `public-graph`) and order-sensitive FNV-1a digests (`structure_digest`, `tree_digest`).
//! - **The legacy order-independent `digest`** (wrapping sum of per-block FNV-1a hashes) is kept
//!   for backward compatibility; [`ordered_digests_reject_reordering_and_reparenting_that_the_sum_digest_misses`]
//!   proves with synthetic counterexamples that the new ordered digests fail on sibling swaps and
//!   reparenting that the legacy sum digest misses.
//!
//! Everything that still differs is pinned explicitly by path and documented by rule class in
//! `docs/corpus-parity.md`, alongside the items that are not comparable today (`:block/path-refs`
//! and the raw global derived-entity set on `docs-v0.9.2`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use logseq_graph::domain::page_name_key;
use logseq_graph::engine::{Freshness, Graph, OpenOptions};
use logseq_graph::source::GraphSource;
use rusqlite::Connection;
use serde_json::Value;

mod support;

use support::TempGraph;

/// Environment variable that names the corpus checkout the fixture was captured from.
const GRAPH_ENV: &str = "LOGSEQ_GRAPH_CORPUS";

/// Pinned `logseq/docs@v0.9.2` digest fixture under `fixtures/corpus/`.
const FIXTURE: &str = "docs-v0.9.2.json";

/// Pinned MIT-licensed public fixture graph directory under `fixtures/corpus/`.
const PUBLIC_FIXTURE_DIR: &str = "public-graph";

/// Pinned official capture of `fixtures/corpus/public-graph/`.
const PUBLIC_FIXTURE_JSON: &str = "public-graph.json";

/// Pinned upstream parser commit recorded in every capture.
const PINNED_PARSER_COMMIT: &str = "6e7afa8eb040686ff057156ee877193b581dd369";

/// Content-block counts agree on every page of the corpus.
const BLOCK_COUNT_DIFFERENCES: &[(&str, u64, u64)] = &[];

/// Normalized block texts agree on every page of the corpus.
const BLOCK_TEXT_DIFFERENCES: &[&str] = &[];

/// Ordered tree structure (`structure_digest` and `tree_digest`) agrees on every page of the corpus.
const TREE_STRUCTURE_DIFFERENCES: &[&str] = &[];

/// Page aliases and page tags agree on every page of the corpus.
const PAGE_ALIAS_DIFFERENCES: &[&str] = &[];
const PAGE_TAG_DIFFERENCES: &[&str] = &[];

/// Corpus pages whose per-block page/tag ref digest (`refs_digest`) differs from `logseq/og`.
///
/// Every entry belongs to one of six recorded parser differences documented in
/// `docs/corpus-parity.md` (not fixed here; consumed by P1 and R1):
/// 1. Task markers (`TODO`, `DONE`, `NOW`, `LATER`, `CANCELED`) and priorities (`[#A]`..`[#C]`)
///    enter `:block/refs` in `logseq/og`, whereas `logseq-graph` stores them in `task_marker`/`priority`.
/// 2. Non-builtin block property keys (`description::`, `card-repeats::`, `author::`, ...) enter
///    `:block/refs` in `logseq/og`, whereas `logseq-graph` stores them in `block_properties`.
/// 3. `{{embed ((uuid))}}` enters `:block/refs` as a `:block/name` page ref in `logseq/og`.
/// 4. `{{query ...}}` / `{{cards ...}}` macro targets are scanned as `page_refs` here, not in `logseq/og`.
/// 5. `#+BEGIN_NOTE` / `#+BEGIN_IMPORTANT` / `#+BEGIN_TIP` / `#+BEGIN_QUOTE` callouts are parsed
///    for refs in `logseq/og`, whereas `logseq-graph` treats all `#+BEGIN_*` regions as opaque.
/// 6. Trailing whitespace inside `[[...]]` (`[[Clark Cui ]]`) is trimmed here, kept in `logseq/og`.
const BLOCK_PAGE_REF_DIFFERENCES: &[&str] = &[
    "journals/2021_02_20.md",
    "journals/2021_02_26.md",
    "pages/Advanced Queries.md",
    "pages/Advanced commands.md",
    "pages/Changelog.md",
    "pages/Changelog_07_09.md",
    "pages/ClojureScript Eval in a Block.md",
    "pages/Draw.md",
    "pages/Embed Media - Audio, Photos, Videos.md",
    "pages/Export.md",
    "pages/Features.md",
    "pages/Flashcards.md",
    "pages/Glossary.md",
    "pages/Import.md",
    "pages/Journals page.md",
    "pages/Knowledge Graph.md",
    "pages/Linked References.md",
    "pages/Markdown.md",
    "pages/Migrate to Logseq Beta.md",
    "pages/Namespaces.md",
    "pages/PDF highlights.md",
    "pages/Properties.md",
    "pages/Queries.md",
    "pages/Search.md",
    "pages/Tags.md",
    "pages/Tasks.md",
    "pages/Templates___Docs.md",
    "pages/Web.md",
    "pages/Whiteboard___Action Bar.md",
    "pages/Whiteboard___Toolbar.md",
    "pages/Youtube timestamp.md",
    "pages/Zotero.md",
    "pages/block_embed.md",
    "pages/changelog_06.md",
    "pages/examples.md",
    "pages/page_embed.md",
    "pages/setting___language.md",
    "pages/setting___preferred journal format.md",
    "pages/slide.md",
    "pages/templates.md",
    "pages/term___alias.md",
    "pages/term___backlink.md",
    "pages/term___block reference with label.md",
    "pages/term___embedded block.md",
    "pages/term___file link.md",
    "pages/term___page reference with label.md",
    "pages/term___web link.md",
    "pages/testimonials.md",
    "pages/tips_and_tricks.md",
    "pages/tutorial.md",
];

/// Corpus pages whose per-block UUID ref digest (`block_refs_digest`) differs from `logseq/og`.
///
/// Every entry is either a Markdown labeled block link (`[label](((uuid)))`) or a `((uuid))`
/// inside a `#+BEGIN_NOTE` / `#+BEGIN_IMPORTANT` callout region.
const BLOCK_UUID_REF_DIFFERENCES: &[&str] = &[
    "pages/Advanced Queries.md",
    "pages/Changelog.md",
    "pages/Filename format.md",
    "pages/Query Builder.md",
    "pages/term.page title.md",
    "pages/term___block reference with label.md",
];

/// One content block in preorder, comparable across both implementations.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OrderedBlock {
    preorder: u32,
    depth: u32,
    parent: Option<u32>,
    sibling_index: u32,
    text: String,
    refs: Vec<String>,
    block_refs: Vec<String>,
}

/// One page as the official parser answered it.
struct CapturedPage {
    name: String,
    blocks: u64,
    digest: String,
    structure_digest: String,
    tree_digest: String,
    refs_digest: String,
    block_refs_digest: String,
    aliases_digest: String,
    page_tags_digest: String,
    aliases: Vec<String>,
    page_tags: Vec<String>,
    block_tree: Vec<OrderedBlock>,
}

/// One page as this repository answers it.
struct LocalPage {
    name: String,
    blocks: u64,
    digest: String,
    structure_digest: String,
    tree_digest: String,
    refs_digest: String,
    block_refs_digest: String,
    aliases_digest: String,
    page_tags_digest: String,
    aliases: Vec<String>,
    page_tags: Vec<String>,
    block_tree: Vec<OrderedBlock>,
}

/// Workspace-level `fixtures/corpus` directory.
fn corpus_fixtures_dir() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest
        .ancestors()
        .map(|ancestor| ancestor.join("fixtures").join("corpus"))
        .find(|candidate| candidate.is_dir())
        .unwrap_or_else(|| panic!("no fixtures/corpus above {}", manifest.display()))
}

/// Decode a JSON fixture under `fixtures/corpus/`.
fn load_fixture_json(filename: &str) -> Value {
    let path = corpus_fixtures_dir().join(filename);
    let text = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "read {}: {error}; run scripts/capture_corpus_parity.sh",
            path.display()
        )
    });
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("decode {}: {error}", path.display()))
}

fn decode_string_array(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| item.as_str().expect("string element").to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Decode captured pages from a fixture JSON, keyed by graph-relative path.
fn decode_captured_pages(fixture: &Value) -> BTreeMap<String, CapturedPage> {
    fixture["pages"]
        .as_array()
        .expect("fixture pages")
        .iter()
        .map(|page| {
            let path = page["path"].as_str().expect("page path").to_owned();
            let block_tree = page
                .get("block_tree")
                .and_then(Value::as_array)
                .map(|nodes| {
                    nodes
                        .iter()
                        .map(|node| OrderedBlock {
                            preorder: node["preorder"].as_u64().expect("preorder") as u32,
                            depth: node["depth"].as_u64().expect("depth") as u32,
                            parent: node["parent"].as_u64().map(|value| value as u32),
                            sibling_index: node["sibling_index"].as_u64().expect("sibling_index")
                                as u32,
                            text: node["text"].as_str().expect("block text").to_owned(),
                            refs: decode_string_array(&node["refs"]),
                            block_refs: decode_string_array(&node["block_refs"]),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let captured = CapturedPage {
                name: page["name"].as_str().expect("page name").to_owned(),
                blocks: page["blocks"].as_u64().expect("page blocks"),
                digest: page["digest"].as_str().expect("page digest").to_owned(),
                structure_digest: page["structure_digest"]
                    .as_str()
                    .expect("page structure_digest")
                    .to_owned(),
                tree_digest: page["tree_digest"]
                    .as_str()
                    .expect("page tree_digest")
                    .to_owned(),
                refs_digest: page["refs_digest"]
                    .as_str()
                    .expect("page refs_digest")
                    .to_owned(),
                block_refs_digest: page["block_refs_digest"]
                    .as_str()
                    .expect("page block_refs_digest")
                    .to_owned(),
                aliases_digest: page["aliases_digest"]
                    .as_str()
                    .expect("page aliases_digest")
                    .to_owned(),
                page_tags_digest: page["page_tags_digest"]
                    .as_str()
                    .expect("page page_tags_digest")
                    .to_owned(),
                aliases: page
                    .get("aliases")
                    .map(decode_string_array)
                    .unwrap_or_default(),
                page_tags: page
                    .get("page_tags")
                    .map(decode_string_array)
                    .unwrap_or_default(),
                block_tree,
            };
            (path, captured)
        })
        .collect()
}

/// The captured `docs-v0.9.2` pages, keyed by graph-relative path.
fn captured() -> BTreeMap<String, CapturedPage> {
    decode_captured_pages(&load_fixture_json(FIXTURE))
}

/// The corpus root, or `None` when the variable is unset or empty.
fn graph_root() -> Option<PathBuf> {
    let value = std::env::var_os(GRAPH_ENV)?;
    if value.is_empty() {
        return None;
    }
    let root = PathBuf::from(value);
    assert!(
        root.is_dir(),
        "{GRAPH_ENV} names {}, which is not a directory",
        root.display()
    );
    Some(root)
}

/// FNV-1a, 64-bit, over the text's UTF-8 bytes.
///
/// The same function the capture script runs; [`fnv1a64_matches_the_published_vectors`] is what
/// makes the two comparable instead of coincidental.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn hex64(value: u64) -> String {
    format!("{value:016x}")
}

/// A block's text with a leading Markdown heading marker removed.
fn normalized(text: &str) -> &str {
    let hashes = text.bytes().take_while(|byte| *byte == b'#').count();
    if (1..=6).contains(&hashes) && text.as_bytes().get(hashes) == Some(&b' ') {
        &text[hashes + 1..]
    } else {
        text
    }
}

/// The legacy page digest: wrapping sum of every block's normalized-text hash, as 16 hex digits.
fn page_digest<'a>(texts: impl Iterator<Item = &'a str>) -> String {
    let sum = texts.fold(0_u64, |sum, text| {
        sum.wrapping_add(fnv1a64(normalized(text).as_bytes()))
    });
    hex64(sum)
}

/// Order- and topology-sensitive digest over `(preorder, depth, parent, sibling_index)`.
fn structure_digest(blocks: &[OrderedBlock]) -> String {
    let mut record = String::new();
    for block in blocks {
        match block.parent {
            Some(parent) => {
                let _ = writeln!(
                    record,
                    "{}\t{}\t{parent}\t{}",
                    block.preorder, block.depth, block.sibling_index
                );
            }
            None => {
                let _ = writeln!(
                    record,
                    "{}\t{}\t-\t{}",
                    block.preorder, block.depth, block.sibling_index
                );
            }
        }
    }
    hex64(fnv1a64(record.as_bytes()))
}

/// Order-, topology-, and text-sensitive digest over `(preorder, depth, parent, sibling_index, text_hash)`.
fn tree_digest(blocks: &[OrderedBlock]) -> String {
    let mut record = String::new();
    for block in blocks {
        let text_hash = hex64(fnv1a64(block.text.as_bytes()));
        match block.parent {
            Some(parent) => {
                let _ = writeln!(
                    record,
                    "{}\t{}\t{parent}\t{}\t{text_hash}",
                    block.preorder, block.depth, block.sibling_index
                );
            }
            None => {
                let _ = writeln!(
                    record,
                    "{}\t{}\t-\t{}\t{text_hash}",
                    block.preorder, block.depth, block.sibling_index
                );
            }
        }
    }
    hex64(fnv1a64(record.as_bytes()))
}

/// Order-sensitive digest over per-block page/tag refs in preorder.
fn refs_digest(blocks: &[OrderedBlock]) -> String {
    let mut record = String::new();
    for block in blocks {
        if !block.refs.is_empty() {
            let _ = writeln!(record, "{}\t{}", block.preorder, block.refs.join("\x1f"));
        }
    }
    hex64(fnv1a64(record.as_bytes()))
}

/// Order-sensitive digest over per-block UUID refs in preorder.
fn block_refs_digest(blocks: &[OrderedBlock]) -> String {
    let mut record = String::new();
    for block in blocks {
        if !block.block_refs.is_empty() {
            let _ = writeln!(
                record,
                "{}\t{}",
                block.preorder,
                block.block_refs.join("\x1f")
            );
        }
    }
    hex64(fnv1a64(record.as_bytes()))
}

fn list_digest(items: &[String]) -> String {
    hex64(fnv1a64(items.join("\n").as_bytes()))
}

/// Project a graph root into a temporary index and collect file pages plus derived no-file entities.
///
/// Copies the discovered files (and `logseq/config.edn` if present) into `scratch.graph_root()`
/// so opening the graph never writes `write.lock` into the checked-in fixture or corpus checkout.
fn project_graph(root: &Path, label: &str) -> (BTreeMap<String, LocalPage>, BTreeSet<String>) {
    let source = GraphSource::open(root).expect("open the graph");
    let files = source.discover().expect("discover the graph");
    let scratch = TempGraph::new(label);
    for file in &files {
        let rel = file.relative_path().to_string_lossy();
        let bytes = fs::read(file.path()).expect("read source file");
        scratch.write(&rel, bytes);
    }
    let config_path = root.join("logseq").join("config.edn");
    if config_path.is_file() {
        let bytes = fs::read(&config_path).expect("read logseq/config.edn");
        scratch.write("logseq/config.edn", bytes);
    }
    let mut graph = Graph::open(
        OpenOptions::new(scratch.graph_root(), scratch.index_path()).with_startup_scan(true),
    )
    .expect("open the graph index");

    let no_file_entities: BTreeSet<String> = graph
        .reads(Freshness::LastScan)
        .pages()
        .expect("list projected pages")
        .value()
        .iter()
        .filter(|page| !page.has_file())
        .map(|page| page_name_key(page.name()))
        .collect();

    let storage_path = graph
        .index_storage_path()
        .expect("resolve active index path")
        .expect("file-backed index")
        .to_path_buf();
    let conn = Connection::open(&storage_path).expect("open active SQLite generation");

    let mut page_stmt = conn
        .prepare("SELECT id, name, name_key FROM pages WHERE relative_path = ?1")
        .expect("prepare page lookup");
    let mut blocks_stmt = conn
        .prepare(
            "SELECT b.id, b.preorder, b.depth, p.preorder, b.sibling_index, b.text
               FROM blocks b
               LEFT JOIN blocks p ON p.id = b.parent_id
              WHERE b.page_id = ?1
              ORDER BY b.preorder",
        )
        .expect("prepare block lookup");
    let mut page_refs_stmt = conn
        .prepare("SELECT target_key FROM page_refs WHERE block_id = ?1")
        .expect("prepare page_refs lookup");
    let mut block_tags_stmt = conn
        .prepare("SELECT name_key FROM tags WHERE block_id = ?1")
        .expect("prepare tags lookup");
    let mut block_refs_stmt = conn
        .prepare("SELECT target_uuid FROM block_refs WHERE block_id = ?1")
        .expect("prepare block_refs lookup");
    let mut sym_aliases_stmt = conn
        .prepare(
            "SELECT name_key FROM page_claims WHERE page_id = ?1 AND kind = 'alias'
             UNION
             SELECT owner.name_key
               FROM page_claims claim
               JOIN pages owner ON owner.id = claim.page_id
              WHERE claim.name_key = ?2 AND claim.kind = 'alias'",
        )
        .expect("prepare alias lookup");
    let mut page_tags_stmt = conn
        .prepare("SELECT name_key FROM page_claims WHERE page_id = ?1 AND kind = 'tag'")
        .expect("prepare page_tags lookup");

    let mut pages = BTreeMap::new();
    for file in &files {
        let path = file.relative_path().to_string_lossy().into_owned();
        let (page_id, name, name_key): (i64, String, String) = page_stmt
            .query_row([&path], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap_or_else(|error| panic!("{path} has no projected page row: {error}"));

        let raw_blocks: Vec<(i64, u32, u32, Option<u32>, u32, String)> = blocks_stmt
            .query_map([page_id], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })
            .expect("query blocks")
            .map(|row| row.expect("decode block row"))
            .collect();

        let mut block_tree = Vec::with_capacity(raw_blocks.len());
        for (block_id, preorder, depth, parent, sibling_index, text) in raw_blocks {
            let mut combined_refs = BTreeSet::new();
            for row in page_refs_stmt
                .query_map([block_id], |row| row.get::<_, String>(0))
                .expect("query page_refs")
            {
                combined_refs.insert(row.expect("decode page_ref"));
            }
            for row in block_tags_stmt
                .query_map([block_id], |row| row.get::<_, String>(0))
                .expect("query block tags")
            {
                combined_refs.insert(row.expect("decode block tag"));
            }
            let block_refs: BTreeSet<String> = block_refs_stmt
                .query_map([block_id], |row| row.get::<_, String>(0))
                .expect("query block_refs")
                .map(|row| row.expect("decode block_ref"))
                .collect();

            block_tree.push(OrderedBlock {
                preorder,
                depth,
                parent,
                sibling_index,
                text: normalized(&text).to_owned(),
                refs: combined_refs.into_iter().collect(),
                block_refs: block_refs.into_iter().collect(),
            });
        }

        let aliases: Vec<String> = sym_aliases_stmt
            .query_map(rusqlite::params![page_id, name_key], |row| {
                row.get::<_, String>(0)
            })
            .expect("query aliases")
            .map(|row| row.expect("decode alias"))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let page_tags: Vec<String> = page_tags_stmt
            .query_map([page_id], |row| row.get::<_, String>(0))
            .expect("query page_tags")
            .map(|row| row.expect("decode page_tag"))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let digest = page_digest(block_tree.iter().map(|block| block.text.as_str()));
        let page = LocalPage {
            name,
            blocks: block_tree.len() as u64,
            digest,
            structure_digest: structure_digest(&block_tree),
            tree_digest: tree_digest(&block_tree),
            refs_digest: refs_digest(&block_tree),
            block_refs_digest: block_refs_digest(&block_tree),
            aliases_digest: list_digest(&aliases),
            page_tags_digest: list_digest(&page_tags),
            aliases,
            page_tags,
            block_tree,
        };
        pages.insert(path, page);
    }

    (pages, no_file_entities)
}

/// Every page this repository projects from the corpus, keyed by graph-relative path.
fn local_pages(root: &Path) -> BTreeMap<String, LocalPage> {
    project_graph(root, "corpus-parity").0
}

/// Both sides for the whole corpus, or `None` for a skip.
fn both_sides() -> Option<(BTreeMap<String, CapturedPage>, BTreeMap<String, LocalPage>)> {
    let root = graph_root()?;
    Some((captured(), local_pages(&root)))
}

#[test]
fn fnv1a64_matches_the_published_vectors() {
    assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
    assert_eq!(fnv1a64(b"hello"), 0xa430_d846_80aa_bd0b);
}

#[test]
fn ordered_digests_reject_reordering_and_reparenting_that_the_sum_digest_misses() {
    let project_single = |label: &str, markdown: &str| -> LocalPage {
        let graph = TempGraph::new(label);
        graph.write("pages/Counterexample.md", markdown);
        let pages = local_pages(&graph.graph_root());
        pages.into_values().next().expect("single projected page")
    };

    // Counterexample 1: swapping two top-level siblings leaves the legacy sum digest unchanged,
    // while `tree_digest` rejects the swap.
    let original = project_single("order-orig", "- first\n- second\n");
    let swapped = project_single("order-swap", "- second\n- first\n");
    assert_eq!(
        original.digest, swapped.digest,
        "legacy sum digest is intentionally blind to sibling swaps"
    );
    assert_eq!(
        original.structure_digest, swapped.structure_digest,
        "pure tree topology did not change"
    );
    assert_ne!(
        original.tree_digest, swapped.tree_digest,
        "ordered tree_digest must fail when sibling order changes"
    );

    // Counterexample 2: reparenting duplicate blocks with identical text leaves the legacy sum
    // digest unchanged, while both `structure_digest` and `tree_digest` reject the reparenting.
    let dup_a = project_single("dup-a", "- same\n  - same\n- same\n");
    let dup_b = project_single("dup-b", "- same\n- same\n  - same\n");
    assert_eq!(dup_a.digest, dup_b.digest);
    assert_ne!(
        dup_a.structure_digest, dup_b.structure_digest,
        "structure_digest must fail when duplicate blocks change parent"
    );
    assert_ne!(
        dup_a.tree_digest, dup_b.tree_digest,
        "tree_digest must fail when duplicate blocks change parent"
    );

    // Counterexample 3: flattening a depth-2 grandchild into a depth-1 sibling leaves the legacy
    // sum digest unchanged, while both `structure_digest` and `tree_digest` reject it.
    let deep = project_single("depth-deep", "- a\n  - b\n    - c\n");
    let flat = project_single("depth-flat", "- a\n  - b\n  - c\n");
    assert_eq!(deep.digest, flat.digest);
    assert_ne!(deep.structure_digest, flat.structure_digest);
    assert_ne!(deep.tree_digest, flat.tree_digest);

    // Counterexample 4: moving a page reference from block 0 to block 1 changes `refs_digest`.
    let ref_first = project_single("ref-0", "- a [[Target]]\n- b\n");
    let ref_second = project_single("ref-1", "- a\n- b [[Target]]\n");
    assert_ne!(
        ref_first.refs_digest, ref_second.refs_digest,
        "refs_digest must fail when a reference moves to another block"
    );
}

#[test]
fn public_fixture_metadata_is_pinned() {
    let fixture = load_fixture_json(PUBLIC_FIXTURE_JSON);
    assert_eq!(
        fixture["source"]["parser_commit"].as_str(),
        Some(PINNED_PARSER_COMMIT)
    );
    assert_eq!(
        fixture["source"]["parser_entry"].as_str(),
        Some("logseq.graph-parser.cli/parse-graph")
    );
    let non_comparable = decode_string_array(&fixture["source"]["non_comparable"]);
    assert!(
        non_comparable
            .iter()
            .any(|item| item.starts_with("block_path_refs:")),
        "non_comparable must name block_path_refs"
    );
    assert!(
        non_comparable
            .iter()
            .any(|item| item.starts_with("builtin_seeded_pages:")),
        "non_comparable must name builtin_seeded_pages"
    );
}

#[test]
fn public_fixture_file_pages_and_names_pin_known_differences() {
    let fixture = load_fixture_json(PUBLIC_FIXTURE_JSON);
    let captured = decode_captured_pages(&fixture);
    let (local, _) = project_graph(&corpus_fixtures_dir().join(PUBLIC_FIXTURE_DIR), "pub-names");

    let captured_paths: BTreeSet<&String> = captured.keys().collect();
    let local_paths: BTreeSet<&String> = local.keys().collect();
    let only_local: Vec<&str> = local_paths
        .difference(&captured_paths)
        .map(|path| path.as_str())
        .collect();
    let only_captured: Vec<&str> = captured_paths
        .difference(&local_paths)
        .map(|path| path.as_str())
        .collect();

    // `logseq/og` omits a 0-byte Markdown file from its page entities; `logseq-graph` projects it
    // as a 0-block page.
    assert_eq!(only_local, ["pages/Empty File.md"]);
    assert!(only_captured.is_empty());

    let mut name_diffs: Vec<(&str, &str, &str)> = Vec::new();
    for (path, theirs) in &captured {
        let ours = &local[path];
        if ours.name != theirs.name {
            name_diffs.push((path.as_str(), ours.name.as_str(), theirs.name.as_str()));
        }
    }
    // Two pinned name differences on the public fixture:
    // - `pages/Namespace___Child.md`: without `logseq/config.edn`, `logseq-graph` decodes `___`
    //   into `/`, while `logseq/og` keeps `Namespace___Child` literally.
    // - `pages/Ärger.md`: `logseq/og` parses `pages/Unicode.md` first, where `[[ärger]]` seeds
    //   `:block/original-name` as `"ärger"`; `logseq-graph` preserves the file's spelling `"Ärger"`.
    assert_eq!(
        name_diffs,
        [
            (
                "pages/Namespace___Child.md",
                "Namespace/Child",
                "Namespace___Child"
            ),
            ("pages/Ärger.md", "Ärger", "ärger"),
        ]
    );
}

#[test]
fn public_fixture_ordered_block_trees_match_verbatim() {
    let fixture = load_fixture_json(PUBLIC_FIXTURE_JSON);
    let captured = decode_captured_pages(&fixture);
    let (local, _) = project_graph(&corpus_fixtures_dir().join(PUBLIC_FIXTURE_DIR), "pub-tree");

    for (path, theirs) in &captured {
        let ours = &local[path];
        assert_eq!(ours.blocks, theirs.blocks, "block count on {path}");
        assert_eq!(ours.digest, theirs.digest, "legacy digest on {path}");
        assert_eq!(
            ours.structure_digest, theirs.structure_digest,
            "structure_digest on {path}"
        );
        assert_eq!(
            ours.tree_digest, theirs.tree_digest,
            "tree_digest on {path}"
        );

        let our_nodes: Vec<(u32, u32, Option<u32>, u32, &str)> = ours
            .block_tree
            .iter()
            .map(|b| {
                (
                    b.preorder,
                    b.depth,
                    b.parent,
                    b.sibling_index,
                    b.text.as_str(),
                )
            })
            .collect();
        let their_nodes: Vec<(u32, u32, Option<u32>, u32, &str)> = theirs
            .block_tree
            .iter()
            .map(|b| {
                (
                    b.preorder,
                    b.depth,
                    b.parent,
                    b.sibling_index,
                    b.text.as_str(),
                )
            })
            .collect();
        assert_eq!(
            our_nodes, their_nodes,
            "ordered block tree differs on {path}"
        );
    }
}

#[test]
fn public_fixture_page_aliases_and_tags_match() {
    let fixture = load_fixture_json(PUBLIC_FIXTURE_JSON);
    let captured = decode_captured_pages(&fixture);
    let (local, _) = project_graph(&corpus_fixtures_dir().join(PUBLIC_FIXTURE_DIR), "pub-meta");

    for (path, theirs) in &captured {
        let ours = &local[path];
        assert_eq!(ours.aliases, theirs.aliases, "aliases on {path}");
        assert_eq!(
            ours.aliases_digest, theirs.aliases_digest,
            "aliases_digest on {path}"
        );
        assert_eq!(ours.page_tags, theirs.page_tags, "page_tags on {path}");
        assert_eq!(
            ours.page_tags_digest, theirs.page_tags_digest,
            "page_tags_digest on {path}"
        );
    }
}

#[test]
fn public_fixture_block_refs_and_uuid_refs_pin_known_differences() {
    let fixture = load_fixture_json(PUBLIC_FIXTURE_JSON);
    let captured = decode_captured_pages(&fixture);
    let (local, _) = project_graph(&corpus_fixtures_dir().join(PUBLIC_FIXTURE_DIR), "pub-refs");

    let mut page_ref_diffs: Vec<(String, u32, Vec<String>, Vec<String>)> = Vec::new();
    let mut uuid_ref_diffs: Vec<(String, u32, Vec<String>, Vec<String>)> = Vec::new();

    for (path, theirs) in &captured {
        let ours = &local[path];
        for (ob, tb) in ours.block_tree.iter().zip(&theirs.block_tree) {
            if ob.refs != tb.refs {
                page_ref_diffs.push((path.clone(), ob.preorder, ob.refs.clone(), tb.refs.clone()));
            }
            if ob.block_refs != tb.block_refs {
                uuid_ref_diffs.push((
                    path.clone(),
                    ob.preorder,
                    ob.block_refs.clone(),
                    tb.block_refs.clone(),
                ));
            }
        }
    }

    // `{{embed ((uuid))}}`: `logseq/og` records the embedded UUID as a `:block/name` ref.
    assert_eq!(
        page_ref_diffs,
        [(
            "pages/Orphan Refs.md".to_owned(),
            5,
            Vec::new(),
            vec!["22222222-2222-2222-2222-222222222222".to_owned()],
        )]
    );
    // `[jump](((uuid)))`: `logseq/og` extracts the UUID from a Markdown labeled block link.
    assert_eq!(
        uuid_ref_diffs,
        [(
            "pages/Orphan Refs.md".to_owned(),
            4,
            Vec::new(),
            vec!["22222222-2222-2222-2222-222222222222".to_owned()],
        )]
    );
}

#[test]
fn public_fixture_derived_no_file_entities_pin_known_differences() {
    let fixture = load_fixture_json(PUBLIC_FIXTURE_JSON);
    let (_, local_no_file) = project_graph(
        &corpus_fixtures_dir().join(PUBLIC_FIXTURE_DIR),
        "pub-nofile",
    );
    let official_derived: BTreeSet<String> =
        decode_string_array(&fixture["no_file_pages"]["derived"])
            .into_iter()
            .collect();

    let only_local: Vec<&str> = local_no_file
        .difference(&official_derived)
        .map(String::as_str)
        .collect();
    let only_official: Vec<&str> = official_derived
        .difference(&local_no_file)
        .map(String::as_str)
        .collect();

    // Only two differences across all 23 derived no-file entities (excluding `logseq/og`'s 16
    // built-in seeded pages):
    // - `namespace`: `logseq-graph` decodes `pages/Namespace___Child.md` as `Namespace/Child`.
    // - `22222222-...`: `logseq/og` creates a page entity for the UUID inside `{{embed ((...))}}`.
    assert_eq!(only_local, ["namespace"]);
    assert_eq!(only_official, ["22222222-2222-2222-2222-222222222222"]);
}

#[test]
fn the_corpus_file_pages_match_the_captured_paths() {
    let Some((captured, local)) = both_sides() else {
        println!("SKIP={GRAPH_ENV} is not set; corpus parity skipped");
        return;
    };

    let captured_paths: BTreeSet<&String> = captured.keys().collect();
    let local_paths: BTreeSet<&String> = local.keys().collect();
    assert_eq!(
        captured_paths, local_paths,
        "the corpus holds a different set of page files than the fixture captured"
    );
    assert_eq!(
        captured.len(),
        274,
        "the fixture must describe the pinned corpus: 274 Markdown pages and journals"
    );
}

#[test]
fn page_names_agree_including_titles_from_properties_and_yaml() {
    let Some((captured, local)) = both_sides() else {
        println!("SKIP={GRAPH_ENV} is not set; corpus parity skipped");
        return;
    };

    let mut differing: Vec<(String, String, String)> = Vec::new();
    for path in captured.keys() {
        let (theirs, ours) = (&captured[path].name, &local[path].name);
        if theirs != ours {
            differing.push((path.clone(), ours.clone(), theirs.clone()));
        }
    }
    assert!(
        differing.is_empty(),
        "page names differ from the capture: {differing:?}"
    );
}

#[test]
fn content_block_counts_agree_on_every_page() {
    let Some((captured, local)) = both_sides() else {
        println!("SKIP={GRAPH_ENV} is not set; corpus parity skipped");
        return;
    };

    let mut differing: Vec<(String, u64, u64)> = Vec::new();
    for path in captured.keys() {
        let (ours, theirs) = (local[path].blocks, captured[path].blocks);
        if ours != theirs {
            differing.push((path.clone(), ours, theirs));
        }
    }
    let expected: Vec<(String, u64, u64)> = BLOCK_COUNT_DIFFERENCES
        .iter()
        .map(|(path, ours, theirs)| ((*path).to_owned(), *ours, *theirs))
        .collect();
    assert_eq!(
        differing, expected,
        "content-block counts differ from the captured counts; the corpus agreed page for page, so \
         any entry here is a new difference"
    );
}

#[test]
fn normalized_block_texts_agree_except_the_indented_regions() {
    let Some((captured, local)) = both_sides() else {
        println!("SKIP={GRAPH_ENV} is not set; corpus parity skipped");
        return;
    };

    let mut differing: Vec<String> = Vec::new();
    let mut detail: Vec<String> = Vec::new();
    for path in captured.keys() {
        let ours = &local[path];
        let theirs = &captured[path];
        if ours.digest != theirs.digest {
            differing.push(path.clone());
            detail.push(format!(
                "  {path}: {} blocks, digest {} here; {} blocks, digest {} captured",
                ours.blocks, ours.digest, theirs.blocks, theirs.digest
            ));
        }
    }
    let expected: Vec<String> = BLOCK_TEXT_DIFFERENCES
        .iter()
        .map(|path| (*path).to_owned())
        .collect();
    assert_eq!(
        differing,
        expected,
        "the block texts of these pages differ from the captured texts:\n{}",
        detail.join("\n")
    );
}

#[test]
fn ordered_structure_and_block_trees_agree_on_every_corpus_page() {
    let Some((captured, local)) = both_sides() else {
        println!("SKIP={GRAPH_ENV} is not set; corpus parity skipped");
        return;
    };

    let mut structure_diff: Vec<String> = Vec::new();
    let mut tree_diff: Vec<String> = Vec::new();
    for path in captured.keys() {
        let ours = &local[path];
        let theirs = &captured[path];
        if ours.structure_digest != theirs.structure_digest {
            structure_diff.push(path.clone());
        }
        if ours.tree_digest != theirs.tree_digest {
            tree_diff.push(path.clone());
        }
    }
    let expected: Vec<String> = TREE_STRUCTURE_DIFFERENCES
        .iter()
        .map(|path| (*path).to_owned())
        .collect();
    assert_eq!(
        structure_diff, expected,
        "block tree topology differs from the official capture"
    );
    assert_eq!(
        tree_diff, expected,
        "ordered block trees differ from the official capture"
    );
}

#[test]
fn page_aliases_and_page_tags_agree_on_every_corpus_page() {
    let Some((captured, local)) = both_sides() else {
        println!("SKIP={GRAPH_ENV} is not set; corpus parity skipped");
        return;
    };

    let mut alias_diff: Vec<String> = Vec::new();
    let mut tag_diff: Vec<String> = Vec::new();
    for path in captured.keys() {
        let ours = &local[path];
        let theirs = &captured[path];
        if ours.aliases_digest != theirs.aliases_digest {
            alias_diff.push(path.clone());
        }
        if ours.page_tags_digest != theirs.page_tags_digest {
            tag_diff.push(path.clone());
        }
    }
    let expected_aliases: Vec<String> = PAGE_ALIAS_DIFFERENCES
        .iter()
        .map(|path| (*path).to_owned())
        .collect();
    let expected_tags: Vec<String> = PAGE_TAG_DIFFERENCES
        .iter()
        .map(|path| (*path).to_owned())
        .collect();
    assert_eq!(
        alias_diff, expected_aliases,
        "page aliases differ from the official capture"
    );
    assert_eq!(
        tag_diff, expected_tags,
        "page tags differ from the official capture"
    );
}

#[test]
fn block_page_and_tag_refs_match_except_pinned_differences() {
    let Some((captured, local)) = both_sides() else {
        println!("SKIP={GRAPH_ENV} is not set; corpus parity skipped");
        return;
    };

    let mut differing: Vec<String> = Vec::new();
    for path in captured.keys() {
        if local[path].refs_digest != captured[path].refs_digest {
            differing.push(path.clone());
        }
    }
    let expected: Vec<String> = BLOCK_PAGE_REF_DIFFERENCES
        .iter()
        .map(|path| (*path).to_owned())
        .collect();
    assert_eq!(
        differing, expected,
        "per-block page/tag ref digests changed relative to the pinned differences"
    );
}

#[test]
fn block_uuid_refs_match_except_pinned_differences() {
    let Some((captured, local)) = both_sides() else {
        println!("SKIP={GRAPH_ENV} is not set; corpus parity skipped");
        return;
    };

    let mut differing: Vec<String> = Vec::new();
    for path in captured.keys() {
        if local[path].block_refs_digest != captured[path].block_refs_digest {
            differing.push(path.clone());
        }
    }
    let expected: Vec<String> = BLOCK_UUID_REF_DIFFERENCES
        .iter()
        .map(|path| (*path).to_owned())
        .collect();
    assert_eq!(
        differing, expected,
        "per-block UUID ref digests changed relative to the pinned differences"
    );
}
