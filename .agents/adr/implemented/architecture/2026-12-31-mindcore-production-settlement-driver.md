# ADR: MindCore Production Settlement Driver

Status: implemented
Date: 2026-12-31
Scope: Production per-leg short-transaction `WorkflowBinding` driver, controlled `cognition_append`, scoped `kb_key_blocks` recall and `MindFrame.fact_knowledge`, and `nexus-embedding` readiness/eviction wiring in `nexus-core` and `nexus-local-db`.

## Context

The initial embedded MindCore workflow adoption (`2026-11-21-adopt-mindcore-settlement-layer.md`) landed `NexusWorkflowBinding` behind `cfg(any(test, feature = "test-hooks"))`. That binding drove `SpiMindWorkflows` over one caller-lent `BEGIN IMMEDIATE` transaction, which introduced two limits for production callers:

1. Holding a single `BEGIN IMMEDIATE` transaction across provider legs (`Embedder`, `Reasoner`, `PolicyHook`) held SQLite's write lock across external I/O.
2. Revalidating `page_fact` inside that same fixed transaction snapshot could not observe concurrent commits from other writers.

In addition, recall left the Knowledge slot as `KnowledgePin::default()`, `commit_cognition` did not enforce deterministic Write Lint and live `basis.evidence` readability checks against `kb_key_blocks` / `memory_records`, and there was no production `CoreService` API for assembling `MindFrame.fact_knowledge` or evicting stale vector partitions.

## Decision

1. **Per-leg short-transaction settlement driver (`PerLegWorkflowBinding` / `NexusSettlementDriver`).**
   `crates/nexus-core/src/memory_settlement.rs` wraps the pool-free `NexusWorkflowBinding` over the existing guarded workspace pool and pinned `EffectPublisher`. Every read and snapshot leg (`recall_snapshot`, `recall_vectors`, `absorb_snapshot`, `recorded_update`, `settled_record`, `deliberate_snapshot`, and zero-fill `settle_recall`) opens a short deferred read transaction and drops/rolls it back before returning. Write legs (`capture`, `record_absorb_pending`, `fill_record_vectors`, fill-bearing `settle_recall`, `review_candidate`, `update_candidate`, `commit_cognition`) refuse on `CoreAccess::ReadOnly` and execute inside short `BEGIN IMMEDIATE` transactions committed immediately.
   - Zero SQLite transactions are held across `Embedder`, `Reasoner`, `PolicyHook`, or `EffectPublisher::publish` I/O.
   - Every `PerLegWorkflowBinding` leg re-verifies `CoreService` openness and active creator/workspace selection before starting its transaction and re-drives pending `MindcoreMemoryPort` journal recovery when needed; any post-`tx1` publication or settlement failure immediately schedules recovery so subsequent operations on the same open `CoreService` settle unsettled intents instead of withholding reads until reopen.
   - Absorb review/update commits staging `tx1`, drains staged intents under a short serialization guard released before `tx1.commit()`, verifies `memory_journal_is_pending_in_tx` on a deferred read transaction (dropped before publication), publishes via `EffectPublisher`, and settles on a separate short `tx2`.
   - `CoreService::workflow_binding`, `NexusWorkflowBinding`, and `StagedIntent` are lifted out of `test-hooks`; production callers use `CoreService::settlement_driver` / `CoreService::settlement_driver_with_scope`.
   - `crates/nexus-core/src/memory_workflows.rs` remains strictly pool-free, `sqlx::query*`-free, and commit/rollback-free.

2. **Controlled production `cognition_append`.**
   `CoreService::cognition_append` executes `NexusWorkflowBinding::append_cognition_checked` inside a single short `BEGIN IMMEDIATE` transaction, enforcing:
   - zero-LLM `write_lint::lint_cognition_record` (returning `WRITE_LINT_FAILED` without echoing raw input or secrets);
   - live readability of every `write_lint::cited_evidence` entry under caller grants (`memory_record` must decode to `RetainedRecord::LiveRecord`) and the caller's `KnowledgeReadScope` (`knowledge_entry` / `document` via `get_scoped_knowledge_entry_in_tx`, fail-closed when no scope is provided);
   - live `recall` and `knowledge_write` space grants and unsettled-journal withholding;
   - atomic single-transaction `kb_key_blocks` revision CAS (`cas_update_key_block_fields`) + `cognition_records` / `cognition_carrier_heads` append.
   `PerLegWorkflowBinding::commit_cognition` routes through `append_cognition_checked` using the binding's optional `KnowledgeReadScope`, enforcing Write Lint and live `basis.evidence` readability (fail-closed for knowledge entries when no scope is bound); `NexusWorkflowBinding::commit_cognition` also runs `write_lint::lint_cognition_record` before mutating state.

3. **Scoped `kb_key_blocks` recall and `MindFrame.fact_knowledge`.**
   All new SQL lives in `crates/nexus-local-db/src/memory_workflows_store.rs` using runtime `sqlx::query*` functions reusing `kb_store::{KeyBlockRow, selection_container_conjunct, selection_visibility_conjunct}` (fail-closed on empty containers, zero existence oracle on hidden/foreign/deleted rows).
   - When `KnowledgeReadScope` is bound, `recall_snapshot` returns a 32-lowercase-hex `KnowledgePin.snapshot_digest` computed over `(space_id, scope_fingerprint, admitted_entries, caller_grant_revisions)` and refuses supplied cursors with `CursorInvalid`; `settle_recall` re-checks both `page_fact` and the scoped knowledge snapshot digest before writing any vector or returning any entry.
   - Packable entries (excluding any bound carrier entry and spec entries) are converted through `knowledge_record_to_spoke` and ranked deterministically with MindCore `0.6.2`'s CJK+ASCII tokenizer and BM25 formula (`k1 = 1.2`, `b = 0.75`, tie-break `entry_id ASC`).
   - `CoreService::assemble_mind_frame` runs over one short deferred read transaction, computes `Watermark.knowledge_rev` across all admitted entries (including bound carrier/spec entries), packs `m2`, `fact_knowledge`, and bound-carrier `cognition` records within `budget.saturating_sub(min_reserve)` (recording only admitted overflowed ids in `completeness_flags.truncated`), and reports honest `RetrievalReadiness` bridged from `nexus-embedding` (OSS `NoEmbeddings` yields `vector: ChannelReadiness::Unavailable`).
   - `CoreService::evict_embedding_identity` and `CoreService::evict_record_vectors` expose production vector-cache eviction enforcing live `review` space grants over short `BEGIN IMMEDIATE` transactions.

## Alternatives considered

1. **Keep the single lent `BEGIN IMMEDIATE` transaction for production callers.** Rejected. It blocks concurrent writers during provider I/O and prevents `page_fact` / knowledge-pin revalidation from detecting concurrent commits.
2. **Introduce a separate MindCore-owned SQLite pool (`MindStore::open` / `MemoryWorkflowBinding::new`).** Rejected. Violates the no-third-pool invariant and bypasses Nexus writer-protocol guards and `kb_key_blocks` ownership.
3. **Add OSS embedding execution to populate `MindFrame` vector readiness.** Rejected. Violates the OSS posture locked in `docs/specs/runtime/embedding-readiness.md`.

## Consequences

- Zero third `state.db` pool: `PerLegWorkflowBinding` clones the existing guarded workspace pool handle.
- Zero `knowledge_entries` table: `kb_key_blocks` remains the sole knowledge store via `nexus-local-db` and `nexus-spoke-adapter`.
- Zero OSS embedding execution: `NoEmbeddings` remains the sole in-repo `EmbeddingProvider` implementation; `MindFrame.completeness_flags.retrieval_readiness.vector` is always `Unavailable` in OSS.
- Single `mindcore-*` dependency edge remains confined to `crates/nexus-creator-memory/Cargo.toml`.
- Cursor continuation over scoped `kb_key_blocks` recall is explicitly refused (`CursorInvalid`) rather than silently restarting.
