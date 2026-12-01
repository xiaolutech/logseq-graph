# Corpus parity with the official graph parser

This is the second differential harness. `docs/logseq-api-parity.md` compares this repository's
answers with what the official **HTTP API** answered for a private graph
(`fixtures/expected/`); this one compares its **projection** with what the official **graph parser**
makes of a public, pinned corpus (`fixtures/corpus/`).

The corpus is [`logseq/docs`](https://github.com/logseq/docs) at tag `v0.9.2`: 294 page files, all of
them readable by whoever clones the tag. The parser is
[`logseq/og`](https://github.com/logseq/og) at commit `6e7afa8e`, the file edition of Logseq, running
`logseq.graph-parser.cli/parse-graph` under `nbb-logseq` — the same entry point its own integration
tests use.

## Why not run its tests

The upstream repositories cannot be pointed at this one. Their tests are in three layers and none of
them speaks the HTTP surface described in `docs/logseq-api-parity.md`:

| Layer | Where | What it actually asserts |
| --- | --- | --- |
| Graph parser | `deps/graph-parser/test/**` in `logseq/og` | pure-function tables (`property_test`, `text_test`, `page_ref_test`, `file_name_test`, `mldoc_test`) and datascript entities after `parse-file` |
| Plugin API | `src/test/logseq/api/**` in `logseq/logseq` | `logseq.api.editor/get_page` and friends called as ClojureScript functions, against state the test transacts itself |
| End-to-end | `e2e-tests/logseq-api.spec.ts` | Playwright driving the UI, calling `window.logseq.api[method]` inside the page |

The HTTP envelope lives in `src/electron/electron/server.cljs` (one `POST /api` route that maps
`logseq.<Namespace>.<method>` to `<namespace>@<snake_case_method>` and forwards it to the renderer's
`POST /api` handler), and the only upstream test that touches it is
`src/test/electron/server_auth_test.cljs`: a table of bearer tokens. No upstream test asks what any
method answers.

Two consequences. Their suite cannot validate this repository's API surface, and running it as-is
against this repository would need a shim that reimplements `logseq.api.*` as HTTP calls — after
which most assertions still fail, because they are written against datascript entity shape
(`:block/title`, `:db/id`, `:block/left`) that ADR-0001, ADR-0002 and ADR-0012 deliberately do not
build. What is reusable is the **corpus**: `docs-graph-assertions` in
`deps/graph-parser/src/logseq/graph_parser/test/docs_graph_helper.cljs` pins counts and frequency
tables for exactly this public graph, and those are facts about Markdown rather than about their
database.

## What is compared

Two pinned public fixtures are compared against the same upstream parser
(`logseq/og` at `6e7afa8eb040686ff057156ee877193b581dd369`, entry
`logseq.graph-parser.cli/parse-graph`):

1. **`fixtures/corpus/docs-v0.9.2.json`** (`logseq/docs` at tag `v0.9.2`, 274 Markdown pages,
   5,189 content blocks; digests and counts only because `logseq/docs` is AGPL-3.0). Runs when
   `LOGSEQ_GRAPH_CORPUS` points at a `v0.9.2` checkout.
2. **`fixtures/corpus/public-graph/` + `fixtures/corpus/public-graph.json`** (a small MIT-licensed
   file-graph committed in this repository: 13 Markdown files covering Unicode, duplicate blocks,
   empty boundaries, deep nesting, bare/multi-word tags, orphan refs, paths/aliases, and no-file
   entities). Runs unconditionally in `cargo test`.

Each page row carries its graph-relative path, official page name, content-block count, the legacy
order-independent `digest`, and six ordered digests:

| Field | What it hashes (FNV-1a 64-bit over UTF-8) |
| --- | --- |
| `digest` (legacy) | Wrapping sum mod \(2^{64}\) of per-block `fnv1a64(normalized(text))` (order-independent; preserved for existing corpus tests) |
| `structure_digest` | Preorder rows `"{preorder}\t{depth}\t{parent_or_dash}\t{sibling_index}\n"` |
| `tree_digest` | Preorder rows `"{preorder}\t{depth}\t{parent_or_dash}\t{sibling_index}\t{hex64(fnv1a64(normalized(text)))}\n"` |
| `refs_digest` | Preorder rows `"{preorder}\t{ref1}\x1f{ref2}...\n"` for blocks with one or more `:block/refs` page names (compared against `page_refs ∪ tags` here) |
| `block_refs_digest` | Preorder rows `"{preorder}\t{uuid1}\x1f{uuid2}...\n"` for blocks with one or more `:block/refs` block UUIDs (compared against `block_refs` here) |
| `aliases_digest` | `\n`-joined sorted unique `:block/alias` `:block/name` values on the page entity |
| `page_tags_digest` | `\n`-joined sorted unique `:block/tags` `:block/name` values on the page entity |

`ordered_digests_reject_reordering_and_reparenting_that_the_sum_digest_misses` in
`crates/graph/tests/corpus_parity.rs` proves with synthetic counterexamples (swapped siblings,
reparented duplicate blocks with identical text, flattened nesting, and shifted refs) that the
ordered digests fail where the legacy sum digest passes.

Three normalization rules make the two sides comparable. Each is a stated invariant, not a widened
threshold:

| Rule | Why |
| --- | --- |
| A leading Markdown heading marker (`#{1,6} `) is removed from every block's text | this repository keeps a block's marker beside its text (ADR-0012), so a heading's text is `Usage` here and `## Usage` there. Answer shape, not corpus content. |
| A page's pre-block is not a content block | the official projection keeps a page's preamble in a pre-block entity; this repository keeps it in the page document (ADR-0013). The pre-block is exactly the entity with no counterpart here. |
| Official preorder is reconstructed by grouping blocks on `:block/parent` and walking `:block/left` within each sibling group | a parent's first child and its next sibling both set `:block/left` to that parent, so grouping by `:block/left` globally looks ambiguous; grouping by `:block/parent` first makes every sibling chain unique and reconstructs all 274 pages of `docs-v0.9.2` and all 12 official pages of `public-graph` with zero errors. |

The digest itself is FNV-1a 64-bit, the hash this repository already uses for content fingerprints,
implemented twice: in `scripts/corpus_parity.cljs` (BigInt) and in the test (wrapping `u64`). Both
assert the published vectors, which is what makes the two comparable rather than coincidental.

## Pinned differences

Nothing is filtered: a page that differs today is listed with the rule that decides it, and a page
that starts or stops differing fails the test. Measured on `logseq/docs@v0.9.2`: 274 pages on both
sides, 5,189 content blocks.

| Check | `docs-v0.9.2` (274 pages) | `public-graph` (13 files / 12 official pages) |
| --- | --- | --- |
| File paths & page names | 274 / 274 match | 1 path diff (`pages/Empty File.md`), 2 name diffs (`pages/Namespace___Child.md`, `pages/Ärger.md`) |
| Content-block counts & legacy `digest` | 274 / 274 match | 12 / 12 match |
| Ordered `structure_digest` & `tree_digest` | 274 / 274 match | 12 / 12 match verbatim node-for-node |
| Page `aliases_digest` & `page_tags_digest` | 274 / 274 match | 12 / 12 match |
| Per-block `refs_digest` (`page_refs ∪ tags`) | 272 / 274 match; 2 pinned | 12 / 12 match |
| Per-block `block_refs_digest` (`block_refs`) | 274 / 274 match | 12 / 12 match |
| Derived no-file page entities | Non-comparable (see below) | 23 / 23 official names match; `namespace` only here |

### Recorded reference and entity differences

- **Trailing whitespace inside `[[...]]`** (`pages/Changelog.md` and `pages/Zotero.md`):
  Logseq preserves trailing spaces as a distinct page name. This projection deliberately trims
  padded wiki targets so they resolve to the same page as the unpadded spelling. The parity test
  checks the exact three affected blocks and requires both page digests to match once those
  official spellings are restored.
- **0-byte empty file** (`public-graph` `pages/Empty File.md`): `logseq/og` omits a 0-byte Markdown
  file from page entities; `logseq-graph` projects it as a 0-block page.
- **Default `___` filename decoding without `logseq/config.edn`** (`public-graph`
  `pages/Namespace___Child.md`): `logseq-graph` decodes `___` to `/` (`Namespace/Child`, creating
  no-file parent `namespace`), while `logseq/og` keeps `Namespace___Child` literally unless
  `:file/name-format :triple-lowbar` is configured.
- **Unicode first-seen `:block/original-name` casing** (`public-graph` `pages/Ärger.md`):
  `logseq/og` parses `pages/Unicode.md` first, where `[[ärger]]` seeds `:block/original-name` as
  `"ärger"`; `logseq-graph` preserves the file's own spelling `"Ärger"`.

The docs corpus's ordered tree and both reference digests were also replayed with Logseq 0.10.9's
graph parser (`c67b8b5f`, mldoc 1.5.7); they are identical to the pinned capture on all 274 pages.
The projection uses leading task markers and priorities as page refs as well as task metadata,
uses the existing custom-property key/value rules, suppresses non-embed macro arguments, and
extracts links in callout bodies (not source or example regions) and labeled block links.

### Explicitly non-comparable items

- **Per-block `:block/path-refs`**: `logseq/og` computes `:block/path-refs` (the page entity plus
  ancestor blocks' refs plus the block's own refs). `public-graph.json` captures `path_refs` for
  every block as an official reference, but `logseq-graph` does not project a `path_refs` table or
  read API yet, so `path_refs` is not asserted against `logseq-graph`.
- **Global derived no-file entity set on `docs-v0.9.2`**: `logseq/og` produces 512 no-file page
  entities across all 303 files it reads (including 20 `.org` files, 3 root `.md` files, 1
  whiteboard `.edn`, config files, and 16 built-in seeded pages), so that global set cannot be
  compared directly against `logseq-graph`'s 274-file Markdown projection. No-file entity parity is
  instead verified on the pure-Markdown `public-graph` fixture after separating the 16 built-in
  seeded pages.
- **`logseq/og`'s 16 built-in seeded no-file pages**: `a`, `b`, `c`, `canceled`, `cancelled`,
  `card`, `contents`, `doing`, `done`, `favorites`, `in-progress`, `later`, `now`, `todo`, `wait`,
  `waiting` are always created by `logseq/og` regardless of graph contents and are excluded from
  derived-entity comparison.

No page-name, normalized-block-text, content-block-count, ordered-tree, page-alias, or page-tag
differences remain in `docs-v0.9.2`.

Non-builtin block property keys now contribute to `page_refs` like official `:block/refs`.
`pages/Templates___Docs.md` and `pages/tips_and_tricks.md` now match.

Two classes were defects here and are fixed:

- **A fenced code block whose info string holds a backtick** (`pages/Custom theme.md`) opened a fence
  and the fence swallowed every line to the end of the page. CommonMark 4.5 does not open a fence
  there and neither does the official parser, so `document` applies that rule.
  `a_backtick_info_string_opens_no_fence` pins it.
- **`*` and `+` opened blocks here.** They are valid CommonMark bullets and are plain text to
  Logseq, which opens a block on `-` alone. Four pages carried such lines (`pages/Tasks.md` 26
  against 29, `pages/Refactoring_of_logseq.md` 9 against 15, `pages/term___bullet.md` 7 against 9,
  `pages/Built-in Properties.md` 21 against 23). Only `-` opens a block here now too, so
  **content-block counts agree on every page of the corpus** and those four pages left both pinned
  lists. `only_a_dash_opens_a_block` and `star_and_plus_lines_are_continuations_at_any_indent` pin
  the rule, including a top-level `*` line becoming preamble.

`PARSER_VERSION` moved to 4 across the two fixes, because in both cases the bytes did not move and
what they project to did. It moved to 5 for the link-label tag rule below, for the same reason:
no block text changed, but the tag rows did.

On the reference graph (14,178 pages) this second rule is the larger one: 429 `*` or `+` lines in 19
files outside fences and `#+BEGIN_*` regions, and every one of them is terminal output, an org-mode
logbook entry, a code fragment, or an import from another outliner — a `curl -v` line such as
`* Connected to example.com (192.0.2.10)`, or `* State "DONE" from "TODO" [...]`. None is an
entry a reader would jump to, so making them text removes fake blocks rather than removing entries.
No such line appears at zero indentation anywhere in that graph.

Version 7 also matches bare `-` continuations, truly empty boundary lines, and unclosed code
fences. The seven corpus text differences are gone; normalized block texts and counts agree on
every corpus page. Exact boundary whitespace and fence behavior are pinned by the
source-string probe below as well. Rendering still retains all original source bytes.

### A synthetic-graph probe: page identity and pre-block properties

Using the official graph parser at `6e7afa8eb040686ff057156ee877193b581dd369`
(the parser pinned by the capture harness), a file stating `title:: Chosen/Parent/Leaf`
produces that name with a file and two namespace parents without files. The filename
does not become an alias. The same file's `alias:: Also known, [[Other Alias]]` produces
two alias entities; `tags:: plain tag, [[Wrapped, Tag]], #hash` produces three tag
entities. `related:: prose [[Unfiled]] #related-tag` produces two target entities, but
`description:: "[[Ignored]]"` produces no `Ignored` page. A first dash block's
`title::` and `alias::` are block properties, not page title or aliases. YAML front
matter also supplies the title and tags.

`page_identity_follows_the_official_pre_block_probe` pins the relevant entities, backlink
and promotion behavior. The corpus test compares every projected file's title against
the original capture rather than maintaining a title-rename exception list.

### A synthetic-graph probe: property values and refs

Captured with the pinned `logseq/og` parser at `6e7afa8e`. Each source is
`pages/probe.md` in a fresh graph. In the table, `\n` represents a newline, braces in an
answer represent a set of page names, and “refs” are outgoing page refs on the ordinary block
or pre-block, not page aliases or tags. Ref names without Markdown files are no-file entities;
the oracle also seeds marker and priority pages such as `A` and `C`.

| Case | Source | Config (`logseq/config.edn`) | Official answer |
| --- | --- | --- | --- |
| First dash | `- title:: X\n  alias:: Y\n  custom:: [[R]]\n- b\n` | default | Ordinary block: `title="X", alias={Y}, custom={R}`; refs `Y, R, custom`. The page is `probe`, with no properties or aliases; no `X` entity. |
| Preamble | `title:: X\ncustom:: [[R]]\ntype:: book\n\n- b\n` | default | The pre-block and file-backed page `X` have `title="X", custom={R}, type="book"`. Pre-block refs: `R, custom, type`. |
| Preamble after a blank | `author:: first\n\ntitle:: Later\n\n- b\n` | default | The pre-block text includes both lines, but only `author="first"` is a property on it and page `probe`; pre-block refs: `author`. No `Later` entity. |
| Repeated key | `- a\n  k:: one\n  K:: two\n` | default | `k="two"` in both the typed and text maps, ref `k`; both lines remain in the content. |
| Repeated ref-valued key | `p:: [[OldPageValue]]\nP:: [[NewPageValue]]\n\n- a\n  k:: [[First]]\n  K:: [[Second]]\n` | default | Preamble map and refs keep `NewPageValue` (plus key `p` in refs). Ordinary block map keeps `Second`, but its refs include `First`, `Second`, and `k`. Same result with both block keys written as `k`. |
| Empty value | `- a\n  empty::\n` | default | `empty=""` in both maps, ref `empty`. |
| Scalar types | `- a\n  done:: true\n  up:: TRUE\n  n:: 42\n  f:: 3.5\n  neg:: -2\n  big:: 12345678901234567890\n  ver:: 1.2.3\n` | default | Only `done=true` and `n=42` are not strings. Refs: `up, n, f, neg, big, ver`; `done` is a built-in task key. |
| Quotes and ignored keys | `- a\n  d:: "[[Q]]"\n  p:: "plain"\n  filters:: {"x" true}\n  title:: [[T]]\n  author:: [[A]]\n` | default; then `{:ignored-page-references-keywords #{:author}}`; then `{:ignored-page-references-keywords #{"author"}}` | Only `author={A}` is not literal text (including the quotes in `d` and `p`). The keyword config changes nothing; the string config makes `author="[[A]]"` literal. All three have the same refs: `A, author, d, p`, not `Q` or `T`. |
| Commas | `- a\n  tags:: t1, [[T 2]]\n  alias:: al1, al2\n  authors:: x, y\n  k:: m, n\n  mixed:: [[R1]], plain\n` | default; then `{:property/separated-by-commas #{:authors}}` | `tags={t1,T 2}, alias={al1,al2}, authors="x, y", k="m, n", mixed={R1}`. Refs: the set members plus `authors, k, mixed`. Config adds `authors={x,y}` and refs `x,y`. No aliases or tags on the page itself. |
| Code | ````- a\n  ```\n  k:: [[Fenced]]\n  ```\n  c:: `[[Inline]]`\n```` | default | Only `c` is a property, with its backticks in the literal value. Its key ref resolves to seeded `C`; no `Fenced` or `Inline` entity. |
| Property pages | `- a\n  type:: book\n  related:: prose [[Unfiled]] #tg\n` | default; then `{:property-pages/enabled? false}`; then `{:property-pages/excludelist #{:type}}` | All three have `type="book", related={Unfiled,tg}`. Default refs: `type, related, Unfiled, tg`. Disabled omits both key refs; excluded omits only `type`. No `book` entity. Adding `pages/type.md` (`- t\n`) to the default case makes the same `type` entity file-backed. |
| Same title | Preamble case plus `pages/X.md` (`- x\n`), parsed second | default | One `X` entity owns `pages/X.md`, keeps the preamble map, and has the pre-block and both ordinary blocks (`b`, `x`). No `probe` page. |

Except where a pre-block is listed, the property-bearing block is an ordinary block.
The text-value map keeps the written property values separately from the typed map. The
number rule is ASCII digits followed by ClojureScript `parse-long`, which rejects values
above the JavaScript safe-integer boundary (`9007199254740991`); only lowercase
`true` and `false` are Boolean. In particular, the typed property and its outgoing refs
must not be inferred from one another.

To reproduce, run the following in the pinned checkout as described under
[Continuation and fence probe](#continuation-and-fence-probe). Set `source` and `config` to
a row's source and EDN string (or `nil` for defaults). The Markdown is supplied in `:files`; the
CLI reads config separately from disk and passes it as `:user-config` to extraction.

```clojure
(ns probe
  (:require ["fs" :as fs] ["os" :as os] ["path" :as path]
            [datascript.core :as d] [logseq.graph-parser.cli :as gp]))
(def source "- a\n  type:: book\n  related:: prose [[Unfiled]] #tg\n")
(def config "{:property-pages/excludelist #{:type}}")
(let [root (fs/mkdtempSync (path/join (os/tmpdir) "logseq-property-probe-"))
      config-dir (path/join root "logseq")
      _ (when config
          (fs/mkdirSync config-dir)
          (fs/writeFileSync (path/join config-dir "config.edn") config))
      {:keys [conn]} (gp/parse-graph root
                      {:verbose false
                       :files [{:file/path (path/join root "pages/probe.md")
                                :file/content source}]})
      names (fn [refs] (sort (keep :block/original-name refs)))
      blocks (d/q '[:find [?b ...] :where [?b :block/content]] @conn)
      pages (d/q '[:find [?p ...] :where [?p :block/name]] @conn)]
  (prn (for [id (sort blocks), :let [b (d/entity @conn id)]]
         [(select-keys b [:block/content :block/pre-block? :block/properties
                          :block/properties-text-values])
          (names (:block/refs b))]))
  (prn (for [id (sort pages), :let [p (d/entity @conn id)]]
         [(:block/original-name p) (some? (:block/file p)) (:block/properties p)
          (names (:block/alias p)) (names (:block/tags p))])))
```

### Planning timestamp probe (Logseq 0.10.9)

Parsed with the file-graph parser at Logseq [tag `0.10.9`](
https://github.com/logseq/logseq/tree/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/deps/graph-parser),
`mldoc@1.5.7` from that tag's root lockfile, and `@logseq/nbb-logseq@1.2.173`. Use the
property probe above with default config, a file path of `journals/2024_02_28.md` instead of
`pages/probe.md`, and select `:block/scheduled`, `:block/deadline`, `:block/repeated?` on the
block and `:block/journal-day` on the page. Each synthetic journal probe reported
`journal-day=20240228`, independent of its block data. Parsing the public
`logseq/docs@v0.9.2` `pages/Tasks.md` directly returned the first three rows; none of those
blocks had a task marker. The other rows are synthetic; `—` means the attribute was absent.

| Block continuation (unless stated) | Official scheduled | Official deadline | Official repeated? |
| --- | --- | --- | --- |
| `DEADLINE: <2021-05-29 Sat>` | — | 20210529 | — |
| `SCHEDULED: <2021-05-31 Mon>` | 20210531 | — | — |
| `SCHEDULED: <2021-05-26 Wed 7:00 .+1d>` | 20210526 | — | true |
| `scheduled: <2024-02-29 Thu 8:30-10:00 ++2w> DEADLINE: [2024-03-01 Fri +3m]` | 20240229 | 20240301 | true |
| `DEADLINE: <2024-03-01 Fri 23:59 +2h>` then `SCHEDULED: <2024-02-29 Thu>` | 20240229 | 20240301 | true |
| `SCHEDULED: <2024-02-29 Thu +1d>` then `SCHEDULED: <2024-03-01 Fri>` | 20240301 | — | — |
| Missing weekday, heading-line timestamp, after a leading prose line, or in a fenced code block | — | — | — |
| `SCHEDULED: <2023-02-29 Wed> DEADLINE: <2024-02-29 Thu>` | 20230229 | 20240229 | — |
| `SCHEDULED: <2024-02-29 Thu 25:78>` | 20240229 | — | — |
| `prefix SCHEDULED: <2024-02-29 Thu>` | 20240229 | — | — |

For inline placement, the same `parse-file` probe used `"- TODO x\n"` before each
continuation and inspected the corresponding mldoc paragraph. In this table, `S` stands for
`SCHEDULED: <2024-02-29 Thu>`, `D` for `DEADLINE: <2024-03-01 Fri>`, and `\n`
for a source newline. Leading spaces in the examples are significant.

| Continuation | Official scheduled | Official deadline |
| --- | --- | --- |
| `  plain words S`, `  prefix: S`, or `  text\tS` (`\t` is a tab) | 20240229 | — |
| `  plain S and D`, `  SD`, or `  S\n  some words D` | 20240229 | 20240301 |
| `  start [2024-01-01 Mon] then D` | — | 20240301 |
| `**first**S` (no indent or gap) | 20240229 | — |
| `  **first** S`, `  #tag S`, or `  [example](https://example.org) S` | — | — |
| `  preS`, `  pre-S`, `  pre.S`, `  pre/S`, or `  (S)` | — | — |
| `  text SCHEDULED:<2024-02-29 Thu>`, `  plain\n  S`, or `  \n  S` | — | — |
| `  S **em D**`, `  S [D](https://example.org)`, or `  S [[D]]` | 20240229 | — |
| <code>  `code` S</code> or <code>  ``code ` S``</code> | — | — |
| <code>  S `sample D`</code> or `  S <code>D</code>` | 20240229 | — |
| <code>  S `sample D` tail D</code> | 20240229 | 20240301 |
| `  k:: S\n  note D` | — | 20240301 |
| Fenced or `#+BEGIN_SRC` region containing `S`, then `  note D` | — | 20240301 |
| `  note S`, fenced code containing `D`, then `  note D` | 20240229 | — |

Logseq 0.10.9's `paragraph-timestamp-block?` requires a timestamp among the first two
top-level inline nodes. For example, plain text followed by a timestamp qualifies, but plain
text and a line break before a timestamp do not. It takes all top-level timestamp nodes from
that paragraph, ignoring nested ones. The first qualifying paragraph supplies the block's
timestamps; it is not combined with later paragraphs.

The projection supports planning labels (case-insensitive, followed by
whitespace), angle or square brackets, an ASCII-letter weekday token, optional hour/minute
or range start, and repeaters with `+`, `++`, or `.+` and units `h/d/w/m/y`. It uses the
start time and primary repeater from the mldoc timestamp, which the official graph parser
reduces to a day and a block-level repeat flag. Weekday tokens are not cross-checked against
the numeric day. Non-ASCII locale weekdays are unverified; the official parser emitted no
timestamp for `2024-02-29 星期四`.

Unlike upstream, the projection drops impossible calendar days and omits an invalid optional
clock time. The last recognized occurrence of each label within the planning paragraph wins.
The `document_facts` tests replay the date clauses from the public examples and the synthetic
placement cases.

### LOGBOOK and CLOCK probe (Logseq 0.10.9)

Ran the official `mldoc@1.5.7` parser with the Markdown defaults from Logseq
[`0.10.9` (`c67b8b5f`)](https://github.com/logseq/logseq/blob/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/deps/graph-parser/src/logseq/graph_parser/mldoc.cljc#L57-L74).
This is the parser behind [`get-drawer-ast`](https://github.com/logseq/logseq/blob/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/src/main/frontend/util/drawer.cljs#L24-L30),
the frontend's LOGBOOK reader. The synthetic source (including its exact whitespace) is the
`source` in `structured_clock_entries_follow_the_logseq_0109_drawer_probe` in
[`task_write.rs`](../crates/graph/tests/task_write.rs).

| Source case | Official Markdown AST | This library's LOGBOOK reading |
| --- | --- | --- |
| Closed clock, with seconds and a conflicting `=> 00:00:30` | One literal line inside `Drawer("logbook")` | Typed endpoints; 4,262 seconds. Written duration is still `00:00:30`. |
| Open clock | Literal drawer line | Typed start; no end or duration. |
| Minute-only clock crossing midnight; no `=>` | Literal drawer line | Seconds default to zero; 300 seconds. |
| Tabs, extra spaces, and `9:05` | Literal drawer line; whitespace retained | Typed endpoints; 3,960 seconds. Written timestamp retains its spacing. |
| Invalid hour `99:00` | Literal drawer line | Not a clock entry. |
| `State "DONE"` line | Literal drawer line | Completion timestamp only, not a clock entry. |
| End before start | Literal drawer line | Both endpoints, but no computed duration. |
| CLOCK outside a drawer or below an unclosed `:LOGBOOK:` | Paragraph with inline `Timestamp/Clock/Started`, not a drawer | Not a LOGBOOK clock entry. |

The official parser identifies the drawer and leaves its entries as strings. Logseq's frontend
[`clock-summary`](https://github.com/logseq/logseq/blob/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/src/main/frontend/util/clock.cljs#L95-L118)
uses written duration text; the structured Rust API instead subtracts the local civil endpoints
without assuming a time zone. It does not aggregate across entries.

To reproduce, save the test's source bytes to `probe.md` and run this with Node and `mldoc@1.5.7`
installed:

```js
const { readFileSync } = require("node:fs");
const { Mldoc } = require("mldoc");
const config = JSON.stringify({
  toc: false, parse_outline_only: false, heading_number: false,
  keep_line_break: true, format: "Markdown", heading_to_list: false
});
const source = readFileSync("probe.md", "utf8");
for (const [node] of JSON.parse(Mldoc.parseJson(source, config))) {
  console.log(JSON.stringify(node));
}
```

### Continuation and fence probe

Captured from `logseq/og` at `6e7afa8eb040686ff057156ee877193b581dd369` using
`logseq.graph-parser.cli/parse-graph` under `nbb-logseq`. The table uses escaped source strings
and arrays of `:block/content` in entity creation order, excluding pre-blocks. The matching
source-string regression is `official_parser_continuation_and_fence_projection` in
`document/facts/block.rs`; it also asserts byte-for-byte source rendering.

| Case | Source | Official block texts |
| --- | --- | --- |
| bare | `"-\n  first\n  second\n- next\n"` | `["  first\nsecond","next"]` |
| bare-three | `"-\n  first\n  second\n  third\n- next\n"` | `["  first\nsecond\nthird","next"]` |
| bare-deep | `"  -\n      first\n      second\n      third\n- next\n"` | `["      first\n  second\n  third","next"]` |
| bare-child | `"-\n  first\n  second\n  - child\n- next\n"` | `["  first\nsecond","child","next"]` |
| blank | `"- a\n\n- b\n"` | `["a","b"]` |
| blank-spaces | `"- a\n  \n- b\n"` | `["a\n","b"]` |
| blank-two | `"- a\n\n\n- b\n"` | `["a","b"]` |
| blank-child | `"- a\n\n  - child\n- b\n"` | `["a","child","b"]` |
| blank-middle | `"- a\n  first\n\n  second\n- b\n"` | `["a\nfirst\n\nsecond","b"]` |
| unclosed | `"- ```\n  code\n- sibling\n"` | `["```\ncode","sibling"]` |
| unclosed-child | `"- ```\n  code\n  - child\n"` | `["```\ncode","child"]` |
| unclosed-parent | `"- parent\n  - ```\n    code\n- next\n"` | `["parent","```\ncode","next"]` |
| unclosed-eof | `"- ```\n  code\n"` | `["```\ncode"]` |
| unclosed-child-parent-sibling | `"- parent\n  - ```\n    code\n- sibling\n"` | `["parent","```\ncode","sibling"]` |
| closed | `"- ```\n  code\n  ```\n- sibling\n"` | `["```\ncode\n```","sibling"]` |
| close-after-sibling | `"- ```\n  code\n- sibling\n  ```\n- next\n"` | `["```\ncode\n- sibling\n```","next"]` |
| close-after-child | `"- ```\n  code\n  - child\n  ```\n- next\n"` | `["```\ncode\n- child\n```","next"]` |
| bare-space | `"- \n  first\n  second\n"` | `["\nfirst\nsecond"]` |
| bare-region | `"-\n  #+BEGIN_QUERY\n  first\n  second\n  #+END_QUERY\n"` | `["  #+BEGIN_QUERY\nfirst\nsecond\n#+END_QUERY"]` |
| bare-four-indent | `"-\n    first\n    second\n"` | `["    first\n  second"]` |
| bare-nested | `"- parent\n  -\n    first\n    second\n"` | `["parent","    first\nsecond"]` |
| unclosed-preamble | `"```\ncode\n- b\n"` | `["b"]` |
| bare-property | `"-\n id:: 11111111-1111-1111-1111-111111111111\n- next\n"` | `[" id:: 11111111-1111-1111-1111-111111111111","next"]` |

The official choices are intentionally not made uniform: a bare dash drops its empty marker
line, preserves the first continuation's entire indentation, and strips the dash indentation
plus two bytes on later lines. A dash followed by a space keeps the empty first line instead.
Truly empty lines disappear at block boundaries, but whitespace-only lines and interior blanks
survive. An unmatched code fence does not hide later block markers, even children; a matched
fence can span a sibling marker. All of these measured choices are reproduced here.
Consequently appending after an unmatched code fence now creates a block rather than failing
with `EndsInsideOpaqueRegion`; an unmatched `#+BEGIN_*` region still prevents an append.

To reproduce, install the oracle tools as described under Re-capturing, check out the pinned
parser, install its `deps/graph-parser` npm dependencies, and run this program there with
`npx nbb-logseq -cp test probe.cljs`. Set `source` to any source string above (the graph and
file paths are synthetic; `:files` supplies their bytes):

```clojure
(ns probe
  (:require [logseq.graph-parser.cli :as gp] [datascript.core :as d]))
(def source "-\n  first\n  second\n- next\n")
(let [{:keys [conn]} (gp/parse-graph "/tmp/probe"
                      {:verbose false
                       :files [{:file/path "/tmp/probe/pages/probe.md"
                                :file/content source}]})]
  (println (->> (d/q '[:find [(pull ?b [*]) ...] :where [?b :block/content]] @conn)
                (remove :block/pre-block?) (sort-by :db/id)
                (mapv :block/content) clj->js js/JSON.stringify)))
```

On this VM Maven Central returned HTTP 429; a `central` mirror pointing to
`https://maven-central.storage-download.googleapis.com/maven2/` in `~/.m2/settings.xml`
allowed dependency resolution without changing the pinned parser or its dependencies.

### A synthetic-graph probe: `#` inside a Markdown link label

The corpus harness compares block texts and counts, not tags, so a tag rule needs its own probe. The
probe is a one-file graph run through the same pinned parser (`logseq.graph-parser.cli/parse-graph`,
`logseq/og` at `6e7afa8e`), with `pages/probe.md` holding one block per line below. A block's
`:block/refs` is the official projection's tag answer (a tag refs its tag page); the answers below
are what the parser produced, not an interpolation of Logseq's Markdown dialect.

```text
- [Logseq Office Hours #2: Building processes with queries](https://example.com/)
- [link with #inner tag](https://example.com/x)
- [mid #tag here](https://example.com/m)
- ![alt #img](https://example.com/i.png)
- [pre #[[tag in label]] post](https://example.com/t)
- before #untagged then [label #masked](https://example.com/a) then #afterlink
- bare brackets [x #y] no link
- reference style [label #z][refdef]
- [[[inner page]]](https://example.com/nested)
- [page ref in label [[inner]] plain](https://example.com/p)
- see #2 bare
```

| Shape | Official answer |
| --- | --- |
| a `#` anywhere inside `[label](url)`, an image alt, or a bracketed `#[[...]]` in a label | no tag, no ref |
| `#`s before and after the same label (`before #untagged ... then #afterlink`) | `untagged` and `afterlink` are tags; `#masked` is not |
| bare brackets `[x #y]` without a link | tag `y]` (the name runs on: brackets alone do not suppress) |
| reference style `[label #z][refdef]` | tag `z][refdef]` — **not** a link to this parser |
| `[[[inner page]]](url)` | ref `[inner page`: a link whose whole label is one page ref still refs it (`Nested_link`) |
| `[page ref in label [[inner]] plain](url)` | nothing: a page ref mixed into a label's prose is dropped |
| `see #2 bare` | tag `2` |

Two consequences. First, the unresolved boundary is resolved: `document::facts` masks inline link
labels for **tag extraction alone** (see `mask_link_labels`), leaving page refs and block refs on the
unmasked line, so the `Nested_link` row above is untouched rather than decided by accident. The
reference-style and bare-bracket tag names are garbled on the official side; this repository answers
the names the tag characters spell (`z`, `y`). `a_hash_inside_a_markdown_link_label_is_not_a_tag` and
`a_hash_inside_brackets_without_a_link_still_counts` make both halves of the rule fail loudly.
Second, this is an oracle, not a gate: reproducing it needs the same tooling as
`capture_corpus_parity.sh` (node, babashka, a JDK), and the probe graph lives in this document rather
than in `fixtures/`, which holds only corpus digests. The rule itself needs no tooling at all — the
two tests above pin it from source strings.

### Embed and Markdown resource probe (Logseq 0.10.9)

Ran `scripts/corpus_parity.cljs` in detailed mode under `nbb-logseq` on a synthetic graph, against
both Logseq 0.10.9 (`c67b8b5f`, with its pinned mldoc 1.5.7) and the corpus's `logseq/og` revision
`6e7afa8e`. Both produced the same `:block/refs` page names and UUIDs and the same derived no-file
page names. The graph had a block stating the first UUID below and no block stating the second.

| Block content | Page-name refs | Block UUID refs |
| --- | --- | --- |
| `[[Missing 目标]] ((22222222-2222-2222-2222-222222222222))` | `missing 目标` | `22222222-2222-2222-2222-222222222222` |
| `{{embed [[Missing 目标]]}} {{embed [[missing 目标]]}}` | `missing 目标` once | none |
| `{{embed ((22222222-2222-2222-2222-222222222222))}}` (same with triple braces) | the UUID | the UUID |
| `{{embed ((AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA))}}` | the lowercase UUID | the lowercase UUID |
| `![x](../assets/a.png) [x](../assets/a.pdf)` | none | none |
| `[x](assets/a.pdf) [x](./a.pdf) ![[../assets/a.png]]` | none | none |
| `[x](../whiteboards/Board.edn)` | none | none |

Both UUIDs also appear as no-file page names, regardless of whether the block exists. mldoc's
inline output classifies the explicit embeds as `Macro` with name `embed`, the Markdown assets
as `Link` with URL type `Search`, and the wiki image as literal `!` plus a `Page_ref` link.
[block.cljs:37–83](https://github.com/logseq/logseq/blob/0.10.9/deps/graph-parser/src/logseq/graph_parser/block.cljs#L37-L83)
unwraps the embed arguments as page refs and excludes local-asset page links;
[block.cljs:86–105](https://github.com/logseq/logseq/blob/0.10.9/deps/graph-parser/src/logseq/graph_parser/block.cljs#L86-L105)
also extracts an embed's block UUID. The new UUID page refs close 13 page-digest differences
on `docs-v0.9.2` and the reference and entity differences for the embed in `Orphan Refs.md`.

The new per-block facts are additional to those refs. They keep distinct `page` and `block`
embed targets without expansion or a target-existence check. They recognize only explicit
`[[page]]` and valid `((uuid))` arguments, not the bare or malformed arguments that the oracle
also coerces into page names. Labeled wiki targets retain the existing target-before-label rule
(the oracle's macro path keeps a pipe label in the page name). Ordinary wiki refs and tags keep
their previous extraction rules, including the older wiki-asset page-ref behavior.

Asset facts cover inline Markdown link and image destinations only. The index treats
`assets/…` as graph-relative and other relative destinations as relative to the source
page's directory. It strips URL query/fragment suffixes, folds dot segments, and keeps path
case and percent-escaped spelling. Schemes, absolute paths, and destinations that escape the
graph lexically are excluded. No asset or whiteboard file is opened; a link to whiteboard
state contributes only its destination.

## What the official parser reads and this repository does not

`parse-graph` reads **303** files from the corpus root, and the fixture keeps only the 274 that both
sides claim. The rest, named so the exclusion is not silent:

| Files | Count | Why it is out of scope |
| --- | --- | --- |
| `.org` pages under `pages/` and `journals/` | 20 | this repository parses Markdown only |
| Markdown at the graph root (`README.md`, `CONTRIBUTING.md`, `LICENSE.md`) | 3 | the official discovery answers them as pages; this repository answers `pages/` and `journals/` only. A real difference, not covered here |
| `whiteboards/*.edn` | 1 | whiteboard state, not a page file |
| `logseq/*.edn`, `logseq/*.css`, `bb.edn` | 5 | configuration and assets |

## Re-capturing

```text
scripts/capture_corpus_parity.sh [--graph <corpus-root>] [--output <path>] [--with-texts]
scripts/capture_corpus_parity.sh --public-fixture [--output <path>]
```

The default mode clones `logseq/og` (`6e7afa8eb040686ff057156ee877193b581dd369`) and `logseq/docs`
(`v0.9.2`) into a temporary directory, installs the parser's node dependencies, parses the corpus,
and writes `fixtures/corpus/docs-v0.9.2.json` (digests and counts only). `--public-fixture` parses
`fixtures/corpus/public-graph/` with the same pinned parser and writes
`fixtures/corpus/public-graph.json` (digests plus explicit ordered block trees, refs, `path_refs`,
and `no_file_pages`). Temporary checkouts are removed on exit and never modified.

This is an oracle, not a gate. It needs node, npm, a JDK and babashka — the parser's `nbb` program
resolves its Clojure dependencies through the Clojure CLI, which needs a JVM — and none of those are
installed by this repository's gates, whose tools are pinned in `mise.toml`. On a machine that has
them, run it as:

```text
mise exec node@22 babashka@latest -- bash scripts/capture_corpus_parity.sh [--graph <docs-v0.9.2-checkout>]
mise exec node@22 babashka@latest -- bash scripts/capture_corpus_parity.sh --public-fixture
```

The test that reads both fixtures needs none of this:

```text
LOGSEQ_GRAPH_CORPUS=/path/to/docs-v0.9.2 cargo test -p logseq-graph --test corpus_parity
```

With `LOGSEQ_GRAPH_CORPUS` unset, the `docs-v0.9.2` tests print `SKIP=` and pass while the
counterexample and `public-graph` tests still run in full. A variable that names something other
than a directory fails instead of skipping.

## Licence

`logseq/docs` and `logseq/og` are AGPL-3.0 and this repository is MIT. `fixtures/corpus/docs-v0.9.2.json`
therefore holds digests and counts — this repository's own computation over a public corpus — and
never a copy of the `logseq/docs` text. `fixtures/corpus/public-graph/` is authored directly for
this repository under MIT, so `fixtures/corpus/public-graph.json` may store its block trees and
references verbatim.

To see *what* differs on a page, re-run the capture with `--with-texts` and an output path outside
the tree. The script refuses a path inside the repository, because that output does hold corpus text:

```text
scripts/capture_corpus_parity.sh --graph <corpus-root> --with-texts --output /tmp/corpus-texts.json
```
