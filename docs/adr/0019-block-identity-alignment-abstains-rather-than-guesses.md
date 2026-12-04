# ADR-0019: Block identity alignment abstains rather than guesses

Status: Accepted
Date: 2026-12-03

## Context

Markdown files are the only authority and SQLite is a derived index that can be rebuilt from them at
any time (ADR-0001, ADR-0002). A block that states no `id::` is given a random ephemeral id when its
page is projected; the value lives only in `blocks.ephemeral_id` and is never written back (ADR-0005,
ADR-0012). Every re-projection therefore has to decide which new block continues which old row, from
two readings of one page and nothing else: no edit history, no diff log, and no identity in the file
for the 98.8% of blocks that state none.

That is the evidence available to an external re-projection. An internal write has stronger evidence:
the operation itself says which block it moved, inserted, removed, or changed. The 2026-12-04
amendment carries that knowledge as explicit block lineage through single-page writes and composes
it across a versioned batch. External edits still have only two readings and retain the conservative
alignment below.

Getting that decision right keeps a caller's held id valid. Getting it wrong is worse than an
expiry: the id still exists, so a read through it answers a block and a write through it edits that
block. If that block is not the one the caller read, the caller's text lands on a different block and
no later check can tell — by construction the two blocks read alike, which is why they were
confused.

ADR-0012's 2026-12-03 amendment replaced "any change to a page's bytes expires every id of that page"
with a page-wide content match: a block kept the id of the one old row whose marker kind and own text
read the same, provided that reading occurred exactly once on each side. The intent — an id survives
its neighbour's edit — is kept here. The rule is replaced: content equality alone does not say "same
block", because the page's structure carries evidence the text does not.

Alternatives considered and rejected:

- **Persist an id for every block.** Correct and trivial to align, but it writes a property line per
  block into the user's Markdown, turns a read into a write (ADR-0001), and is not Logseq's
  convention: Logseq states an `id::` only for a block something references.
- **Hash content or path into identity.** Cheap and deterministic, but the value is a function of
  position and text, so after an edit it names whatever block now stands there — the aliasing
  ADR-0009 and ADR-0012 already refuse — and it changes exactly when a held id was supposed to keep
  meaning something.
- **Keep a sidecar mapping table.** A file beside the graph recording "this path held that id" is a
  second authority that can disagree with the files, and a graph that needs it is not rebuildable
  from Markdown alone.
- **Match blocks by content across the whole page**, which is the rule now in force. It is rejected
  below by four ordinary edits.

## Decision

- **An internal write carries explicit lineage.** The document edit returns its candidate bytes and
  a partial bijection from old to new preorder positions. Append, insert, property and task edits,
  removal, same-page move, and every positional batch operation construct that mapping; a batch
  composes it operation by operation. Publication reuses an ephemeral id only when lineage connects
  the rows and the block's own text is unchanged. A marker-only edit may therefore retain its id,
  while a text edit still rotates the target's id. Invalid lineage is an error, never a reason to
  fall back to position or text guessing. Lineage is valid only when both endpoints match: the
  stored baseline must carry the fingerprint of the bytes the edit started from, and the bytes
  re-read after the write must equal its candidate. An unindexed external edit invalidates the first
  endpoint; another writer between replacement and re-read invalidates the second. Either case uses
  external alignment instead. Cross-page moves, renames, and scans currently carry no cross-page
  lineage and use the same conservative external rule.
- **External alignment is decided in ordered passes, and every pass is a partial bijection.** An old
  block pairs with at most one new block, a new block inherits at most one old id, and a pair made by
  one pass is never revised by a later one. The order runs from the strongest evidence to the
  weakest.
- **(a) A stated `id::` anchors its block.** An `id::` occurring exactly once on each side pairs its
  old and new block even when the text changed, because the file states the two are one block and the
  projection is not entitled to overrule a file. An `id::` duplicated on either side (an externally
  copied subtree) pairs nothing: the file no longer says which is the original.
- **(b) An identical unique subtree anchors its root and every descendant.** A subtree that reads
  identically on both sides — marker, heading level, own text, structure, children in order, and
  stated ids — and occurs exactly once on each side, counted with heading levels left out, pairs as
  a whole. This is the pass that carries an id across a
  move or a reordering, because the subtree's own bytes are the evidence that it is the same
  subtree; the page's order is not evidence.
- **(c) Two paired parents align their children among themselves, and only among themselves.** A key
  is a child's own reading: marker kind, heading level, own text, and the set of children already
  paired beneath it (a set, so children reordered under one parent leave it its id). Keys occurring
  exactly once on each side are anchors, and the anchors kept are the longest increasing subsequence
  by new position — relative order is the only evidence that survives a reorder, so crossing anchors
  are dropped rather than put in some order. An anchor whose own reading repeats among the siblings
  is unique only through its children, and children that moved between two same-text blocks do not
  say which of them moved, so such an anchor that crosses any other anchors nothing, and neither
  does one whose twins number differently on the two sides: deleting one twin's line hands its
  children to the other. Uniqueness is
  counted with the heading level left out: a level changes in place as easily as a block moves, so
  `# Notes`, `## Notes` → `## Notes`, `# Notes` is a swap or a level exchange and the file cannot
  say which. Same-text headings are therefore twins whatever their levels, and a heading whose level
  alone changed is paired by its unchanged text. A run of children between two pairs is paired
  positionally only when the old run and the new run read identically key for key, levels
  included, and every key in it occurs the same number of times in every gap on both sides: in
  `a`, `Plan`, `a` → `a`, `Plan` the remaining `a` could be either old one.
- **(d) Everything else abstains.** A block that states no `id::` and that no pass paired mints a
  fresh random id. There is no fallback to first-with-first, no similarity threshold, and no
  stripping from the ends of a gap; a gap is not evidence of anything.
- **Abstention is a safety property, not a failure.** Where the two readings do not distinguish, the
  id expires and the caller re-reads. The cost is one read. The alternative is a silent alias, where
  the id keeps answering — and writing — a block the caller never named, while the identical text
  makes the mistake invisible to every downstream check.
- **Alignment upholds three invariants; a change that breaks one is a defect.**
  - *Partial bijection.* If `(u1, v1)` and `(u2, v2)` are aligned pairs, then `u1 = u2` exactly when
    `v1 = v2`: no id is split across blocks and no block collects two ids, so the live ids of a page
    stay unique.
  - *Content exactness.* Every ephemeral pair agrees on own text. External pairs also agree on
    marker kind; explicit internal lineage can additionally prove a marker-only edit. An id may
    follow its block to a new position or across that marker change, but never to different text, so
    a stale id cannot edit text the caller did not see.
  - *No resurrection.* A minted id comes from the random source, is never derived from a position,
    and is never reissued once its row is gone. An expired id stays expired, so a value a caller
    holds cannot return naming a block it never read.
- **Why a page-wide content match was rejected.** Pairing occurrences in document order silently
  re-binds a held id under four routine edits:
  - *Deleting one of two same-text blocks under different parents.* `- Work` holds `- TODO buy
    coffee` (`u1`), `- Home` holds `- TODO buy coffee` (`u2`). Delete Work's; the page now has one
    such block and the pairing hands it `u1`, so a caller holding `u1` for Work's task edits Home's.
  - *Editing the first of two identical siblings.* `- TODO sync` (`u1`) and `- TODO sync` (`u2`); the
    first is rewritten to `- TODO sync (done)`. The edited block mints, but the untouched second
    takes `u1` out of the queue, so the id of the block that changed now names the block that did
    not.
  - *Inserting an identical sibling above a pair.* Two `- ` bullets (`u1`, `u2`) and a third is
    inserted at the top: `u1` goes to the new bullet, `u2` to the old first, and the old second
    mints. Every id shifts one position, and a caller holding `u2` writes one block above the one it
    read.
  - *Deleting one of two same-text parents carrying different children.* `- Notes` (`u1`, child
    `Secret A`) and `- Notes` (`u2`, child `Secret B`); delete the first subtree and the survivor is
    paired with `u1`, so a caller holding `u1` to clean up under `Secret A` removes `Secret B`.
  In each case the two blocks share a reading but not a place in the tree, and the tree is where the
  distinguishing evidence is. Refusing every repeated key page-wide, as the current rule does, avoids
  those aliases, but it is still page-global and keeps fewer ids: two identical siblings inside an
  otherwise unchanged subtree lose their ids on any edit elsewhere on the page, and a moved subtree
  keeps nothing. Pass (b) keeps both, without guessing.

## Consequences

Positive:

- An ephemeral id never silently changes which block it names. The four edits above expire only the
  ids the tree cannot distinguish during external alignment, and a write through an expired id is
  refused instead of landing on a neighbour. Explicit internal lineage can distinguish those edits
  and preserve the correct survivors, including identical blocks and marker-only changes.
- An externally aligned id survives more than an edit to its own text: where its subtree or its key
  is unique, it follows the block across a move or a reorder, across inserts and deletions above or
  below it, and across an edit elsewhere in the page that leaves one pair of sibling lists as it was.
  A run of identical siblings bounded by no unique anchor is one unit: editing a neighbour of the run
  expires the run too, because nothing inside the two readings says which member is which.
- Equal content fingerprints with identity lineage retain the preorder fast path. A non-identity
  internal lineage may exist even when identical blocks leave every byte unchanged; that case takes
  full publication so their ids follow the operation rather than their positions.
- Both publication paths consume the same identity evidence. The incremental path may fall back to
  full replacement when its structural shortcut does not fit; it must not fall back to a second,
  weaker rule or produce different ids.

Negative:

- An id of an ambiguous external repeat expires, so a caller holding ids across an edit it did not
  make must re-read. That is the deliberate price of never aliasing without operation evidence.
- Internal lineage adds candidate parsing, mapping construction and validation to the write path.
  External alignment needs a second reading of the page — subtree keys and their counts on both
  sides, beyond one `(marker, text)` bucket. These are passes over a page already being parsed and
  written, not another graph scan.
- An external subtree that both moved and changed text anchors nothing and mints, and a reading
  occurring twice on one side anchors nothing either. An outliner that duplicates and then edits
  externally sees more expiries than one that only edits; those are the cases where no rule can know.
- An id is a handle on a *block*, not on its subtree. A block whose own text is unchanged keeps its
  id even when its children change, so an operation that acts on the subtree (delete, move with
  children) must read that subtree again first; the id says which block, not which children.
- This closes the projection's half of the stale-client problem only; see the boundary below for the
  half it does not close.

## Boundary

This decision owns one question: given the stored rows and the freshly parsed blocks of one page,
which row continues which block, and which ephemeral ids survive. Internal operations construct the
evidence in `crates/graph/src/document/edit/lineage.rs`; external alignment lives in
`crates/graph/src/index/projection/alignment.rs`. Shared reuse logic in the projection writer lets
both publication paths consume either evidence without keeping separate identity rules.

It deliberately does not decide whether a caller may write at all. `commit_page` already has a
caller-supplied whole-page `base_version` precondition, and an ephemeral-selector write checks the
projected source fingerprint under the write lock. Durable single-block writes have no
`expected_block_hash` parameter, and the write API has no uniform caller-supplied page precondition.
Adding block-level compare-and-swap or unifying those preconditions is a separate library and RPC
contract change, not something this identity amendment implies. A caller that acts on a whole
subtree must still read that subtree again, because an id names a block and not its children.

Out of scope entirely: merging two divergent versions of a page (ADR-0010 leaves that to the sync
layer), and the choice of which blocks an application writes.
