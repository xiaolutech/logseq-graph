# ADR-0021: Journal-date page properties have a typed filter

Status: Accepted
Date: 2026-12-16

## Context

ADR-0020 introduced page filters as extension reads and left page-property values opaque. In a file
graph, commonly used date properties such as `verified`, `created`, and `updated` are page-ref
values pointing at journal titles, not a separate date property type. Text-only filtering cannot
express questions such as "pages whose latest verified date is more than 60 days old."

The projection already records page-property kinds and referenced page names, and the library
already resolves journal titles and stores each journal's calendar day. A second date parser or a
new property type in Markdown would create another date rule.

## Decision

- A journal-date page-property value is a reference value in the page preamble whose target
  resolves to a journal date through the library's existing journal-title resolution and indexed
  journal days. A text property, a non-reference value, or a reference that resolves to no journal
  date is not a journal-date value. Bare date strings are not parsed as dates.
- `PageFilter` accepts a typed `PagePropertyDateFilter`: one property key, a selection over the
  page's resolved dates (`any`, `earliest`, or `latest`), and one or two explicit `JournalDate`
  bounds whose inclusivity is stated. Date criteria combine with the other filter criteria by
  conjunction; no disjunction or arbitrary expression tree is introduced. The date predicate is
  part of the existing page-filter extension read, not a new Logseq method.
- For a date selection, `latest` is the maximum calendar date among resolved values across
  repeated property lines and references; it is not the last written line. Repeated-property
  behavior for other reads is unchanged.
- A date bound is a `JournalDate`, and the library never reads the clock. The caller computes a
  relative bound such as today minus 60 days. An adapter may accept a relative spelling only by
  resolving it against an explicitly supplied today and passing the resulting day inward.
- A page matches a date predicate only through its resolved journal-date values. A present
  property with no resolved date does not match a date predicate and is not treated as an absent
  property. Reporting unresolved values belongs to a separate validation capability, not to the
  filter result.
- This decision covers page properties only. Block properties, sorting by date, returning the
  selected date with a page summary, and arbitrary query expressions are not part of it. The
  Logseq simple-query grammar and its parity, and the refusal of advanced Datalog, stay unchanged.

## Consequences

Properties that point at journal dates can be filtered without the library knowing domain keys such
as `verified` or periods such as 60 days. The reader keeps the existing date-resolution rule, the
projection remains the only read model, and no entity store or Datalog engine is introduced.

Callers can audit a property that has no journal-date value separately from the filter's matches.
Sorting and presenting resolved dates need their own decisions if callers cannot accept a
page-properties read for that detail.

## Amendment

This ADR amends ADR-0020: the page filter may interpret journal-date property references as
described here, while the extension-read naming, bounded result contract, and Logseq-query
boundary in ADR-0020 remain unchanged.
