# Write differential plan and conservative page rename

This is a test plan, not a parity claim. The own `logseq.Graph.*` writes keep their existing
[served contract](engine-reference.md#served-write-contract); none becomes an alias for
`logseq.Editor.*`. Conservative page rename is implemented in the library, CLI and loopback RPC
as described below; the remaining per-operation cases and captures are still test-plan material,
not official write equivalence.

## Baseline and evidence

The own served write surface is `createPage`, `createJournal`, `appendBlock`,
`prependBlockInPage`, `insertBlock`, `insertBatch`, `updateBlock`, `removeBlock`,
`removeBlockRange`, `moveBlock`, `upsertBlockProperty`, `removeBlockProperty`,
`setBlockCollapsed`, `ensureBlockId`, `deletePage`, `commitPage`, `renamePage` (also served as
`logseq.Editor.renamePage`) and `setCurrentGraphConfigs` (task workflow only).
`commitPage(page, baseVersion, operations)` is a one-file batch, not an SDK tree insert: zero-based
child paths address the result of the preceding operation, and stale versions and invalid
operations refuse the entire batch before replacement. It supports editable text, split, merge,
unwrap, indent, outdent, insert, move, collapsed state and marker changes.
Arbitrary character ranges, cross-block or cross-file text selections, and raw search-and-replace
are out of scope. Split's UTF-8 byte offset is within one block's editable text, not a range API.

Own evidence: `document/edit/` produces lossless candidates; `engine/batch.rs` and
`engine/write/{page,commit,moves,recovery,rename}.rs` orchestrate them; `source/{write,rename}.rs`
distinguish no-clobber creation, same-directory checked replacement, recycling and
forward-recoverable rename intents. Official **source** evidence below
is pinned to [Logseq 0.10.9](https://github.com/logseq/logseq/tree/c67b8b5fa47f8fe1e1954226c9bdfabd46ebb968):
[SDK types](https://github.com/logseq/logseq/blob/0.10.9/libs/src/LSPlugin.ts),
[renderer API](https://github.com/logseq/logseq/blob/0.10.9/src/main/logseq/api.cljs),
and `src/main/frontend/handler/{page,editor,dnd,editor/property}.cljs`. **Capture** means the
0.10.9 Linux AppImage's loopback `POST /api` plus a before/after on-disk diff, not a conclusion
from an HTTP status alone. **To verify** means no runtime claim.

Use separate disposable copies outside this repository of public [`logseq/docs` v0.9.2](https://github.com/logseq/docs/tree/v0.9.2)
(`8f9f0c4a73cb4a75f64e3ddd50b098e6e62769b9`). Add only these probe pages, using the public graph's
Markdown and alias examples; no user graph is needed. Here `A`, `B` and `C` denote
`10000000-0000-4000-8000-000000000001`, `…0002` and `…0003`, respectively (replace only the final
digit of `A`). Write `id::` indented below the corresponding block.

- `pages/W1 Probe Alpha.md`: preamble `title:: W1 Probe Alpha`, `alias:: W1 Probe Alias`, blank
  line; `- Alpha anchor` with `id:: A`, `probe-key:: before` and a child `Alpha child`; then
  `- Alpha tail`.
- `pages/W1 Probe Beta.md`: `- Beta anchor` with `id:: B` and child `Beta child`; then sibling
  blocks `[[W1 Probe Alpha]] #[[W1 Probe Alpha]] [[W1 Probe Alias]]` and
  `` ((A)) and `[[W1 Probe Alpha]]` `` (use the full UUID in the block ref).
- `pages/W1 Probe Namespace.md` and `pages/W1 Probe Namespace___Leaf.md`: one block each,
  `Namespace parent` and `Namespace child`; `journals/2025_03_08.md`: one block referencing Alpha.
  The public graph uses `:file/name-format :triple-lowbar`.

Before any HTTP write, check `App.getCurrentGraph` points to the exact disposable root and
`Editor.getBlock` returns both anchors. Compare graph-relative file paths and bytes (including
the recycle bin and `logseq/config.edn`), block trees, selectors and refs before/after each
request. Wait for the official file sync, not just the response; reopen from files to distinguish
a returned UUID from an `id::` that survives import. Reset or discard the copy between independent
cases. Own RPC cases that change files outside the server and assert index state must use
`Server::start_without_watcher`.

## Per-operation cases

In the table, A/B/C are blocks; Alpha/Beta mean the full fixture names above. Own arguments are
positional (`target` is one of `before`, `after`, `firstChildOf`, `lastChildOf` with a selector).
On own single-page writes, surviving blocks keep ephemeral selectors when their own text is
unchanged and lineage validates (ADR-0019); a text edit mints a fresh selector for the target,
while marker, priority and planning edits keep it when own text is unchanged. Durable IDs persist
unless their block or property is removed. Cross-page moves use conservative external alignment;
a page rename removes the old page rows, so the renamed page gets fresh ephemeral selectors even
when its bytes are unchanged, while unchanged blocks on rewritten reference pages may keep theirs.
For ordinary single-file edits, refusal leaves bytes and revision alone; a post-commit failure
keeps the landed bytes and the next scan repairs the projection. Resetting a disposable graph is test
cleanup, not a rollback guarantee. The official source order is not evidence of undo or crash
atomicity; fault/restart behaviour is **to verify** for the official methods.

| Operation and arguments | Own expected file diff, refusal/recovery and IDs | Official 0.10.9 evidence and comparison |
| --- | --- | --- |
| Create: own `createPage(name)`, `createJournal(date)`; SDK `createPage(name, properties?, {redirect?, createFirstBlock?, format?, journal?})`. Use `W1 Probe Created`, repeat with a property, and try the next unused journal date. | Create a zero-byte file at the encoded `pages/` path or configured `journals/` path, no blocks or IDs. Duplicate file name refuses without overwriting. A failed reread or projection uniqueness conflict attempts to remove only the file just created; other post-write index failures keep it. | **Source** `create_page` returns an existing entity without applying new properties; otherwise `page/create!` can create a first block, set properties and establish namespace entities. Journal creation flags and reopen behaviour **to verify**. |
| Single insert: own `appendBlock(page,text)`, `prependBlockInPage(page,text)`, `insertBlock(target,text)`; SDK `insertBlock(blockOrPage,content,{before?,sibling?,focus?,customUUID?,properties?,…})`, `appendBlockInPage`/`prependBlockInPage` `(page,content,{properties?})`. Use B or the created page and `Created anchor`. | Add one block at the chosen location on an existing file. No implicit `id::`; insert/prepend answer the new ephemeral selector, append answers the page. A missing target refuses. | **Source** `insert_block` accepts a page name (can create it) or a UUID; a supplied `customUUID` or `properties.id` is checked for duplicates and passed as `id`. Do not equate SDK focus or page shorthand with own selector addressing. |
| Update: own `updateBlock(A,text)`; SDK `updateBlock(A,content,{properties?})`. Change Alpha anchor to `Updated anchor\nupdated continuation`. | Replace only A's own lines; keep its marker, `id::` and `collapsed::` unless supplied in replacement, and its child. Ordinary property lines are not implicitly preserved by this operation (`commitPage`'s `EditText` preserves them). Text that creates a new structural block refuses; A still resolves by its original ID for this case. | **Source** `update_block` sets edit input if A is actively edited, otherwise invokes `editor/save-block!`. Test with no active edit and compare indentation, old properties and both block IDs. |
| Batch insert: own `insertBatch(after(B),["Batch parent","Batch sibling"])`; SDK `insertBatchBlock(B,[{content:"Batch parent",properties:{id:C},children:[{content:"Batch child"}]},{content:"Batch sibling"}],{sibling:true,keepUUID:true})`. | After B's entire subtree, insert two flat single-line siblings in order, no `id::` lines, answer two fresh selectors in that order, one replacement/revision. An invalid second text leaves both absent; empty list with resolved anchor writes nothing. | **Source** `insert_batch_block` accepts one node or a tree array, `{before?,sibling?,keepUUID?}`, checks existing explicit UUIDs with `keepUUID`, and delegates to `insert-block-tree-after-target`. This export returns `nil` despite the SDK type; check tree/disk and persistence of C, including a repeat with the same C. |
| Move: own `moveBlock(selector,target)`; SDK `moveBlock(sourceUuid,targetUuid,{before?,children?})`. Use a disposable source subtree with `id:: C` and a child on Beta, move under A; also try same-page sibling order and moving into one's own subtree. | Cut/paste the entire subtree, change indentation only as needed; C is unchanged and no ID is added to its child. Own supports explicit first/last-child and before/after. Cross-page: write intent, destination first, then source, then one projection transaction. Refusal is unwritten; a landed partial move is recovered on open without rollback. | **Source** `move_block` gives `before` precedence over `children` and delegates to `dnd/move-blocks`; it refuses mixed formats and uses an outliner transaction. Same-page and invalid-target variants remain **to verify**. |
| Delete: own `removeBlock(C)`, `removeBlockRange(first,last)`, `deletePage(name)`; SDK `removeBlock(C)`, `deletePage(name)`. Use the moved subtree, an inclusive run of Beta siblings, and `W1 Probe Created` after insertion. | Remove the whole subtree or inclusive sibling run; an invalid range changes neither endpoint. Removed IDs stop resolving. Page delete moves the exact bytes to `logseq/.recycle/pages_<filename>` (suffix on collision), then removes file-backed rows; inbound claims can still derive a no-file name. No automatic restore after recycle. | **Source** `remove_block` passes `includeChildren=true`; `page/delete!` retracts blocks and requests unlink, but may retain namespace/alias entities. Electron's `:unlink` handler recycles graph pages. No corresponding SDK range operation in this comparison. |
| Properties: own/SDK `upsertBlockProperty(A,key,value)`, `removeBlockProperty(A,key)`; use `probe-key` with `after`, remove twice, and try a separate `id` edit. Own `setBlockCollapsed(A,bool)` and `ensureBlockId(selector)` are specialized writes. | Upsert or cut the one normalized-key line; absent remove and multiline values refuse. Folding writes `collapsed:: true`; unfolding removes the property if present. Only explicit ID writes grant durability; removing `id` breaks block refs, and `ensureBlockId` is a no-write when a valid ID is already present. No page-property selector is implied. | **Source** `editor/property` updates the property map and regenerates property content, not a byte splice. SDK `setBlockCollapsed(uuid,flag)` also accepts `toggle` and `{flag:…}`; there is no `ensureBlockId` equivalence established here. |
| Rename: SDK `renamePage(oldName,newName)` (the export also takes `redirect?`); own `rename_page(oldName,newName,baseVersion)` (CLI `rename`, `logseq.Graph.renamePage`) and current-version `rename_page_current` (`logseq.Editor.renamePage`). Use Alpha → `W1 Probe Gamma`; separately try a case-only spelling, Beta collision, alias target, namespace parent, and journal. | **Implemented**: move the page, edit the governing title and supported incoming targets, preserve explicit aliases and durable block IDs, and publish all affected pages in one revision after recoverable source writes. Refuse case-only names, collisions (including aliases and derived destination claims), journals, namespace/nested titles, favorite/home names and unsafe reference forms. A refusal writes no bytes; a partial commit is reported and recovered forward, never undone. The renamed page gets fresh ephemeral selectors even when its bytes are unchanged; changed reference blocks rotate too, while unaffected blocks keep theirs. See below. | **Source** `page/rename!` has distinct case-only, merge-on-existing-target, and namespace/nested-title paths. `rename-page-aux` keeps the in-memory page UUID, updates title/refs, skips the file rename for journals, and schedules affected files for sync. Collision with an alias-only target and ID survival across re-import are **to verify** against the official runtime. |

### AppImage capture

These are observed deltas, not exact-match targets for own writes. The HTTP calls below returned
200, including the duplicate batch error. The block reads are from the live process; only UUIDs
also seen as `id::` in the post-write file are evidence of on-disk identity.

| Case | HTTP body or read-back and on-disk delta |
| --- | --- |
| Create, repeat, insert | `createPage` with `createFirstBlock:true`, `format:"markdown"`, `redirect:false` returned a page UUID but made no file. Repeating it with `probe-key:"ignored"` returned the same UUID and no property. `insertBlock` with `focus:false` returned a block UUID and first materialized `pages/W1 Probe Created.md` as `-\n- Created anchor`, with no `id::`. |
| Update A | Body `null`. Added the continuation, removed `probe-key:: before`, preserved `id:: A`, and serialized the existing child's indent as a tab instead of two spaces. `getBlock(A)` still returned A and its child. |
| Insert batch after B | Body `null`. Inserted `Batch parent`, `id:: C`, a nested `Batch child` and `Batch sibling` in that order in Beta; Beta's existing child was also reindented. The new child had a returned UUID but no `id::`. Reusing B as a batch node's `properties.id` yielded `{"error":"Custom block UUID already exists (10000000-0000-4000-8000-000000000002)."}` with no byte change. |
| Move C under A | Body `null`. The three-line subtree left Beta and became A's **first** child, before `Alpha child`. `id:: C` and the live child UUID survived; no `id::` was added to that child. |
| Property writes on A | Bodies `null`. Upsert added `probe-key:: after` following `id:: A`; remove cut it, and the second remove changed no bytes. A remained readable by its stated ID. |
| Delete C, delete created page | Bodies `null`. Removing C dropped all three subtree lines and `getBlock(C)` returned `null`. Deleting the created page moved its 18 bytes to `logseq/.recycle/pages_W1 Probe Created.md`. |
| Alpha → Gamma | Body `null`. `pages/W1 Probe Alpha.md` disappeared; `pages/W1 Probe Gamma.md` differed from the former file only in `title:: W1 Probe Gamma`. Beta's live page ref and bracketed tag and the journal's ref changed to Gamma. `alias:: W1 Probe Alias`, its ref, `((A))`, `id:: A`, and the inline-code spelling in a separate block were unchanged. |
| Namespace and collision | Bodies `null`. Renaming `W1 Probe Namespace` moved both its file and `W1 Probe Namespace___Leaf.md`. Renaming Gamma onto Beta recycled Gamma, appended its content (including title/alias lines) to Beta, retargeted Gamma's refs, and both A and B still resolved in the live process. |
| Case and journal | Bodies `null`. `W1 Probe Case` → `W1 Probe CASE` changed the filename only and retained the live page UUID. `Mar 8th, 2025` → `W1 Probe Retitled Journal` retained the live UUID, journal flag and day `20250308`; `journals/2025_03_08.md` and the other captured paths did not change. |

## Implemented conservative own rename

1. **One ordinary page.** Resolve the exact folded page name with `page_name_key`, not an alias
   fallback. Require a Markdown file in `pages/` and a matching source `base_version`. Reject
   no-file names, aliases ambiguous with another page, journals, identical or case-only names,
   namespace names or descendants that would need a cascade, and nested page titles that would
   need their own rename. Refuse a destination that is any existing page entity (including alias,
   tag/ref-only entity or namespace), an occupied filesystem path even if not indexed, or a name
   that cannot round-trip through configured filename encoding. No merge, clobber, or new alias
   for the old title. Refuse unsupported names or unsafe paths before any durable intent.
2. **File and title agree.** Write `pages/<encoded-new>.md` using the existing name codec and
   confirm discovery reads it as the new title. A filename-named page needs no extra `title::`.
   For a single governing preamble `title::`, replace only its value; refuse ambiguous declarations
   and front-matter title overrides in the first release. A journal can be a referencing file;
   only a journal as the rename subject is refused. Preserve explicit aliases and references
   written to those aliases; do not turn an alias into an implicit redirect or another filename.
3. **Rewrite targets, not strings.** Inventory current Markdown files including pre-blocks,
   journals and self-refs; do not use a last-scan backlink list as authority. Rewrite exact folded
   target spans in `[[Old]]`, `[[Old|label]]`, `[[Old][description]]`, `#[[Old]]` and bare `#Old`
   (promote to a bracketed tag if the new name cannot be a bare tag). Include those syntaxes in
   property values when the parser identifies them as links/tags; preserve labels, prose, code,
   `((uuid))`, whitespace outside the target and unrelated keys. Namespace prefixes derived by
   projection are not literal matches. Refuse if an active affected reference cannot be rewritten
   safely (e.g. plain alias/tag property entries, an affected embedded/query form or a configured
   favorite/home name); do not guess at source spans. Raw paths in ordinary Markdown links, Org
   files and text outside the supported file graph are not covered by this contract. Reparse
   every candidate and check block structure, properties, IDs and ref targets before writing.
4. **One durable intent, one projection commit.** Under the existing graph lock and configuration
   gate, discover and hash current inputs. Record a versioned rename intent beside `write.lock`,
   including old/new paths and deterministic per-path pre/post fingerprints (including absence),
   enough to finish without the original SQLite cache. Stage recoverable candidate bytes, then
   install the destination atomically without replacing an existing path, replace verified ref
   files in deterministic order, and remove the verified old path last. Sync each affected
   directory per ADR-0004. Verify current inputs before writing and re-observe actual bytes before
   projection; a non-cooperating writer is not locked out. On success remove the old file baseline,
   replace every affected page and its facts in one SQLite transaction, advance one revision, then
   clear the intent. A read sees the old or the new index, not a partial index, but the filesystem
   is not atomic across paths. Expire old ephemeral selectors for the renamed page even when its
   content bytes did not change; changed reference blocks rotate, and unaffected blocks keep theirs.
5. **Recover forward or refuse.** Inject a stop before each file step, before/after projection and
   before intent cleanup. Reopen with the original and a fresh index; a legal on-disk prefix
   resumes to the verified post state and a fully landed source operation only needs projection.
   Missing/unreadable unexpected inputs, a foreign fingerprint, or an impossible ordering must
   retain the intent and refuse recovery without overwriting outside changes. Do not publish
   transient duplicate pages/IDs from a staged destination as a recovered normal graph. Test
   that no second writer or ordinary scan can bypass an unresolved intent. After success verify
   old-name claims and backlinks, the alias, durable block refs, unaffected bytes and old/new
   selector behaviour. Include negative tests for collisions and stale source/ref bytes.

**Status:** implemented as the conservative own rename above (`Graph::rename_page` /
`Graph::rename_page_current`, CLI `rename`, RPC `logseq.Graph.renamePage` /
`logseq.Editor.renamePage`). [ADR-0004](adr/0004-writes-commit-files-before-replacing-index-pages.md)
records the forward-only multi-file rename intent and
[ADR-0012](adr/0012-ephemeral-block-identity-is-projection-scoped.md) records that a path change
gives the page fresh ephemeral selectors. The engine unit tests in `engine/write/rename.rs`, plus
`rename_page_serves_versioned_and_editor_shapes` and
`rename_requires_the_source_version_and_updates_references`, cover the implemented refusals,
recovery and served shapes. No fresh official write capture or equivalence claim accompanies it;
the remaining unverified official-capture items are the alias-only collision and ID survival
across re-import noted above.
