# Corpus fixtures

What the official Logseq graph parser (`logseq/og` at commit
`6e7afa8eb040686ff057156ee877193b581dd369`, running `logseq.graph-parser.cli/parse-graph`)
answered for two pinned public graphs, captured so `crates/graph/tests/corpus_parity.rs` can
compare this repository's projection against it.

| Fixture | Captured from | Contents |
| --- | --- | --- |
| `docs-v0.9.2.json` | `logseq/docs` at tag `v0.9.2` (274 Markdown pages, 5,189 content blocks) | Digests and counts only (AGPL-3.0 corpus boundary) |
| `public-graph/` + `public-graph.json` | MIT-licensed public fixture in this repository (13 Markdown files, 12 official page entities, 47 content blocks) | Digests plus explicit ordered block trees, refs, `path_refs`, and `no_file_pages` |

Each page row carries the legacy order-independent `digest` alongside six ordered digests:
`structure_digest`, `tree_digest`, `refs_digest`, `block_refs_digest`, `aliases_digest`, and
`page_tags_digest`. The `source` member records both revisions, the entry point, digest
definitions, normalization rules, and explicitly non-comparable items (`block_path_refs`,
`builtin_seeded_pages`, and on `docs-v0.9.2` the global `derived_no_file_entities` set).

Re-capturing:

```text
scripts/capture_corpus_parity.sh [--graph <docs-v0.9.2-checkout>]
scripts/capture_corpus_parity.sh --public-fixture
```

`docs/corpus-parity.md` states what is compared, which differences are pinned, and what remains
non-comparable.
