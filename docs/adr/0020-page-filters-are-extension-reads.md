# ADR-0020: Page filters are extension reads, not Logseq queries

Status: Accepted
Date: 2026-12-16

## Context

Logseq already uses "query" for two different surfaces: the simple-query DSL and advanced DataScript
queries. This library mirrors the simple-query DSL (ADR-0013) and deliberately refuses advanced
Datalog. Questions about page properties that the simple-query grammar does not express, such as
pages missing a property or pages whose property value is old, therefore have no compatible Logseq
query to answer them.

Adding a new predicate to the simple-query grammar would turn a Logseq-compatibility surface into a
mixture of upstream and local semantics. Building a Datalog engine would add a second query model
and an entity layer this projection does not have. Callers still need a bounded way to select pages
by explicit page facts, including a property in the page preamble.

## Decision

- A graph extension read is an own read under the `logseq.Graph.*` RPC namespace. Library callers use
  typed request and result types. It is not part of the Logseq simple-query grammar, does not accept
  Datalog or EDN query maps, is not accepted by `logseq.DB.q` or `logseq.Graph.query`, and makes no
  Logseq API parity claim.
- The first extension read is `logseq.Graph.filterPages`, with the library entry point
  `Reads::filter_pages`, the typed request `PageFilter`, and the CLI command `filter-pages`. It
  filters projected pages by explicit criteria: page kind (regular page or journal), file presence,
  and presence or absence of a named page property. The property key uses the shared property-key
  rule, and page properties mean the page preamble, as elsewhere in this library.
- A page-filter result is a list of page summaries with the same name, kind, journal day, block
  count, file presence, and revision facts as the page listing. Matches use the deterministic page
  order, an explicit limit with a truncation flag, and the same freshness and revision contract as
  other reads.
- A page property remains a fact. The filter does not interpret a property value as a date, choose a
  latest occurrence, or know domain keys such as `verified`. Verifying dates, 60-day cutoffs, and
  unverified/stale semantics belong to the caller's domain.
- The Logseq simple-query grammar keeps its existing meaning and parity tests. Advanced Datalog
  remains refused.

## Consequences

Callers can ask for pages with a missing or present property, excluding journals and no-file pages
when they choose, without changing a Logseq-compatible query surface. The projection stays the only
read model, and no entity store or Datalog engine is introduced.

Questions that compare property dates or define the latest value of a repeated property need a
separate typed read with explicit date and repeated-key semantics. They do not become part of
`logseq.DB.q`, and they need their own decision before this library interprets them.

## Amendment (2026-12-16)

ADR-0021 adds a typed journal-date predicate to the page filter. Its decision supersedes the
statements above that the filter does not interpret property values as dates and that date
comparisons need a separate read. The extension-read boundary and naming in this ADR remain
unchanged.

## Amendment (2026-12-18)

ADR-0022 adds typed property-value predicates to the page filter using the simple query's
latest-line and value comparison semantics. The extension-read boundary and naming in this ADR
remain unchanged.
