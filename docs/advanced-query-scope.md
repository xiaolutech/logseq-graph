# Advanced queries: is a read-only subset worth building?

Status: RFC only. No change to the parser, runtime, or
[ADR-0013](adr/0013-simple-queries-are-executed-by-the-index.md).

## What compatibility would mean

Today the simple DSL selects a set of pages or blocks from the SQLite projection. It rejects
advanced query vectors and maps as `Unsupported`, not as empty matches. Full DataScript support
would add a second query model: entity attributes and relationships, variable bindings, joins,
rules, and pull/result shapes. The file graph's entities and the projection's rows are not
interchangeable; SQLite row IDs are not public entity IDs.

The upstream surfaces are also distinct. The [custom-query frontend][frontend] sends Datalog
maps and page context to a worker, rejecting actual function values in those maps; a simple
query takes the DSL path. The [query UI][ui] handles presentation, including configured
transforms and evaluating views. The [SDK][sdk] separately exposes
`DB.datascriptQuery(query, ...inputs)`; its [implementation][sdk-impl] even has a host-scope
path for function inputs. Copying the full behavior is a product and execution-policy choice,
not another DSL operator.

## Public workflows and options

These are examples from the public [Logseq documentation graph][examples], not evidence that
users of this engine need a new query surface.

| Public workflow | Keep explicit refusal | Extend the simple DSL | Bounded declarative read |
| --- | --- | --- | --- |
| #4 TODO tasks; #3 recent journal blocks referring to `datalog` | Refuse the advanced text; users can already express the intent with `(task TODO)` and `(and (between -7d today) [[datalog]])`. The latter also matches inherited references and the target page's own blocks; it is not an exact rewrite. | No new operator for TODO; add a direct-reference predicate only if the exact edge matters. | Can express the same filters, but the extra surface buys little for these workflows. |
| #6 names of pages tagged `programming`, rendered as links | `(page-tags programming)` gives page records for projected page-property tags; the client can select names and render links. No promise of upstream tag-entity parity. | No grammar change needed for that data and presentation split. | A scalar projection can return names directly; it does not implement the view. |
| #8 TODOs directly referencing the current page; #18 children of the current query block | Refuse the advanced forms. A simple page reference is broader than #8 and does not represent the parent edge in #18. | A named direct-reference predicate or direct-children read, given explicit page or block arguments, solves each narrow case. | One composable edge can answer either with typed inputs and explicit output fields. This pays off only if clients actually need to combine such edges with filters or vary the returned fields. |
| #19 count all blocks on the current page | Refuse; counting a limited page of results would give the wrong answer. | A dedicated count read could answer this if requested. | Outside the proposed first subset; arbitrary aggregates are not needed to ship a count. |

## Candidate scope, only if demand is shown

Use a separate, versioned, typed request over the existing projection, **not** a compatible
Datalog or EDN parser. Select one page or block row kind, filter by explicit typed parameters
and allowlisted projected facts (e.g. page name, task marker, journal day), and optionally follow
one named edge: an explicit projected block-to-page reference or a direct block-to-parent
relation. Require an indexed anchor, such as an exact page key or parent selector. A reference
does not imply descendant, page-property, or target-page membership. Return distinct matching
entities with selected allowlisted fields, retaining the page identity or block selector.
For #8, a client would request blocks with marker `TODO` and an explicit reference to a supplied
page key. For #18, it would supply a parent selector rather than use Logseq's ambient
`:current-block`. Any reference day is also explicit. Compile only allowlisted operations to
parameterized reads of SQLite, without adding an entity store.

**Reject, never approximate.** The current entry point still refuses
`[:find (pull ?b [*]) :where [?b :block/marker "TODO"]]` and
`{:query [:find ?p :where [?p :block/name "programming"]]}`. The candidate entry point would also
refuse raw Datalog/SQL, wildcard or recursive pull, user rules (including `:rules` and `%`),
arbitrary joins, aggregates, ambient inputs such as `:current-page`, and unknown fields.
**No `:view`, `:result-transform`, or executable functions**: reject inline forms, configured
keywords, and function inputs; do not strip them and run the rest. For example,
`{:view (fn [rows] rows)}`, `{:result-transform :sort-tasks}`, and a predicate
`[(clojure.string/starts-with? ?text "https://")]` are all outside the contract.

**Proposed launch limits, not current behavior or measured values.** Start with 8 KiB per
request, 8 predicates, 1 relationship hop, and a required limit of 1–200 rows. Cap encoded output
at 256 KiB per response and admit at most one active subset query per graph, without an
unbounded queue. Cap execution independently of rows returned (initial budgets: 100,000 SQLite
VM instructions and a 200 ms wall-clock deadline covering the snapshot read, including lock
waits). Reject over-limit inputs before freshness work; on execution or output-budget exhaustion
return an explicit resource-limit error, never a partial success. Verify cancellation and memory
cost of the allowlisted plans on the public corpus before committing to these numbers.

**Order and snapshots.** Sort pages by canonical name key and blocks by page name key then
preorder, independent of selected fields or SQLite row IDs. Deduplicate by entity before sorting;
apply the row limit after ordering, with an explicit truncated flag. A successful read uses
the existing freshness policy before opening a SQLite read snapshot. Resolve selectors and read
all facts and the reported projection revision inside that same snapshot. Freshness can refresh
the index, but evaluation never rereads source files. There is no cross-request snapshot guarantee.
Ephemeral selectors remain projection-scoped; stable ordering does not make them durable.

## Recommendation and decision for Alex

**Recommendation:** Keep explicit `Unsupported`. Public examples show what people do in
Logseq, but not unmet demand for a new query surface here. If one concrete workflow emerges,
prefer the smallest simple-DSL extension or dedicated read that answers it. Reopen the subset
only with a named workflow that needs composable relationship filters or field projection and
cannot be served by one narrow addition.

**Decision for Alex:** Keep the ADR-0013 boundary now, or identify that unmet workflow and
approve a separate design for a bounded API, with no promise of DataScript/SDK compatibility.

[examples]: https://github.com/logseq/docs/blob/db1d242dfb09b56013bfd8c16d55fba0788c48de/pages/Advanced%20Queries.md#query-examples
[frontend]: https://github.com/logseq/logseq/blob/948163bf2c105e76c128c84988cf2106b716a26a/src/main/frontend/db/query_custom.cljs
[ui]: https://github.com/logseq/logseq/blob/948163bf2c105e76c128c84988cf2106b716a26a/src/main/frontend/components/query.cljs
[sdk]: https://github.com/logseq/logseq/blob/948163bf2c105e76c128c84988cf2106b716a26a/libs/src/LSPlugin.ts#L864-L874
[sdk-impl]: https://github.com/logseq/logseq/blob/948163bf2c105e76c128c84988cf2106b716a26a/libs/src/LSPlugin.user.ts#L690-L705
