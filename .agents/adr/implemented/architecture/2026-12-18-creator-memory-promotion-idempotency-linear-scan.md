# ADR: Creator Memory Promotion Idempotency Uses a Linear Scan

Status: implemented — `nexus_creator_memory::review::check_session_already_promoted` scans every long-term memory for the bearer and reads `source_session_ids`; no index exists.
Date: 2026-12-18
Scope: Creator long-term memory promotion idempotency.

## Problem

Promoting a pending review must not create a second long-term memory for the same session, including after a crash between writing the file and updating the review queue. The idempotency check therefore has to read the authored memory files' `source_session_ids` frontmatter. A dedicated lookup index would duplicate that state and require invalidation on every memory file write, move, or manual edit, while current review volume is small.

## Decision

`check_session_already_promoted` lists the bearer's long-term memory slugs and loads each memory until one's `source_session_ids` contains the session id. The check is O(N) in the number of long-term memory files and is accepted at the current scale; optimize it (for example with a persisted session-to-memory index) when the review count exceeds roughly 1000.

## Alternatives considered

- **Persist a session-to-memory index.** Rejected for now: it introduces a second source of truth that must be maintained alongside file writes and invalidated for manual edits, for no measured benefit at current scale.
- **Cache promoted session ids in memory.** Rejected: the cache would miss sessions promoted before process start and complicates correctness after crashes.
- **Skip the idempotency check.** Rejected: retries after a crash or duplicate queue processing would duplicate long-term memories.

## Consequences

Each promotion scans the creator's memory files, so cost grows linearly with memory count. At roughly 1000 reviews the linear scan should be replaced by an indexed lookup; until then, the file scan is the single source of truth and no extra invalidation path is needed.
