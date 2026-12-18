# ADR-0023: Markdown blocks carry durable IDs

Status: Accepted
Date: 2026-12-18

## Context

An address derived from position or content can stop locating the same block after an edit. A
UUID stored with the block in Markdown survives text changes, moves, and index rebuilds.

## Decision

- Every content block carries a durable UUID in its Markdown `id::` property. Writes that create a
  block preserve an existing valid ID or persist a new one in Logseq's block UUID format.
- An explicit, one-time migration fills missing or invalid block IDs. Reconciliation fills IDs on
  externally added blocks and reassigns duplicate IDs, deterministically retaining one owner.
  Both use checked writes; a concurrent edit wins over an identity repair.
- Ephemeral IDs and existing position/content alignment remain available as fallbacks.
- Markdown page entities are out of scope. Logseq 0.10.9 reads leading `id::` or YAML `id:` as
  the pre-block's UUID, not the page's UUID.

This supersedes the durable-ID assignment rules in ADR-0005 and ADR-0009, not their distinction
between durable and ephemeral identity.

## Consequences

Markdown gains one property per identified block. The migration can be committed and reverted
separately in the graph repository, and ordinary reads do not write IDs.
