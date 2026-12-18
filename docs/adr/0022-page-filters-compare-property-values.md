# ADR-0022: Page filters compare property values

Status: Accepted
Date: 2026-12-18

## Context

ADR-0020 and ADR-0021 let `filter_pages` select pages by property presence, absence, and journal-date
bounds. They cannot express equality on a property's value, so a date window cannot also exclude a
class of pages such as `type:: [[AV]]` in one typed call. Callers would have to use the untyped
simple-query grammar or post-filter the bounded page list.

Logseq's simple query already defines what `(page-property key value)` matches: the latest line for
the key wins, a reference value matches any member of its stored reference list, and a scalar value
uses the shared property-value comparison. A second implementation in the page filter could drift
from that answer.

## Decision

- `PageFilter` accepts zero or more `PagePropertyValueFilter` predicates. Each names a page-preamble
  property key, a value, and whether equality is negated. All criteria combine by conjunction.
- A positive predicate matches when the latest line for the property matches the value using the
  simple query's property-value rule. A negated predicate matches when no such line matches,
  including pages that do not state the property.
- The SQL that selects the latest line and compares its value is shared with the simple-query
  `page-property` leaf, so both reads answer the same question with one definition.
- `logseq.Graph.filterPages` exposes these predicates as `propertyFilters` entries containing
  `property`, `value`, and an optional boolean `negated`. The CLI exposes the same criteria as
  `--property-value <key>=<value>` and `--without-property-value <key>=<value>`.
- The extension-read boundary in ADR-0020 and the result, ordering, limit, freshness, and date
  contracts remain unchanged.

## Consequences

`filter-pages` can combine date windows, property presence, and property value conditions in one
bounded call. Callers no longer need to reproduce the simple-query value rule or fetch a superset
and filter it themselves. The simple-query grammar keeps its existing meaning and parity claim.
