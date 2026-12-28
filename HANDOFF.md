# Handoff

Current implementation state and the next slices, not an architecture decision or a running
changelog. Replace stale summaries; keep contracts in the ADRs and measurements in
[PERFORMANCE.md](PERFORMANCE.md).

Last updated: 2026-12-28, at `6c8cffe` (`origin/main`). Since the 2026-11-20 release round the
graph gained typed property values and references, planning timestamps, repeaters, logbook clocks
and workflow preference, embedded-block and asset facts, typed directive content, flashcard facts
and review persistence, conservative page rename, Logseq 0.10.9 simple-query alignment (pinned by a
61-case desktop capture), page filters with journal-date and property-value predicates
(ADR-0020–0022), and file-level block-identity lineage with ordered external alignment (ADR-0019).
The served surface gained namespace, block-property and sibling reads, `logseq.DB.q`,
`logseq.Graph.filterPages`, page rename and workflow configuration, while incremental block
publication and page-title refresh reconciliation reduce write and scan churn.

## Current state

Two crates: `crates/graph` is the embeddable engine; `crates/server` builds the CLI and loopback
HTTP server (`POST /api`). Markdown owns product facts; SQLite is a disposable read model.
The current index schema is **23**, parser version **14**; incompatible indexes rebuild from files.

| Landed area | State and references |
| --- | --- |
| Page identity | File-backed and derived no-file page entities share the folded page-name key. Tags, page refs, aliases and namespace parents claim entities; pre-block properties/refs/tags contribute facts. Alias-linked references merge, while aliases do not borrow another page's file/tree. Listings report `has_file`; edits and file snapshots require a file. [ADR-0015](docs/adr/0015-page-identity-includes-derived-entities.md). |
| Block identity | Internal single-page writes and batches carry explicit old-to-new block lineage into both incremental and full publication; lineage is used only when the stored baseline matches the edit's start bytes and the re-read matches its candidate. External alignment is the ordered partial-bijection pass set — stated `id::`, identical unique subtrees, matched siblings, then abstention — and never guesses. Cross-page moves and scans carry no cross-page lineage and use conservative external alignment; a page rename removes the old page rows, so the renamed page gets fresh ephemeral selectors even when its bytes are unchanged, while unchanged blocks on rewritten reference pages may keep theirs through ordinary external alignment. Both publication paths consume the same evidence. [ADR-0012](docs/adr/0012-ephemeral-block-identity-is-projection-scoped.md), [ADR-0019](docs/adr/0019-block-identity-alignment-abstains-rather-than-guesses.md). |
| Content search | Folded FTS5 trigrams handle needles of at least three characters; a second FTS5 index of CJK unigrams/bigrams handles all-CJK 1–2-character queries. A bounded 101-match probe selects full BM25 for at most 100 matches or unranked rowid order above that. Other short needles, including mixed scripts, still scan. Literal substring and snippet contracts remain. [ADR-0016](docs/adr/0016-content-search-uses-a-folded-trigram-fts5-index.md). |
| Parser parity and projected facts | Bare `-` continuations, boundary blank lines, unclosed fences, backtick info strings and dash-only block openings follow the pinned official parser. Property values and typed references, block embeds, local asset targets, planning timestamps (including inline forms), task markers/priorities and logbooks project into facts, and Logseq directives are parsed into typed content sections. No page-name, normalized-block-text, content-block-count, ordered-tree, page-alias or page-tag differences remain on the pinned 274-page / 5,189-block corpus; the committed `public-graph` fixture also compares ordered trees, refs, block refs and derived no-file names. Pinned differences remain in [Corpus parity](docs/corpus-parity.md). |
| Simple-query DSL | Case-insensitive task/priority operands (`todo` alias and `[a b]` operand lists), top-level `sort-by`, journal-title endpoints read by the configured title format and fallback formats, nested boolean sets, multi-operand `not` as complement of `and`, property value matching, inclusive journal ranges and the graph's own `(between scheduled ...)` / `(between deadline ...)` forms are implemented. Range endpoints are sorted; relative days/weeks/calendar months/years and validated `YYYYMMDD` work. Property matching runs in SQLite through a deterministic function. A 61-case Logseq 0.10.9 desktop capture compares query membership, refusals and sort order; pinned differences and unsupported forms are in [query semantics](docs/engine-reference.md#simple-query-semantics). |
| Page filters and journal dates | `Graph::reads().filter_pages` (CLI `filter-pages`, RPC `logseq.Graph.filterPages`) is a typed extension read, not a Logseq query. It filters by page kind, file presence, preamble property presence/absence, latest-line property value (including negation with the simple-query value rule) and typed journal-date property bounds (`any`/`earliest`/`latest`, explicit inclusive/exclusive bounds and caller-supplied `today`). Bare date strings are never parsed; only references resolving through indexed journal titles count. Schema 23 projects `page_property_refs.journal_date`. [ADR-0020](docs/adr/0020-page-filters-are-extension-reads.md), [ADR-0021](docs/adr/0021-journal-date-page-properties-have-a-typed-filter.md), [ADR-0022](docs/adr/0022-page-filters-compare-property-values.md). |
| Tasks, planning and workflow | Task markers/priorities, scheduled/deadline timestamps with repeaters and `:LOGBOOK:` clocks are parsed and editable through library `edit_task` / `edit_task_at` (including repeat completion, `SetRepeater` and clock entries). Graph `:preferred-workflow` is read by `Graph::preferred_workflow`, exposed as `preferredWorkflow` in `logseq.App.getUserConfigs`, and written by `set_preferred_workflow` / `logseq.App.setCurrentGraphConfigs` (only that key). Other honoured configuration keys cover file/journal formats, property rules, favorites, timetracking and logbook settings. [Engine reference](docs/engine-reference.md#planning-timestamps-and-journal-days). |
| Flashcards and SRS | Engine-only `BlockFacts::flashcard` / `flashcard_facts` recognize direct card references and typed `card-*` properties; static and caller-templated `{{cards ...}}` queries run through the simple-query engine; review state and SM-5 scheduling are computed with explicit time/zone, and `review_card` persists the six properties plus the OF matrix as a recoverable two-file write. No RPC or CLI surface exists yet. [Engine reference](docs/engine-reference.md#flashcards). |
| Writes | Nineteen served write methods cover seventeen own `logseq.Graph.*` writes, `logseq.Editor.renamePage` and `logseq.App.setCurrentGraphConfigs`. `ensureBlockId` explicitly grants durable identity and is a no-op for an existing ID. Cross-page moves accept id-less moved blocks and anchors, recovering through durable IDs or child-index paths bound to pre-write hashes. `removeBlockRange` deletes an inclusive sibling run and its subtrees in one revision; it rejects reversed, cross-parent and cross-page ranges. Single-page writes now refuse to answer from a page rewritten before their re-read. [Write contracts](docs/logseq-api-parity.md#served-writes-own-api-not-official-parity). |
| Page rename | Conservative page rename is exposed by the library (`rename_page` / `rename_page_current`), CLI (`rename OLD NEW BASE-VERSION`) and RPC (`logseq.Graph.renamePage`, `logseq.Editor.renamePage`). It stages verified candidate bytes and a versioned intent, installs destination then supported reference rewrites then old-path removal, preserves explicit aliases and durable block IDs, and recovers only a verified prefix. Collisions, journals, case-only changes, namespace cascades, merges and unsafe reference forms are refused. [ADR-0004](docs/adr/0004-writes-commit-files-before-replacing-index-pages.md), [Write contracts](docs/logseq-api-parity.md#served-writes-own-api-not-official-parity). |
| Concurrent reads | `SharedGraph::read(&self, ...)` leases one of four read-only SQLite connections by default. The exclusive `Graph` API remains available. RPC releases its startup-state mutex before read/write execution; writes and strict freshness scans use the serialized writer. Indexed values and revision metadata share a snapshot; generation changes reopen pooled connections and register all SQL functions, including `search_cjk_tokens` and `query_property_matches`. In-memory indexes use the serialized fallback. [ADR-0017](docs/adr/0017-concurrent-reads-use-a-bounded-connection-pool.md). |
| Served wire and auth | `serve` requires a bearer token under the official rule — `--api-token` (repeatable) or `LOGSEQ_API_TOKEN`, checked before the body is read, refusal is HTTP 401 in Fastify's `{statusCode, error, message}` plus `code -32001` / `kind "unauthorized"`, and an `OPTIONS` preflight is answered 204 with the official CORS headers before the token check. Success answers HTTP 200 with the bare result value (no JSON-RPC envelope or id echo); failures pair the transport status with the Fastify shape plus `code`/`data`. `crates/server/tests/rpc/official_shapes.rs` replays every captured official answer's *shape* against a sandbox server, so a missing key breaks the build rather than a client. [ADR-0018](docs/adr/0018-the-served-api-requires-a-bearer-token.md). |
| Service and publication | Filesystem notifications refresh paths, with polling fallback and shared scan-failure observations; refresh reconciles page-title swaps, duplicates and case-only renames. With `OpenOptions::with_skip_unreadable_pages(true)` an unreadable file is omitted and reported through `skipped_pages`; by default a scan fails closed on an unreadable page. Socket deadlines and bounded connection/handler slots prevent stalled clients from exhausting request workers. Full reprojections build and catch up unlocked, then publish only after zero-delta verification; eight unsuccessful rounds retain the previous generation and return a retryable failure. A publication budget (`OpenOptions::with_publication_budget`, default 5 s) bounds the locked verification: an expired sweep releases the lock for another catch-up and is never reported as unchanged, and database fsyncs happen before the lock. The sweep still stats every file, so its work grows with graph size; only the time a writer waits is capped. Writes re-project changed pages incrementally where facts and identity rules permit. [ADR-0004](docs/adr/0004-writes-commit-files-before-replacing-index-pages.md). |

The CLI owns the per-graph platform-cache policy; the library receives an index path. The CLI also
exposes `filter-pages`, `namespace`, journal creation, versioned page commits, explicit identity
grants, sibling-range removal and page rename. See [README.md](README.md) for setup and [the engine
reference](docs/engine-reference.md) for the full read/write/RPC surface rather than duplicating
argument tables here. The library retains richer engine-only reads and writes — block snapshots and
ancestors, block-fact/flashcard/card queries, SRS review persistence, `resolve_block_ref`, task
editing and page-tree reads — which the RPC surface does not expose.

## Contracts to preserve

- `document` is pure; `source` owns graph file I/O; `index` owns SQL; `engine` orchestrates.
  [ADR-0003](docs/adr/0003-code-is-organized-around-five-boundaries.md) and [AGENTS.md](AGENTS.md)
  map the boundaries and paths. Parser facts and edits now live under `document/facts/` and
  `document/edit/`; the performance hook covers both directories recursively.
- Writes preserve untouched bytes, commit files before replacing whole-page index rows, and retain
  move-intent recovery. Configuration mismatches can require unlocked reprojection before editing;
  matching configurations do not require a graph scan for each write. Internal lineage is valid only
  against the stored baseline and the re-read candidate; an unindexed external edit or racing writer
  falls back to conservative external alignment, never positional or text guessing.
- `PageVersion` identifies one file's source bytes, not the SQLite revision. Ephemeral selectors
  are projection-scoped; writes validate their indexed fingerprint under the graph lock before
  trusting their child paths. Neither stale paths nor ephemeral IDs are durable identity. Rename is
  forward-recoverable and does not yet carry ephemeral identity across a path change.
- Freshness remains explicit: `LastScan` is fail-closed after a recorded scan failure, `AllowStale`
  marks that failure, and `CheckNow`/`VerifyContent` scan before answering. Same-size edits with a
  restored mtime can evade the fast path; content verification is the remedy. `page_versions`
  compares index and disk fingerprints without running any freshness scan. Page filters never read
  the clock or parse bare dates; journal dates come only from resolved references, and the caller
  supplies `today`.
- Read metadata reports the graph instance, revision, staleness and last successful scan time.
  Source snapshots describe current file bytes; their version is not a promise that the index has
  projected those same bytes. Pool callbacks must not recursively acquire the pool/writer.
- Use `crates/graph/tests/support` for new integration-test graph fixtures. Do not modify official
  captures to match local output or mistake an own RPC method for official API equivalence.

## Verification and CI

Measured on this checkout at `6c8cffe` with the pinned toolchain, using
`mise exec -- cargo test --workspace`: **1,582 passed, 0 failed, 0 ignored**. This comprises **558
library unit tests, 746 library integration tests, 92 CLI/server unit tests and 186 CLI/server
integration tests**; rustdoc and the Windows-replacement crate add zero tests. Optional real-graph,
official-capture and docs-corpus comparisons return early without their required inputs, so this
total is not evidence that those external comparisons ran.

`mise exec -- just check` runs spelling, workspace tests, format checking, Clippy for all targets
with `-D warnings`, the performance-hook self-test, library rustdoc with `-D warnings`, and
commit-subject validation against `origin/main...HEAD`. `prek.toml` also enforces staged hot-path
performance documentation and commit-message shape; its pre-push hook runs workspace tests.

**CI exists:** [.github/workflows/ci.yml](.github/workflows/ci.yml) runs on pull requests and pushes
to `main` or `devin/**`, with an `ubuntu-latest` / `macos-latest` / `windows-latest` matrix. The
second Windows job is a shard that runs only `just test-windows-remaining` (the remaining graph
integration targets and the rest of the workspace tests). Each non-shard job checks out full
history at the authored PR head (not the synthetic merge commit), installs mise and Rust lint
components, restores the Rust cache, then runs `just check` (or `just check-windows-graph` on
Windows) and **`just deny`** in `bash`. macOS canonicalizes `TMPDIR`; Windows exists
here because the `#[cfg(not(unix))]` branches compile nowhere else, and it is the only runner that
executes the Windows durability path — described as weaker than Unix in
[ADR-0004](docs/adr/0004-writes-commit-files-before-replacing-index-pages.md), with the `#[cfg(unix)]`
tests skipping there. Supply-chain checking is separate from local `just check` because it fetches
advisories; CI runs it on every non-shard job and the scheduled [deny workflow](.github/workflows/deny.yml)
catches an advisory published while the lockfile is unchanged. CI does not provision a private graph
or running official Logseq service. `just msrv` (`cargo +1.89 check --workspace`) remains manual.

Useful commands:

```sh
mise exec -- just check
mise exec -- just deny
mise exec -- just msrv
mise exec -- python3 scripts/check_perf_doc.py --self-test
scripts/verify-real-graph.sh /path/to/graph
scripts/bench.sh /path/to/graph
```

The last two operate on temporary copies; never edit the user's graph to benchmark. Report the
graph shape, toolchain/profile, machine load and before/after numbers under PERFORMANCE.md's
rules. Concurrent-read measurements include a cheap indexed-read regression, not just the
scan-heavy throughput improvement.

## Next slices and remaining limits

1. **Bound rebuild publication lock time at roughly one million pages — locked waiting is capped; the sweep itself is not.** The unlocked shadow builder, iterative zero-delta catch-up and budgeted final verification are implemented; do not redo them. `engine/reprojection.rs::publish_shadow` verifies with `has_changes` under the lock, stops at `OpenOptions::with_publication_budget` (default 5 s), releases the lock and retries an incomplete sweep, and syncs the database before taking the lock (ADR-0004). Per-file stat is deliberately retained: an in-place overwrite does not change parent-directory metadata. Remaining: the verification work is still O(graph size), so beyond roughly a million pages an expired budget exhausts the eight catch-up rounds instead of publishing, and pointer sync has no hard latency bound. Any further reduction must keep stale scan bytes, configuration changes and writer revisions out, and retain atomic generations, catch-up exhaustion, identity reconciliation and move intent.
2. **Expand official evidence, not local guesses.** `fixtures/expected/db_q.json` still captures only `(page-property :type [[ADR]])`; the four prepared docs-graph `logseq.DB.q` captures (`db_q_task_priority`, `db_q_between`, `db_q_nested`, `db_q_property`) have not been taken. The 61-case Logseq 0.10.9 desktop capture compares task/priority, date and nested-property query semantics through `logseq.Graph.query` on a synthetic graph, and `official_queries.rs` pins membership, refusals and sort order; fresh official HTTP captures of those forms and of the served write surface are still missing. The captured `getAllPages` has no complete no-file name list, so exact derived-entity population parity on the docs graph is not established; the committed `public-graph` fixture compares its 23 no-file names with pinned differences. Served writes remain this repository's own API, and rename has shape/storage tests but no official runtime capture. Capture against a running official instance before making equivalence claims.
3. **Keep explicit compatibility boundaries visible.** General Datalog, query presentation/Clojure forms, sampling, nested or repeated `sort-by`, timestamp `between` (`created-at`), `(scheduled …)` / `(deadline …)` predicates and unknown date units/words remain unsupported; the graph's own `(between scheduled start end)` and `(between deadline start end)` forms are supported. Raw property text still loses upstream value-kind information, so the page-name fallback can fold quoted/config-excluded strings. Page properties come from the pre-block, not the first dash block; no synthetic pre-block selector is invented. The RPC surface now serves namespace, block-property and sibling reads, but block snapshots/ancestors, block-fact and flashcard/card queries, SRS review writes, `resolve_block_ref` and task editing remain engine-only. Arbitrary partial-line/cross-parent deletion is not defined by the implemented sibling-range API.
4. **Page rename stays conservative.** Rename is exposed by the library, CLI and loopback RPC and is forward-recoverable, but merge, namespace cascades, case-only changes, journal rename and unsafe reference forms remain out of scope. It does not carry ephemeral block identity across the path change: the renamed page gets fresh ephemeral selectors even when its bytes are unchanged, and reference blocks whose text changes rotate as well; only unaffected blocks keep theirs.

Reference material: [ADR index](docs/adr/README.md), [API parity](docs/logseq-api-parity.md),
[corpus parity](docs/corpus-parity.md), [lint policy](docs/lint-policy.md),
[LESSONS.md](LESSONS.md), and [PERFORMANCE.md](PERFORMANCE.md). Historical performance and lint
experiments are evidence at their stated revision, not current-state claims.
