# Engine and adapter reference

Detailed parsing, identity, write, RPC, and verification contracts. Start with the
[project overview](../README.md) for setup and a runnable example.

The workspace consists of the embeddable `crates/graph` library and the CLI/RPC adapter in
`crates/server`. Markdown remains authoritative and SQLite is a disposable read model, not a
second content store. There is no legacy in-memory read path or migration layer.

## Concurrent callers

`Graph` remains an exclusive handle for single-threaded callers. Wrap it with
`SharedGraph::new(graph)` for shared access: `read(&self, |reader| ...)` leases one of four
read-only SQLite connections; `with_readers` accepts a different nonzero bound. Inside a read
callback, `reader.default_reads()` uses the configured default and `reader.reads(policy)` selects
an explicit policy. Both return the ordinary `Reads` surface and revision/observation metadata.
`page_snapshot`, `page_versions`, and storage diagnostics are also available on the restricted
handle. The callback cannot edit graph files. `write(&self, |graph| ...)` serializes access to the
original writable handle without changing its existing cross-process locks or commit contracts.
Callbacks must not recursively acquire the same pool or writer: the bounded pool and writer mutex
are not reentrant. A lease returns on errors and unwinding; a panic inside a writer poisons it.

The RPC adapter clones the shared facade under the startup-state mutex and releases that mutex
before acquiring a read lease or writer. Independent requests therefore execute queries in
parallel, not just on parallel HTTP workers waiting for one engine mutex. A full pool applies
backpressure by waiting for a lease. No additional worker threads or dependencies are introduced.

All connections register `search_key`, `search_cjk_tokens`, and `query_property_matches`.
Indexed policy reads pin their
metadata and result in one SQLite read transaction. A brief scan-operation guard coordinates
snapshot acquisition with publication and is released before executing the query. Ordinary reads
never hold the writer mutex; strict `CheckNow`/`VerifyContent` policies first scan through the
serialized writable handle, then query on the leased connection. File-tier reads retain their
existing source-byte contracts (`page_versions` still runs no freshness scan).

Every read checks the atomic generation selection. Reopening preserves read-only mode and repeats
function registration. Per-generation leases keep old files alive while in-flight snapshots finish;
later reads adopt the newly published generation. Pooled adoption does not clear a later shared
scan failure, so `LastScan` remains fail-closed and `AllowStale` reports staleness across all slots.
An in-memory index has no independent file-backed readers and falls back to the serialized original
connection. Long callbacks can retain old generations/WAL pages and delay reclamation (ADR-0017).

## Parsing and editing contracts

Projection follows the pinned official parser for bare `-` continuations, boundary blank lines,
and unclosed code fences; [the synthetic probe](corpus-parity.md#continuation-and-fence-probe)
records the exact rules, including whitespace-only lines. These affect block text and structure,
not source preservation: rendering an unedited document still reproduces every byte.
Edits that must retain a leading empty content line keep a separator after the dash; a trailing
empty content line at a block boundary is rendered as whitespace-only so it survives projection.

The library and its command line are usable today. The `document` layer parses and edits Markdown without rewriting a byte it did not touch:
besides appending, rewriting, removing, inserting, and moving blocks, it splits, merges, unwraps,
indents, and outdents them, rewrites the marker bytes that open a block, and replaces the text an
editor shows while leaving every property line where it sits. `source` covers Logseq configuration
with Markdown page and journal discovery. The SQLite `index` is a disposable projection kept current
by incremental scans, and every read states the freshness policy it answered under. The read surface
covers pages, page trees, page properties, block properties, backlinks, tags, siblings, namespace
pages, content search, **name lookups** (`find <name>` on the CLI, the `pages` field of
`logseq.App.search`), block reads by durable id or ephemeral id (ADR-0012), and **Logseq simple
queries** — `(task TODO DOING)`, `(priority a b)`, `[[page]]`, `#tag`, `(property k v)`, `(page-property k v)`,
`(page-tags …)`, `(namespace x)`, `(page x)`, `(journal)`, `(between -7d today)`, quoted text,
their `and`/`or`/`not` combinations, and one top-level `(sort-by k asc|desc)`, answered by SQLite over the projection (ADR-0013). A query answer
states a `BlockSelector` per block, and so does every search hit, so either can be written through
directly: the CLI prints that selector in the spelling `block`, `update`, `remove`, and `move` read
back (`durable:<uuid>` or `ephemeral:<uuid>`, with a bare uuid still meaning durable), and
`logseq.Graph.query` and `logseq.App.search` state the same identity as JSON. A query that does not parse, or an advanced Datalog query, is a typed error rather
than an empty answer.

### Flashcards

`BlockFacts::flashcard(rules)` recognizes Logseq 0.10.9's direct card references: `#card`,
`#[[card]]`, and `[[card]]`, compared by page key. Like the upstream `:block/refs` test, a reference
in a property value counts as `Property::interpret` reads it under the same `PropertyRules` the
projection uses (`GraphSource::property_rules()` returns the configured ones), so `tags:: card` marks a card and a quoted `"[[card]]"` does not, and the accessor
agrees with the rows a cards query reads. A child's reference does not make its parent a card, and
code regions and non-embed macro arguments do not mark a block. This follows the pinned
[`srs.cljs`](https://github.com/logseq/logseq/blob/0.10.9/src/main/frontend/extensions/srs.cljs).

`FlashcardFacts::properties()` retains every normalized `card-*` property in source order, including
duplicates and unknown extension keys. Typed accessors cover the six built-in fields:
`last_interval` and `ease_factor` return finite `f64` values, `repeats` a nonnegative `u64`,
`last_score` an integer from 0 through 5, and `next_schedule` and `last_reviewed` RFC 3339
`jiff::Timestamp` values. Repeated keys use the ordinary last-one-wins and normalized-key rules. A
missing or invalid value returns `None` rather than a default; the original line remains available
through `BlockFacts::property`.

`FlashcardFacts::clozes()` reads visible `{{cloze …}}` macros. Two backslashes introduce the cue;
only the last separator splits, the answer keeps earlier separators, and answer/cue whitespace
matches upstream trimming. `BlockFacts::cards_queries()` likewise exposes `CardsMacro` bodies.
Both skip property lines and inline or fenced code. The shared macro scanner also owns the link
scanner's non-embed masking, so these readers cannot drift onto different macro boundaries.

`FlashcardQuery::parse` interprets a static cards body: empty means all cards, bare text becomes one
page reference, and text beginning with `(` or `[` uses the ordinary simple-query parser with the
card predicate already in its top-level conjunction, so a body that is only `(sort-by …)` orders
every card. `FlashcardQuery::parse_with` first expands Logseq 0.10.9's dynamic `<% … %>` templates using an
explicit `CardsQueryContext` and a caller-supplied journal-title formatter. `Graph::cards` accepts a
complete static macro; `Graph::cards_with` also accepts dynamic templates, and `Graph::flashcards`
and the corresponding `Reads` methods execute a parsed static query. Every result is intersected
with a **direct** card-reference predicate rather than ordinary path-reference semantics, so
descendants and unmarked blocks on the `card` page are excluded. Ordinary filters, root sorting,
limits, truncation, selectors, and freshness metadata are retained. Malformed static queries are
typed errors before any scan, never empty answers.

Dynamic expansion is single-pass and matches the upstream `<%([^%].*?)%>` boundary rules. Built-in
`today`, `yesterday`, `tomorrow`, `time`, and `current page` names are trimmed and case-insensitive;
blank templates disappear, time is explicit 24-hour `HH:mm`, and an absent current page falls back
to today's journal. Other content is parsed as an English natural-language date. The pure Rust
`interim` parser covers absolute dates, relative intervals and weekday/month forms, with compatibility
rules pinned against upstream's `chrono-node 2.2.4` for `in 3 days`, `2 days from now`, `next Friday`,
and year inference. It is not a JavaScript `chrono-node` embedding: text outside that Rust grammar is
preserved verbatim after trimming, just like an upstream parse failure. `CardsQueryContext` supplies
the date, local time and optional original page name, so no system clock or timezone is read.

A complete macro's outer syntax is always validated before scanning. Static DSL parsing also stays
before the scan; dynamic expansion and its resulting DSL parse run afterwards, using the journal
title format loaded by that scan. `Graph::cards_with` and `Reads::cards_with` therefore never guess a
clock or current page and never answer a malformed expanded query with an empty result.

`FlashcardFacts::review_state()` applies Logseq's defaults (-1 interval, zero repeats, ease 2.5) to
missing or invalid typed properties. `ReviewState::is_due_at(now)` treats new cards, missing
schedules, and schedules strictly before the explicit time as due. `ReviewState::review` implements
the upstream SM-5 formula with explicit `SrsConfig` (initial interval 4 and learning fraction 0.5 by
default) and an explicit `OfMatrix`. Its `ReviewOutcome` carries all six new card property values and
the updated matrix. Failed scores still update the matrix but return interval -1, one repetition,
and the old ease factor. They schedule the next review at the start of tomorrow, in UTC for
`review` or the supplied time zone for `review_in_zone`. Successful scores add `24 * interval`
hours truncated to a whole hour, as Logseq's `setUTCHours` does.

`Graph::card_review_matrix` reads the current Logseq EDN matrix for previews. `Graph::review_card`
takes a page version and child path from a snapshot, an explicit zoned time, score, and SRS config.
It checks the page version and computes the outcome from the card and matrix under the graph lock.
The six properties share one parser-backed Markdown replacement. Written timestamps use Logseq's
UTC format with exactly three fractional digits (including `.000Z`); reads still accept RFC 3339
timestamps at other precisions. Interval and ease use Logseq's JavaScript number formatting.
OF learning is then persisted to `logseq/srs-of-matrix.edn`. Because the page and matrix are
separate files, a durable intent allows the next graph open to complete a review interrupted
after the page replacement. An external change that no longer matches the intent is refused,
not overwritten.

### Planning timestamps and journal days

A block can state scheduled and deadline timestamps independently, even without a task marker.
The projection stores each in `block_timestamps` with a numeric `YYYYMMDD` day, an optional
local start minute, and the written repeater token, if any. A block is repeated if either
timestamp has a repeater. No clock is read, no next occurrence is calculated, and the source
and block text are unchanged. Block replacement, moves, deletion, and rebuilding replace or
remove these rows with their block. These facts add no query operator.

The journal day is still a property of the page, read only from a file stem under `journals/`.
The independent page title defaults to `MMM do, yyyy`; the file stem defaults to `yyyy_MM_dd`.

| Pattern | Meaning | Title | File stem |
| --- | --- | --- | --- |
| `yyyy`, `YYYY` | Four-digit calendar year | yes | yes |
| `yy`, `YY` | Two-digit year | render only | no |
| `M`, `MM`, `MMM`, `MMMM` | Month number, padded number, abbreviated or full English name | yes | yes |
| `d`, `dd`, `do` | Day number, padded number, or English ordinal | yes | yes |
| `E`, `EEE`, `EEEE` | Abbreviated or full English weekday | yes | no |
| Punctuation, non-ASCII letters, `'literal'`, `''` | Literal text or an escaped apostrophe | yes | flat file names only |

All 26 distinct layouts offered by Logseq 0.10.9's
[`journal-title-formatters`](https://github.com/logseq/logseq/blob/0.10.9/src/main/frontend/date.cljs#L22-L57)
are supported, including `E, dd.MM.yyyy`, `do MMMM yyyy`, and `yyyy年MM月dd日`.
Chinese and Korean examples (`yyyy年M月d日`, `yyyy년 MM월 dd일`) use **literal text**,
not localized date names. The upstream formatter hard-codes English month names, weekday names,
and ordinal suffixes; it does not use Logseq's preferred interface language. Quoted custom
words, as in `d 'de' MMMM 'de' yyyy`, keep their spelling but do not translate `MMMM`.

Verified with 0.10.9's [graph parser](https://github.com/logseq/logseq/tree/0.10.9/deps/graph-parser)
(tag commit `c67b8b5`) via its Node runner and `mldoc@1.5.7`: all 26 titles projected from a
default stem to the same name and day, and the English, Chinese and French process locales
gave identical results. The fork's formatter also rendered custom stems such as `dd-MM-yyyy`,
`yyyyMMdd`, `yyyy年MM月dd日`, `yyyy_MMM_dd`, and `yyyy_MM_do`.

File formats must identify a date with exactly one four-digit year, one month and one day.
The engine uses the configured file format to **read** the stem, even if the title pattern
differs. Upstream `logseq/og` uses `:journal/file-name-format` for generating names, but
the graph parser tries the configured **title** pattern and three fallbacks on decoded names:
for example, it read `20240203` only when `yyyyMMdd` was the title pattern in the probe.
Likewise, the engine matches quoted title literals without case sensitivity; upstream
capitalizes input words and can fail to read its own lowercase literal (such as `'de'`).
This build does not infer a century, accept a non-calendar date, allow separators that would
create nested/hidden files, or interpret a stem with ambiguous field boundaries. Other
cljs-time fields (weekday/clock/time zone in stems; day-of-year, week dates, and time fields in
titles) are outside this subset: weekday is redundant in a stem, week/time patterns can carry
information a `JournalDate` cannot represent, and the pinned formatter's `D` prints the
day-of-month, so `D yyyy` loses the month. Variable-width years are not used to infer identity
because the pinned parser applies a century pivot.

Neither journal format controls planning timestamps. See the
[Logseq 0.10.9 planning probe](corpus-parity.md#planning-timestamp-probe-logseq-0109)
for the accepted syntax and differences.

### Simple-query semantics

The reference is Logseq 0.10.9, tag commit `c67b8b5`:
[`query_dsl.cljs`](https://github.com/logseq/logseq/blob/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/src/main/frontend/db/query_dsl.cljs),
[`rules.cljc`](https://github.com/logseq/logseq/blob/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/deps/db/src/logseq/db/rules.cljc),
[`date_time_util.cljs`](https://github.com/logseq/logseq/blob/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/deps/graph-parser/src/logseq/graph_parser/date_time_util.cljs) and
[`query_dsl_test.cljs`](https://github.com/logseq/logseq/blob/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968/src/test/frontend/db/query_dsl_test.cljs).
`build-task` (also reached as `todo`) and `build-priority` uppercase their operands, written
as words or one `[a b]` vector. `build-between-two-arg` sorts its endpoints; the `between`
rule takes blocks on journal pages with an inclusive day range. `->journal-day-int` resolves
today/yesterday/tomorrow, calendar offsets with an optional sign (`1d`, `+1d`, `-1w`, `-1m`,
`-1y`), and `[[title]]` by removing colons and trying the configured title format, then
`MMM do, yyyy`, `yyyy-MM-dd` and `yyyy_MM_dd`: no page has to exist. Title endpoints also
accept an unpadded day or month when it is not adjacent to another numeric field, and full English
month names in a short-month pattern. These allowances do not change journal filenames.
`build-sort-by` orders the result by
one property, `desc` by default; property rules use equality or collection membership.
`(not a b)` means `not (and a b)`. Page-reference values use page-name normalization; the
raw-text projection loses the upstream value kind, so quoted/config-excluded plain strings
fold too ([`parse-property`](https://github.com/logseq/logseq/blob/03bcefbdf87458f87499abb988ac3b9fac2c07d8/deps/graph-parser/src/logseq/graph_parser/text.cljs#L165-L187)).
Only page predicates return pages; a block predicate lifts page filters to their blocks.

The graph's own `(between scheduled start end)` and `(between deadline start end)` forms
filter a block's written planning day, on ordinary pages as well as journals. The inclusive
endpoints accept the same operands as the journal form. To restrict this to tasks, combine it
with `(task TODO DOING)` or any other marker list. `QueryBlock::planning` returns the matching
block's written date, local time and repeater. `PlanningTimestamp::repetition` answers the same
repeater parsed into a `Repetition` (cadence, count, unit), so a caller compares parts instead of
re-spelling the token. A `/…` warning suffix is part of the written token but outside that value:
it states its own unit, so reading it as part of the cadence would change what the stamp means.
`repetition` therefore answers `None` for a suffixed token, which is not the same answer as "this
stamp has no repeater": `PlanningTimestamp::rhythm` and `TaskTimestamp::rhythm` answer how often the
stamp repeats with the suffix set aside, for a caller that must tell those two cases apart — one
that picks which planning field to write, say. `repeater` stays the token as written.
Repeaters do not shift query results.

Library callers can use `Graph::edit_task` to change a marker or priority, set a planning timestamp,
or complete or reopen a task. `Graph::edit_task_at` accepts a local `TaskTime` for deterministic
writes. Reopening takes the workflow marker from the caller. Repeating completion follows Logseq
0.10.9: `+` advances once, `++` advances once unless already in the future, and `.+` advances from
the written occurrence until it is in the future. Hourly repeaters advance by elapsed hours in
the system time zone. Repeating completion resets `DOING` to `TODO`
or `NOW` to `LATER` and records completion in `:LOGBOOK:`. A `:LOGBOOK:` that no `:END:` closes is
not a drawer to write into: the entry is dropped and no second drawer is opened, the way Logseq's
`insert-drawer` leaves such a body unchanged, while the stamp and the marker still change.
`TaskEdit::SetRepeater` sets, replaces
or clears one field's repeater and touches nothing else in the stamp: the day, weekday, start time,
time range, label spelling and line endings stay as written, and the other planning field is left
alone. It refuses a field with no timestamp (a repeater lives in a stamp) and a spelling the grammar
does not accept. A `/…` warning suffix is kept when the rhythm around it changes — the caller
changed how often, not whether to warn — and goes with the token when the repeater is cleared. Ordinary marker edits clock compatible
workflow transitions when enabled (`:feature/enable-timetracking?`, on by default). Clock timestamps
include seconds unless disabled by `:logbook/settings {:with-second-support? false}`. If the task
priority is on a continuation line, a new drawer goes after it so the priority stays attached to
the marker. Document callers can read the written planning and clock details through `BlockFacts::timestamps` and
`BlockFacts::clock_entries`.

`QueryContext` supplies today, so no executor clock is read. The engine reads `[[title]]`
endpoints with the configuration of the scan the answer comes from; a title none of the four
formats reads falls back to an indexed journal page name. `(sort-by k)` orders numeric values
numerically, then text values by search fold and raw text, then rows without `k`; `desc`
reverses only the value groups. Ties keep `(page name key, preorder)`, and `limit` cuts after
sorting. Refusals keep three outcomes apart: `Unsupported` for a form this build does not run,
`InvalidArgument` for an operand the form does not denote, and an empty answer for a valid
query with no match.

The [0.10.9 desktop capture](../fixtures/corpus/query-graph-logseq-0.10.9.json) records 61
`logseq.DB.q` answers from the public synthetic graph, including results, empty arrays, `null`
and error objects. The RPC differential replays them as `logseq.Graph.query` using the capture's
UTC day. It compares written page names, full block text, task markers and priority, not DB entity
IDs or RPC metadata. It ignores unsorted DB enumeration order and order within official sort ties,
checks distinct sort values in order, and asserts documented differences separately.

Remaining differences from 0.10.9:

| Input | Logseq 0.10.9 | This build |
| --- | --- | --- |
| `(task someday)`, `(priority d)` | zero hits (set membership) | `InvalidArgument` |
| `(between today +3q)` | unknown unit read as days | `InvalidArgument` rather than guess a unit |
| `(between gemini yesterday)` | unknown word acted like today | `InvalidArgument` rather than silently turn a misspelling into a date |
| `(between 20240229 20240229)` | error: `Doesn't support name: 20240229` | validated `YYYYMMDD` |
| `[[title]]` that no format reads | insufficient-bindings error | `UnresolvedDate`, after indexed-name fallback |
| Two-digit year in a title endpoint | `29 Feb 24 Thursday` selected 2024 in this run | four digits required unless the exact name resolves in the index; do not guess a century |
| `(between created-at a b)` | supported timestamp form (empty on this graph) | `Unsupported`; the query projection does not maintain comparable timestamps |
| `sort-by` inside `or`/`not`/nested `and`, twice, bad order | applied anyway, last wins, `desc` | `Unsupported` / `Syntax` / `InvalidArgument` |
| `sort-by` key, ties and missing values | keyword as written; comparator order (a missing rank sorted like zero in the numeric probe) | normalized key, numbers before text, missing last, deterministic row-order ties (ADR-0013) |
| `(sample n)`, `(all-page-tags)` | random sample / tag pages | `Unsupported` |
| `"text"` content | case-sensitive `includes?` | search-folded containment |
| `(task)`, a bare `(sort-by rank)`, advanced Datalog, `(scheduled …)` / `(deadline …)` | `null` | `Syntax` for missing predicates/operands; `Unsupported` for Datalog and planning predicates |

Both builds treated `now` as today in the journal-range probe, accepted a mismatched weekday
in the configured format, and rejected the French month spelling under the same English setup.
For verification under other process locales, see [Planning timestamps and journal days](#planning-timestamps-and-journal-days).
The same batch captured the desktop's
`scheduled`, `deadline` and `repeated?` fields and references to both an embedded block and an
embedded page through `logseq.Editor.getPageBlocksTree`.

Four reads go further:
`page_snapshot` answers a whole page in one read — its structure, every block's editable text, its
properties, and a page-level version token; `block_snapshot` answers one block as the root of a read
— its subtree plus the chain of blocks above it — located by durable id or by ephemeral id;
`page_versions` answers that version token twice, as the bytes the index projected and as the bytes
on disk now, so a caller can tell whether the index is behind one page without asking for a scan; and
`resolve_block_ref` answers what a `((block ref))` names: `Missing`, `Ambiguous { pages }`, or
`Found`. The library write entry points are `create_page`, `create_journal`, `append_block`,
`insert_block`, `insert_batch`, `prepend_block_in_page`, `update_block`, `remove_block`,
`remove_block_range`, `move_block`, `upsert_block_property`, `remove_block_property`,
`set_block_collapsed`, `delete_page`, `ensure_block_id`, `rename_page` / `rename_page_current`,
`set_preferred_workflow`, `edit_task` / `edit_task_at`, `review_card`, and `commit_page` — and
`move_block` works within a page and across pages, under a write intent that makes an interrupted
cross-page move recoverable independently of its index: `write-intent.json` lives beside the graph
write lock, is atomically fsynced before page writes, and is removed and directory-synced only after
the index commit. A fresh, deleted or different index uses the same journal. Legacy SQLite intents
are exported durably before schema rebuild; a conflicting or symlinked journal fails closed.
`update_block`, `remove_block`, `remove_block_range`, and `move_block` take either identity,
and every read answers the selector of the block it reports, so the 98.8% of blocks on the reference
graph that state no `id::` are editable through the id a read handed out, with no read in between.
That id is minted by the projection, lives only in the index, and names one block while its row
exists and the page's bytes are the ones that row was projected from; a write whose file no longer
matches refuses as a stale page instead of editing a neighbour (ADR-0012). Single-page internal
writes carry an explicit old-to-new block lineage into both incremental and full publication, and a
batch composes one lineage per operation. Surviving blocks keep their ids when their own text is
unchanged, including across marker-only edits and moves of identical blocks; editing a block's text
still rotates its id. Lineage is used only when the stored baseline matches the edit's starting
bytes and the re-read bytes match its candidate. An unindexed external edit invalidates the first
condition, and a racing writer invalidates the second; either discards the lineage and applies
conservative external alignment instead. Cross-page moves and scans do not carry a cross-page
identity handoff and retain conservative alignment; a page rename removes the old page rows, so
the renamed page gets fresh ephemeral selectors even when its bytes are unchanged (ADR-0019).
`insert_block`, `insert_batch`, and `prepend_block_in_page` answer the block or blocks they created
instead of the page, so a caller can keep editing what it just inserted without another read. The two property writes set
or remove one `key:: value` line of a block, and treat `id::` as an ordinary key: assigning one is
ADR-0009's explicit way to give a block durable identity. `ensure_block_id(&BlockSelector)` is the
named grant: it returns `Read<EnsuredBlockId>` with `id`, `created`, and a durable `block` view.
An existing valid `id::` is returned without a file replacement or revision advance; otherwise the
write uses the same lock, ephemeral fingerprint gate, property insertion and commit path as upsert.
The CLI spells it `ensure-block-id <selector>`. New ids match Logseq's file-graph UUIDs:
[Logseq 0.10.9 `db/new-block-id`](https://github.com/logseq/logseq/blob/0.10.9/src/main/frontend/db.cljs#L198-L200)
calls `d/squuid`; [DataScript 1.5.3 `util/squuid`](https://github.com/tonsky/datascript/blob/1.5.3/src/datascript/util.cljc#L25-L48)
uses Unix seconds in the first eight hex digits, with the remaining random v4 UUID bits, version 4
and RFC variant, rendered lowercase and hyphenated. Logseq's
[`copy-block-ref!` / `set-blocks-id!`](https://github.com/logseq/logseq/blob/0.10.9/src/main/frontend/handler/editor.cljs#L954-L972)
persists that UUID as `id::`. Its
[`batch-set-block-property!`](https://github.com/logseq/logseq/blob/0.10.9/src/main/frontend/handler/editor/property.cljs#L97-L105)
keeps existing property order and appends new keys; this write likewise puts `id::` after existing
properties, or after the block's own content if there are none. If that position is inside an
unclosed opaque region, the writer tries immediately after the marker instead.
`set_block_collapsed` and the batch `SetCollapsed` operation share one rule: folding writes
`collapsed:: true`; unfolding removes the property, including legacy `collapsed:: false`.
If it is already absent, unfolding still checks the write lock and the applicable freshness
guard, but does not replace the file or advance the revision.
Logseq 0.10.9's [file serializer](https://github.com/logseq/logseq/blob/0.10.9/src/main/frontend/modules/file/core.cljs#L20-L32)
inserts the property for a folded block and removes it when the stored state is explicitly false.
Its [parser](https://github.com/logseq/logseq/blob/0.10.9/deps/graph-parser/src/logseq/graph_parser/block.cljs#L587-L592)
only sets the fold state for a truthy property, and its
[expand handler](https://github.com/logseq/logseq/blob/0.10.9/src/main/frontend/handler/editor.cljs#L3492-L3518)
only saves a changed state. A legacy false line can therefore survive an expand in Logseq;
this library explicitly removes it.
`delete_page` moves the file into
`logseq/.recycle/` instead of unlinking it, so a mistaken deletion is recoverable by hand. `insert_batch` lands a pasted run of blocks in one
page replacement rather than one per block. `commit_page` is the versioned batch: one page, one
`baseVersion`, and an ordered list of semantic operations land as one file replacement and one
whole-page projection, and a base version the page's bytes no longer match answers a typed stale
error having written not one byte. `create_journal` creates the journal of a date, naming it through
the two journal formats the configuration holds. The CLI exposes `journal` for `create_journal` and
`commit` for `commit_page`; the latter takes a page, its base version, and a JSON array of snake_case
operations. The `serve` command answers graph reads and
writes in the official request shape over `POST /api`: one `{method, args}` call with Logseq's official method shape,
`logseq.<Namespace>.<method>`, with a per-request freshness policy (ADR-0008). Names resolve the
official way: a `logseq.`-prefixed name by the snake form of its last dot segment
(`logseq.Editor.get_page` and `logseq.getPage` are both `get_page`), a bare name as written
(`get_block` resolves, `getPage` does not). Writes keep their exact canonical names. The two file-tier reads,
`logseq.Graph.getPageVersion` and `logseq.Graph.getPageSnapshot`, answer from the file and therefore
declare no policy. Methods in the `logseq.Graph.*` namespace are this repository's own reads and writes and are
not part of the official API contract; the `selector`, `freshness`, `truncated`, `limit` and `today`
fields of the `Editor`/`App` methods that carry them are own semantics too. A filesystem watcher
coalesces external edits for 50 ms (at most 500 ms), then refreshes the affected paths using a separate
graph handle. Configuration changes, directory events, lost events and refresh failures trigger full
scans. Watcher setup failure falls back to polling; `serve --no-watch` forces that mode for unreliable
mounts. `--poll-interval <ms>` sets the polling and failed-scan retry period (default 1000 ms).
A failed scan keeps default reads fail-closed until a later full scan succeeds. Path refreshes do not
advance `last_scan` or clear divergence. A caller can still request `freshness: check` or `verify` — or use
`getPageVersion`, which reports the file's current
version beside the indexed one without scanning, and `getPageSnapshot`, which answers that page's
current content in the shape `getPageBlocksTree` uses. Under ADR-0015, `getPage` and
`getAllPages` include no-file pages named by tags, references, aliases and namespace
parents. Those have `has_file: false`, no blocks, and no file version. Creating a file
for one makes it file-backed. A leading `title::` or front-matter title overrides the
filename without making that filename an alias. Page properties are from the pre-block;
properties inside the first dash block remain block properties. Linked references merge
references to the requested page and its aliases. A link from page properties has
`pre_block: true` and no usable content-block position.

The library is a from-scratch implementation with no shared runtime dependency or wholesale
module ports from its predecessor; fixtures and differential tests establish behavioral compatibility.

## RPC surface

`logseq-graph serve` requires a bearer token, exactly as the official server does: every request
must carry `Authorization: Bearer <token>` (scheme case-insensitive, one or more spaces or tabs),
and the server accepts every `--api-token` plus `LOGSEQ_API_TOKEN`. Without a token `serve` refuses
to start; a request that presents none, or a value the official rule would not match, answers HTTP
401 with the official `{statusCode: 401, error: "Unauthorized", message: "Access Denied!"}` body
(plus this surface's `code -32001` / `data.kind "unauthorized"`) and never echoes the token (ADR-0018).

The surface answers the official CORS policy too (`@fastify/cors`, `origin "*"`): an `OPTIONS`
preflight gets `204` with `Access-Control-Allow-Origin: *` and the methods/headers it asks for,
before the token check (a preflight carries no token), and every answer carries the origin header —
without it a browser client such as the Logseq Copilot extension cannot call the API at all.

The argument shapes an official client sends are accepted too: a page identity object
(`{name: ...}`, `{uuid: ...}`, or `{id: <number>}`) in place of a name string, and a `null` where a
browser omits an optional argument (`JSON.stringify([uuid, undefined])` writes `[uuid, null]`). A
numeric entity id resolves the projection-derived page id this surface states: `id` is a stable
hash of the folded name, stated as `block.page.id`, because a file graph has no DB entity id
(ADR-0001). A block's `page` — in `Editor.getBlock` and in `DB.q` block entries — is a
`{name, uuid, id}` object rather than a name string, because the official client hands `block.page`
straight back to `Editor.getPage`, and its recall path drops a block unless `block.page.id` is a
number.

[API parity](logseq-api-parity.md) classifies every method against the official Logseq API and names
the test that pins it; `fixtures/expected/` holds the official answers those rows compare
against. See [Contributing](../CONTRIBUTING.md) before changing either one.

`logseq-graph serve` answers `POST /api` with one `{method, args}` call. `args` is an array of
positional strings for reads; an optional trailing object carries the read's own options (`freshness`,
`limit`, `today`). That trailing object is **our** shape, not an official argument shape: the
official methods in [API parity](logseq-api-parity.md) take positional arguments only. Keeping a read's
policy beside its arguments makes one call self-contained and keeps ADR-0008's one-policy-per-
request rule visible in the request itself; no freshness member is added to the envelope. Each
call declares at most one freshness policy, and `getPageVersion` / `getPageSnapshot` declare
none. `logseq.App.search` states the official file-edition shape — `blocks` entries under
`block/uuid`, `block/content`, `block/page`, `pages` as names, and empty `pages-content` and
`files` — so an official client can map a hit and read it back through `Editor.getBlock`. This
surface's own richer `hits` (a selector per hit) and `page_candidates` sit beside the official
fields: file pages whose own name or an `alias::` value matched, page-name hits first, each
stating `via` and, for an alias hit, the alias. A shared alias answers one candidate per page;
the caller picks the jump. Block `hits`
are literal substrings under `domain::search_key`: queries of at least three characters use a
folded, case-sensitive trigram FTS5 index. One- and two-character queries consisting entirely of
CJK under ADR-0016's Han/kana/Hangul and ideographic-mark predicate use a second FTS5 index
of folded unigram/adjacent-bigram tokens. Non-CJK characters break adjacency, so `中x文`
and `中，文` do not answer `中文`. Both indexes probe at most 101 matches: at most
100 matches get full BM25 ranking; larger hit sets return in ascending FTS rowid order unranked,
not best-of-first-100 ranking. The threshold does not cap the caller's result count. Other short
queries, including mixed `a中`, retain the bounded scan and unspecified order (ADR-0016). Empty queries
and zero limits return no hits. The snippet, selector, limit, and answer shape are unchanged; no
rank field is exposed. `Editor.getBlock` answers the official top-level fields (`uuid`, `content`,
`page`, `marker`, `format`) beside this surface's own block view, and accepts the official
`{includeChildren}` argument; `Editor.getPage` likewise states `name`, `originalName`, `uuid`,
`journal?` and `id` at the top level. The wire shape is the official server's: a successful call
answers its value alone (the body *is* the result a browser client parses), and a failed call
answers Fastify's `{statusCode, error, message}` beside the transport status, plus this surface's
own `code` and structured `data` as extra members (`data.kind` names the class; 400 to `-32602`,
401 to `-32001`, 404 to `-32004`, 409 to `-32009`, 500 to `-32603`, 503 to `-32003`; protocol
failures use `-32700`, `-32600` and `-32601`).

HTTP requests must carry a `Host` naming `localhost` or a literal loopback IP address at the
actual bound port (including the assigned port when binding port 0); other hosts receive HTTP 403
before dispatch. A head carrying more than one `Origin` is also refused with 403, but the `Origin`
value itself is not checked: the bearer-token gate of ADR-0018, not the page's origin, is what
authenticates a caller — that is what lets an extension page call from a `chrome-extension://`
origin. `POST /api` requires `Content-Type: application/json` (parameters such as
`charset=utf-8` are allowed), otherwise HTTP 415.
Request bodies are limited to 16 MiB (HTTP 413), checked both against the declared length and
while reading decoded bodies. Sixteen request workers handle complete requests; up to four pooled
read callbacks execute concurrently by default, while writes and strict freshness scans serialize.
Bounded connection slots isolate socket I/O, with a 5-second idle timeout and 15-second
read and write deadlines.

### Projection generations and locking

After a successful background scan reloads configuration, writes adopt that scan's configuration
before resolving files; a journal renamed by its title format is writable under the new name.
Each index persists the configuration signature of its completed projection. Opening with a
different or missing signature fully reprojects the graph, even with startup scanning disabled.
Before resolving write targets, a handle checks its own index against the source it will use;
a mismatch prepares and builds a shadow unlocked, then verifies and publishes under the lock
before any page bytes change. A failed reprojection
refuses the write and is retried, not marked as a completed generation. Shared scan sources use
`Arc`, avoiding a deep configuration clone per write. Schema v23 and parser version 14 rebuild
incompatible indexes.
File creation, like replacement, refuses resolved parent directories outside the graph root,
including symlinked `pages` directories; missing directories inside the root are still created.
Deletion validates both the page parent and the recycle directory before creating directories or
moving the page: an outside-root `logseq` or `logseq/.recycle` symlink is refused without changing
the page. Creation cleanup uses the same resolved-parent containment check. Temporary files stay
beside the validated replacement target. These checks do not sandbox concurrent filesystem changes
by programs that do not respect the graph lock.
Writers share one `write.lock` regardless of index location: in the Git directory (following a
valid `gitdir:` pointer), or in the canonical graph root when no usable Git directory exists.
A symlink at `.git` falls back to the graph root, and `write.lock` itself must not be a symlink.
An explicit Git worktree `gitdir:` pointer remains the supported exception for an external lock
directory; page writes and recycle operations never use that exception.
Full scans prepare discovery, text parsing and projection facts without the graph lock. A cold
or empty index, changed configuration, `ReadEveryFile`, or more than 64 observed changed/removed
paths builds a shadow SQLite generation beside the logical index without that lock. Other
`TrustStat` scans keep the in-place transaction. A shadow starts from a consistent SQLite copy;
unchanged fingerprints retain ephemeral identities. After building, up to eight catch-up rounds
rediscover files and apply additions, removals and metadata changes to the shadow without the
graph lock. Identity reconciliation, revision-floor updates, the signature and database sync also
run unlocked. Each round then acquires the lock and checks the live instance/revision,
configuration and full file observations. The final delta allowance is **zero files / zero bytes**:
any change releases the lock for another round; no file parsing or bulk repair SQL runs inside it.
The revision check prevents a concurrent index commit from invalidating unlocked identity or
revision finalization even when file observations appear unchanged. Exhaustion returns
`EngineError::StaleIndex` with a retry reason and keeps the previously published generation;
default reads remain fail-closed until a later successful scan. Configuration changes can restart
preparation but share the same eight-round allowance. Metadata verification still scales with
total files, and OS metadata/fsync delays prevent a universal wall-clock guarantee.
The graph instance stays the same. Page byte-version tokens remain valid across publication;
numeric index revisions are freshness hints, not commit preconditions (ADRs 0011/0014).
`VerifyContent` now publishes a higher revision even when the bytes are unchanged.
An atomic, fsynced `<index>.current` sidecar selects a generation-specific SQLite filename;
generations never share WAL/SHM names. Every Graph read (including `page_versions`) checks this
selection, and writes check under the graph lock, reopening before using another generation.
In-flight readers may finish on the old consistent generation. Direct SQLite tools must resolve
the sidecar or use `Index::storage_path()`. Deleting the logical-path database invalidates the
selection on the next open; remove the entire cache family to reclaim all cache space.
Opening discards abandoned shadows, but build locks and shared per-generation leases protect
active builds and readers. Old unleased generations are collected on subsequent opens; the
original logical-path database and its logical-index lease/build files are retained. Shadows use FULL
synchronization and rollback journals; live connections retain WAL/NORMAL. Publication syncs
the database, pointer and directory on Unix. Generation-specific filenames avoid Windows'
rename-over-open-database problem; directory fsync is Unix-only, so Windows power-loss durability
is weaker and has not been tested. `write-intent.json` remains beside the graph lock, unaffected.
Preparation retains graph-sized facts and needs disk for a full copy plus SQLite temporary data.
Bounded path refreshes retain their locked path. Durable selector misses release the lock for a
full shadow scan, then reacquire it and recheck the lookup and metadata before editing.
Ordinary last-scan reads do not take the graph lock.

A read-only non-Git graph can be opened and
rescanned with an index outside the graph: scans still lock an existing `write.lock` when it can be
opened read-only, and may proceed without a lock only when permissions prevent creating an absent
lock. Writes still need the write lock, and pending move recovery still needs exclusive access.

| Method | Official counterpart | Note |
| --- | --- | --- |
| `logseq.Editor.getCurrentGraph` | `logseq.Editor.getCurrentGraph` | page and block counts, index facts, startup-scan progress (ADR-0008), and the graph root's `name`, `path` and `url` (`logseq_local_<path>`) — the three fields the official method answers |
| `logseq.Editor.getAllPages` | `logseq.Editor.getAllPages` | file and derived no-file pages, distinguished by `has_file` |
| `logseq.Graph.getFavorites` | `logseq.App.getUserConfigs` | the `:favorites` list with an `exists` flag per entry; own method |
| `logseq.Editor.getPage` | `logseq.Editor.getPage` | file or no-file page metadata, properties, revision, and the official top-level `name` (folded) / `originalName` (as written) / `uuid` / `journal?` / `id`; accepts a `{name}` / `{uuid}` / `{id}` object or a bare number |
| `logseq.Editor.getPageBlocksTree` | `logseq.Editor.getPageBlocksTree` | flat preorder with `depth`, `marker`, and `selector` |
| `logseq.Editor.getPageLinkedReferences` | `logseq.Editor.getPageLinkedReferences` | one representative per referencing page, with alias references merged |
| `logseq.Graph.getAllTags` | `logseq.Editor.getAllPages` (tag pages) | tags with a page count; own method |
| `logseq.Graph.getPagesWithTag` | `logseq.DB.q(page-tags)` | file page names; own method |
| `logseq.App.search` | `logseq.App.search` | the official `blocks` (capped at 10) / `pages` / `pages-content` / `files` / `has-more?` shape: `block/uuid` is the bare id a client hands back to `Editor.getBlock`, `block/content` the snippet, `block/page` the page name; plus this surface's own `hits` with a `selector` per hit, `page_candidates`, `limit` and `query` |
| `logseq.App.checkCurrentIsDBGraph` | `logseq.App.checkCurrentIsDBGraph` | the official client's edition probe; answers `false` because this projection is file-first (ADR-0001), with no graph read and no policy — the live official server refuses the probe `MethodNotExist`, so `false` is a deliberate-difference, not a captured answer |
| `logseq.App.getAppInfo` | `logseq.App.getAppInfo` | `{version: <crate version>, supportDb: false}`: the shape the official client reads for its connection message; no graph read and no policy |
| `logseq.App.getUserConfigs` | `logseq.App.getUserConfigs` | graph identity (`currentGraph`, `me`), `preferredFormat`, `preferredDateFormat` (from `:journal/page-title-format`), and `preferredWorkflow` (from `:preferred-workflow`: `"now"` or `"todo"`, default `"now"`); the app-state keys are not stated (ADR-0001) |
| `logseq.Editor.getCurrentPage` | `logseq.Editor.getCurrentPage` | `null`: there is no editor (ADR-0003), and `null` is the official "no current page" answer |
| `logseq.showMsg` | `logseq.showMsg` | accepted and dropped: there is no GUI (ADR-0003), and the answer is the fixed message-id string `notification` |
| `logseq.Graph.getPageVersion` | none | index and disk version tokens; declares no policy; own method |
| `logseq.Graph.getPageSnapshot` | `logseq.Editor.getPageBlocksTree` | the page file as it is now; declares no policy; own method |
| `logseq.Graph.query` | `logseq.DB.q` | the simple-query grammar with `truncated`, `today`, and `selector`; own method |
| `logseq.Graph.filterPages` | none | typed page filter by `kind`, `hasFile`, `withProperties`, `withoutProperties`, `propertyFilters` (`property`, `value`, optional boolean `negated`; latest-line and simple-query value semantics), and `dateFilters` (`any`/`earliest`/`latest`, inclusive/exclusive bounds, shared `DateOperand` offsets with explicit `today`), returning `{limit, truncated, pages}` with per-page `revision`; own extension method (ADR-0020, ADR-0021, ADR-0022) |
| `logseq.DB.q` | `logseq.DB.q` | the official spelling of the query read: answers the official bare array; a block entry states `uuid` / `content` / `page`, a page entry states `uuid` / `name` (folded) / `originalName` / `journal?` / `journalDay` as the official number; shares the grammar with `logseq.Graph.query` |
| `logseq.Editor.getBlock` | `logseq.Editor.getBlock` | a block by a bare `<uuid>` (read as durable, then ephemeral), `durable:<uuid>`, or `ephemeral:<uuid>`, with the official top-level `uuid` / `content` / `page` / `marker` / `format`; the official `{includeChildren}` argument is accepted and answered with the block alone |

### Served-write contract

ADR-0014 fixes the contract for serving the library writes. The adapter translates
arguments, results and errors; the library remains the only implementation of edits, locks,
version checks, write intents and recovery. These methods use the `logseq.Graph.*` namespace and
are **this repository's own API, not official Logseq API parity**, even when their operation
resembles an official write.

A write takes no `freshness` option and, with a matching configuration signature, starts no
graph-wide scan. A positional page commit uses
the page snapshot's opaque `version` as its `baseVersion`; operations run in array order against
the preceding operation's result. A stale version or refused operation rejects the whole batch
before source bytes change, and a stale error carries the current page snapshot for recomputing
paths. The result contains the committed snapshot, `applied` count and ordinary read metadata.

Errors remain structured (the official Fastify body plus this surface's `code` and `data`). In
particular, a refusal before the file commit is distinct
from `IndexAfterWrite`, `ReReadAfterWrite`, `OverwrittenAfterWrite`, `PartialMove` and a source `Committed` durability
failure, which are reported as `file_changed` because source bytes may already have landed: the
adapter neither rolls bytes back nor reports such a failure as success. Cross-page
moves accept either identity at both ends; the intent records durable ids or child-index paths
bound to the corresponding pre hashes, never ephemeral ids. Startup scanning and open
failure refuse writes just as they refuse ordinary reads; the server does not queue or replay
them.

| Own RPC method | `args` | Result value |
| --- | --- | --- |
| `logseq.Graph.createPage` | `[name]` | `page` metadata |
| `logseq.Graph.createJournal` | `[date]`, `YYYY-MM-DD` | `page` metadata |
| `logseq.Graph.appendBlock` | `[page, text]` | `page` metadata |
| `logseq.Graph.insertBlock` | `[target, text]` | inserted `selector` |
| `logseq.Graph.insertBatch` | `[target, texts]` | `selectors` in input order |
| `logseq.Graph.prependBlockInPage` | `[page, text]` | inserted `selector` |
| `logseq.Graph.updateBlock` | `[selector, text]` | `block` view |
| `logseq.Graph.removeBlock` | `[selector]` | `page` metadata |
| `logseq.Graph.removeBlockRange` | `[first, last]` | `page` metadata; delete an inclusive run of siblings and their subtrees in one revision; either identity at either end |
| `logseq.Graph.moveBlock` | `[selector, target]` or `[selector, direction, anchor]` | `page` metadata |
| `logseq.Graph.upsertBlockProperty` | `[selector, key, value]` | `block` view |
| `logseq.Graph.ensureBlockId` | `[selector]` | bare UUID `id`, boolean `created`, durable `block` view |
| `logseq.Graph.removeBlockProperty` | `[selector, key]` | `block` view |
| `logseq.Graph.setBlockCollapsed` | `[selector, collapsed]` | `block` view |
| `logseq.App.setCurrentGraphConfigs` | `[{"preferred-workflow": "now"}]` (or `"todo"`) | `null`; saves only the graph's task workflow |
| `logseq.Graph.deletePage` | `[name]` | deleted `page` metadata |
| `logseq.Graph.renamePage` | `[oldName, newName, baseVersion]` | renamed `page` metadata |
| `logseq.Editor.renamePage` | `[oldName, newName]` or `[oldName, newName, redirect]` | `null`; no editor navigation |
| `logseq.Graph.commitPage` | `[page, baseVersion, operations]` | `snapshot`, `applied` |

`target` is `{"before": selector}`, `{"after": selector}`, `{"firstChildOf": selector}` or
`{"lastChildOf": selector}`. The three-argument move spelling is `direction` =
`before`/`after`/`first_child_of`/`last_child_of` followed by the anchor selector.
`commitPage` operations use the same snake_case grammar as the CLI's `commit` command.

`rename OLD NEW BASE-VERSION` and `logseq.Graph.renamePage` use the opaque source version from a
page read. `logseq.Editor.renamePage` observes the current version under the same write lock.
Rename rejects collisions (including aliases and derived names), journals, case-only changes,
namespace cascades and affected references it cannot rewrite safely. It preserves explicit aliases
and durable block IDs. It does not carry an ephemeral identity handoff across file paths: the
renamed page gets fresh ephemeral selectors even when its bytes are unchanged, and reference
blocks whose text changes rotate as well; only unaffected blocks keep theirs. The destination,
rewritten references and old-path removal are installed in that order, with forward recovery from
the durable intent on reopen. The index publishes one revision; the filesystem is not atomic across
paths. Unsafe recovery retains the intent and blocks further writes and scan publication.
[API parity](logseq-api-parity.md) states the complete write contract and its error classification.

### Measuring, and keeping the measurement honest

[Performance](../PERFORMANCE.md) records what each change did to the numbers. Two things keep it from going stale:

`scripts/bench.sh <graph-root>` reproduces the tables. It copies the graph to a temporary directory,
runs `crates/graph/examples/measure.rs` against the copy (the engine tier), then starts the built
`logseq-graph serve` on the same copy and runs `crates/server/examples/measure_serve.rs` against the
child over raw HTTP (the served tier), prints Markdown rows, and removes the copy on exit, so the
named graph is never written to.

The `perf-doc` hook refuses a commit that stages a file under a measured hot path without staging
[Performance](../PERFORMANCE.md) too. The hot-path list lives in `scripts/check_perf_doc.py`; adding a path there is
a decision, because every later commit touching it then owes a row — including a row that says
`not measured`. `prek.toml` is the only hook configuration and `mise.toml` pins every tool the gates
need (rust, prek, typos, python, just, cargo-deny). Enable the git hook shims once per clone:

```sh
mise install
prek install
```

On a fresh clone with no `core.hooksPath`, `prek install` writes the shims into `.git/hooks/`, which
git does not track. If `core.hooksPath` is set, prek honours it and writes the shims into that
directory instead. Clones that followed the old README and ran `git config core.hooksPath .githooks`
must unset that setting before installing — the repository no longer ships `.githooks/`, so leaving the
setting in place leaves the clone without a working hook:

```sh
git config --unset core.hooksPath
prek install
```

The shim records the prek binary path used at install time and falls back to `prek` on `PATH`; after
upgrading prek or mise, re-run `prek install --force` to refresh it. `prek run --all-files` runs every
pre-commit hook by hand, and `prek run --all-files --stage pre-push` runs the pre-push set. The
supply-chain gate is not in that set: `cargo deny check` (`just deny`) is a `pre-commit` hook
filtered to the dependency graph and to `deny.toml`, which define the local dependency/policy inputs.
An ordinary commit skips it; a dependency or policy commit pays ~1.3s. It
fetches the advisory database on every run and fails when it cannot, so an offline commit that
touches one of those files is red — the cached database is not a fallback; be online and commit again, or run
`just deny` to see the same result and warm the cache. A new CVE published while `Cargo.lock` is
untouched does not trigger the local dependency hook; CI runs `just deny` on every configured
push/PR job, and it remains worth running by hand. Builtin
hooks with no `stages` in `prek.toml` fire at both stages, so the two file-rewriting fixers also run
at pre-push; their `^fixtures/` exclude applies at both stages, and `fixtures/** -text` in
`.gitattributes` keeps line-ending conversion away from the byte-exact captures. `git commit
--no-verify` still bypasses the hooks: the check catches forgetting, not refusal. `python3
scripts/check_perf_doc.py --self-test` exercises the check itself against throwaway repositories; it
runs with every `GIT_*` variable stripped, because a linked worktree's hook exports an absolute
`GIT_DIR` that would otherwise send those throwaway repositories' `git add` into the caller's index.

### Verifying against a real graph

The optional `real_graph` integration tests run only when `LOGSEQ_GRAPH_REAL` names a Logseq graph
root; otherwise they print `SKIP=` and pass, so a plain checkout needs no graph.
`scripts/verify-real-graph.sh
<graph-root>` runs them and reports discovery counts, byte-exact round-trip totals, cold and warm
start timings, the storage cost of the projected block text, one bounded search measurement, and the
incremental chain: one `CheckNow` scan after editing, adding, deleting, and renaming a file, and
after touching one whose bytes stay the same, each showing which page moved and which pages kept
their revision. The named graph is only read: the incremental scans change a temporary copy of its
pages, journals, and configuration, and both that copy and the derived index are removed afterwards.

## Language

Project documentation, source comments, identifiers, and commit messages use English by default.
Graph content remains arbitrary Unicode and must not be normalized for presentation.

## Contributing, conduct, and licence

[Contributing](../CONTRIBUTING.md) lists the gates, the hot-path rule and the ADR workflow.
[Code of conduct](../CODE_OF_CONDUCT.md) states the standard for project spaces. This project is
licensed under the [MIT License](../LICENSE).
