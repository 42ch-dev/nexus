# World KB Runtime Architecture

## Scope

World KB concerns span `nexus-knowledge`, `nexus-moment-context-assembly`, `nexus-orchestration` presets (`kb-extract`), and Layer 1 rules (`embedded-rules/writing-craft.md`). DF-63 is closed by the single runtime layering model in this document (taxonomy per §5.1.1, aligned with `kb-extract` prompts).

## Current state

**Status**: Normative — World KB runtime SSOT: `kb_relationships` store + symmetric read projection (§2), LLM extraction pathway (§5.5), OCC protection (§6). Crate note: `nexus-kb` is merged into `nexus-knowledge`; `KeyBlock` → `KnowledgeEntry` (technical wire name). Full terminology sweep deferred to P3.  
**Document class**: Master  
**Authority**: Implementation SSOT below normative specs. Does not override [entity-scope-model.md](entity-scope-model.md) or [novel-writing/workflow-profile.md](../novel-writing/workflow-profile.md).  
**Iteration**:  ·  (SPOKE alignment)

---

### 1. Problem

World KB concerns span `nexus-knowledge`, `nexus-moment-context-assembly`, `nexus-orchestration` presets (`kb-extract`), and Layer 1 rules (`embedded-rules/writing-craft.md`). DF-63 is closed by the single runtime layering model in this document (taxonomy per §5.1.1, aligned with `kb-extract` prompts).

---

### 2. Crate responsibilities

| Layer | Crate | Responsibility |
| --- | --- | --- |
| **Service-family authority** | `nexus-core` | `CoreService` orchestration and authorization for `worlds`, `world_kb`, `forks`, `world_pack`, `world_rules` (+findings), and `timeline`; shared ownership guard and guarded storage (§2.1), not ownership of the underlying domain aggregates |
| **World KB domain** | `nexus-knowledge` | `crates/nexus-knowledge/src/world_kb/` owns `KnowledgeEntryRecord`, `SourceAnchor`, taxonomy/body validation, `KbStore` traits and query types, and extraction preparation/persistence coordination. |
| **Narrative domain** | `nexus-narrative` | World, fork, timeline/event, and manuscript domain models; local branch persistence remains separate from the world-copy fork model (§6.6 of entity-scope-model) |
| **Read SSOT** | `nexus-moment-context-assembly` | `WorldKbQueryBuilder` — shared filter/taxonomy logic; `assemble_moment` (wide session snapshot) and `build_chapter_kb_block` (narrow prompt slice) |
| **Execution** | `nexus-orchestration` | Presets + capabilities; LLM inner graphs; schedule/job lifecycle — **no** KB domain rules |
| **SQLite persistence** | `nexus-local-db` | `crates/nexus-local-db/src/kb_store.rs` implements `SqliteKbStore`; `crates/nexus-local-db/src/kb_relationships.rs` owns relationship CRUD/OCC. This crate owns SQLite migrations and persistence for `kb_key_blocks`, `kb_relationships`, and `kb_extract_jobs`, not the domain aggregate definitions. |

`nexus-knowledge` is World-KB-only: the User-scoped knowledge tier (`knowledge_entries`) and the reference-sources registry (`reference_sources`) that once shared the crate were retired in V1.231 ([ADR K1](../../../.agents/adr/implemented/architecture/2026-11-10-retire-user-scope-and-references.md)), so World KB is the only knowledge family.

Platform integration reads World KB through `assemble_moment` / moment-context-assembly contracts, not through orchestration presets.

`kb_relationships` is the first-class relationship store under the World KB graph. Source/target entities FK to `kb_key_blocks`; source anchors remain optional JSON projection ids validated by the daemon. `GET graph` reads stored rows and emits derived reverse projections for `symmetric=true` without writing duplicate rows.

#### 2.1 `nexus-core` — single World/KB/narrative service-family authority (Normative)

World/KB/narrative **service orchestration and authorization** live behind `CoreService` in `nexus-core`; this is not a transfer of data/domain ownership from `nexus-knowledge` or `nexus-narrative`. Each family lives in its own module under `crates/nexus-core/src/`: `worlds` (World lifecycle list/get/create/delete), `world_kb` (graph / patch-entity / candidates / promote / relationship), `forks` (local timeline forks over immutable parent history), `world_pack` (pack import/export), `world_rules` (structured rules plus the advisory world-findings read) and `timeline` (timeline overview + per-World keyset event pages). Family reads and writes reuse the shared persistence implementations in `nexus-local-db` (`SqliteNarrativeGateway`, `narrative_write`, `SqliteKbStore`, `kb_relationships`) and the spoke operations; the `KbStore` trait and `KnowledgeEntryRecord` aggregate remain in `nexus_knowledge::world_kb`.

**One ownership guard.** `world_kb::guards::check_world_owner` is the single ownership SQL: `SELECT owner_creator_id FROM narrative_worlds WHERE world_id = ?`. It reports a typed denial — `Missing` (no row), `Foreign` (the row names another creator), `Unowned` (`owner_creator_id` is NULL) — and every family (kb, pack, fork, rules, findings, timeline) calls this one guard; the daemon runs no ownership SQL of its own.

**Denial → retained envelopes.** The guard surfaces the neutral `CoreError::WorldOwnerDenied { world_id, reason }`; the service adapter maps it to `Forbidden { resource: "world {id}", reason }` and HTTP 403. Each transport family keeps its retained envelope verbatim: World-KB-family routes render `world {id}` 404 plus the cross-author/unowned 403 reasons; timeline routes render `world {id} not found` 404 plus `you do not own this world` 403.

**Service HTTP handlers are thin translations.** The narrative/worlds, world_kb, fork, world_rules, world_findings, world_kb_pack, timeline and timeline_events handlers only resolve the active creator + stored principal, call the matching `CoreService` method and map the neutral error onto the retained status/body envelopes. World-KB canonical mutations keep the ownership check, expected-version CAS (`kb_key_blocks.revision` / `kb_extract_jobs.version`) and the durable `core_changes` outbox inside one private transaction in core; no handler keeps business SQL or a second mutation path.

**Pack bridge.** The local CLI pack composition is the direct-core caller `apps/nexus42/src/commands/creator/world/kb/pack.rs` → `CoreService::import_world_pack` / `export_world_pack` (`crates/nexus-core/src/world_pack.rs`). The CLI translates its arguments into the core request and projects the core report back into the summary shape; conflict detection, remapping, provenance and persistence live in the core pack surface. The doc-hidden `CoreService::import_legacy_world_pack` remains transitional with a single deletion owner — it admits the caller against stored state (registered creator, world ownership, non-query-only pool with a live registered writer) before importing, and no new callers may attach.

#### 2.2 Single durable writer (Normative)

**SQL ownership.** Every `kb_key_blocks` write statement lives in `nexus-local-db`: `SqliteKbStore` (`crates/nexus-local-db/src/kb_store.rs:365`) plus its insert / CAS transaction primitives (e.g. `cas_update_key_block_fields`, `crates/nexus-local-db/src/kb_store.rs:2811`). No CLI group, daemon handler, preset or demo path keeps its own insert/update (test fixtures and `#[cfg(test)]` modules excepted); the table's remaining statements in `nexus-core` are read-only projections.

**Public write surface.** The durable `KnowledgeEntry` create/update/delete surface — HTTP `/kb/`, `creator world kb`, extract-apply after the author gate — commits through the Spoke `KnowledgeEntryPort` — implemented by `NexusAdapter` in `crates/nexus-spoke-adapter/src/adapter/knowledge_entry_port.rs:170` — onto the `KbStore` trait (`crates/nexus-knowledge/src/world_kb/store.rs:107`) and its `SqliteKbStore` implementation, and that stack applies the single conversion mapper.

**Named core-internal exception.** Candidate promotion merge (`world_kb::promote_merge`, `crates/nexus-core/src/world_kb.rs:2148-2169`) folds a candidate summary into an existing `confirmed` / `manual` target inside one core-owned transaction, applying the entry-content update through the `nexus_local_db::kb_store::cas_update_key_block_fields` transaction primitive in the same transaction that CAS-rejects the candidate `kb_extract_jobs` row. It is a documented exception to port entry, not a sibling port and not a bypass of SQL ownership: the statement stays in `nexus-local-db` under `revision` CAS, and the joined job write is why the transaction is core-owned. It writes the merged `body_json` without passing through the conversion mapper, so this path bypasses port entry: the conversion mapper is not applied.

Relationship rows (`kb_relationships`) and extract-job apply (`kb_extract_jobs`) keep their documented sibling ports and their own non-apply stubs; they are not folded into `KnowledgeEntryPort` or `KbStore`. Simulate, dry-run and extract-preview persist nothing. `StubKnowledgeEntryPort` exists for that purpose and records intended mutations, but no production path binds it: what enforces the rule is a caller-side `dry_run` guard that records the intent and continues, so a preview surface that copies the stub without that guard protects nothing. Local persistence stays an adapter: Spoke `KnowledgeEntry` is the content SSOT, not the SQLite row — a round-trip disagreement means the conversion seam is buggy, never that the row outranks the protocol. HTTP `/kb/`, `creator world kb` and extract-apply after the author gate are adapters over the same stack; no parallel `KnowledgePort` trait, second knowledge document or `kb/index.json` staging face exists. Rationale and the rejected alternatives: [2026-11-10-knowledge-ir.md](../../../.agents/adr/implemented/architecture/2026-11-10-knowledge-ir.md).

---

### 3. Two loops (do not conflate)

#### 3.1 Quality loop

```text
reflection-loop → findings → novel-brainstorm / novel-review-master
```

- `novel-review-master`: human decisions on findings; may read World KB context; does **not** own ingest.
- Layer 1/2 **rules** via `read_rules_layers()` — prose craft, not fictional facts.

#### 3.2 Knowledge loop

```text
persist → kb-extract (schedule) → World KB KnowledgeEntries + SourceAnchors
```

- Optional: `novel-review-master` **child schedule** waits for `kb-extract` when `preset.input.refresh_kb` (World-bound) so review sees freshly promoted KB.

---

### 4. Layer 1 rules (separate from World KB)

| Layer | Shipped default | User override |
| --- | --- | --- |
| Layer 1 craft rules | `crates/nexus-orchestration/embedded-rules/writing-craft.md` | `~/.nexus42/rules/writing-craft.md` |
| Layer 2 per-work rules | `Works/<work_ref>/AGENTS.md` (legacy `Rules/novel-rules.md` read-only fallback) | user-editable |

**Not** in `embedded-presets/` (presets are state machines with `preset.yaml` only).

---

### 5. Generic ingest job model

`kb_extract_jobs` remains for async ingest, retry, and `creator world kb extract-status`. Jobs are **artifact-locator** based (multi creative-type ready):

```text
job {
  work_id,
  world_id,
  source_kind:   work_chapter | work_section | work_artifact | reference_doc
  source_locator: { relative_path } | { artifact_id } | { reference_id }
  profile_hint:  novel | screenplay | essay | generic   // selects extract prompt template
}
```

Shipped scope: `source_kind=work_chapter`, `profile_hint=novel` only; schema and CLI accept other kinds as reserved.

Domain path (extend existing stack — grill-me #13):

```text
kb-extract preset (LLM inner_graph)
  → capability kb.extract_work (extended input)
  → nexus-knowledge validation + KnowledgeEntry upsert + SourceAnchor
```

Work-entry-only job semantics are retired; wire `BlockType` stays from contracts (grill-me #10).

#### 5.5 LLM extraction pathway (Normative)

The extraction pathway replaces the capitalized-noun heuristic
(`block_type_guess='character'` for every capitalized noun phrase) with an
LLM-driven pathway. The `nexus.llm.extract` capability
([llm-extract.md](../orchestration/llm-extract.md)) is a sibling to `judge.llm`: both
use the injected `PromptExecutor` and daemon Host plane, while
`nexus.llm.extract` emits `Vec<KbCandidate>` carrying LLM-judged `block_type`,
`canonical_name`, `confidence`, and a verbatim `source_quote`.

```text
novel-review-master (terminal) → supervisor hook
  → quality_loop::extract_kb_candidates_for_review(pool, sched, ws, registry)
     ├─ PromptExecutor available → LlmExtractTask → nexus.llm.extract
     │     → run-scoped Host prompt → Vec<KbCandidate>
     └─ typed unavailable → heuristic fallback (V1.50 behavior)
  → insert_pending_with_llm / insert_pending → kb_extract_jobs (pending)
  → creator world kb adopt <id> (surfaces confidence + source_quote)
```

The hook is keyed on `preset_id == NOVEL_REVIEW_MASTER_PRESET_ID` (unchanged); the supervisor threads its `CapabilityRegistry` (optional
field) into the hook. The `proposed_payload` JSON gains
`block_type`/`canonical_name`/`confidence`/`source_quote` keys; two dedicated
columns (`llm_confidence REAL`, `llm_source_quote TEXT`) make confidence
queryable/sortable. Heuristic rows keep the fallback shape (columns `NULL`,
`tags: ["novel","heuristic-extracted"]`). Cross-chapter reconciliation builds on this pathway; finalize-time missing-KB detection reuses the extractor read-only for its advisory log.

#### 5.5.7 Relationship candidate extraction (Normative)

The extraction pathway also **proposes relationships** from
chapter prose. `nexus.llm.extract` may now return `{ candidates, relationships? }`
(see [llm-extract.md](../orchestration/llm-extract.md) §1.2). The review-time hook
(`quality_loop::extract_kb_candidates_for_review`) parses the optional
`relationships` array and persists suggestions into `kb_relationships` after
endpoint resolution:

```text
nexus.llm.extract → { candidates, relationships? }
  ├─ candidates → persist_candidates → kb_extract_jobs (pending)
  └─ relationships → persist_relationship_candidates
       ├─ resolve_entity_by_canonical_name (source + target)
       │     skip + log when an endpoint is missing/ambiguous
       └─ upsert_extraction_relationship → kb_relationships
             (needs_review=1, source='extraction', idempotent dedup key)
```

`LlmExtractTask` remains a pure parser/invoker (it does not persist). Entity
candidates continue through `quality_loop::persist_candidates` /
`kb_extract_jobs`. The separate extraction finalization seam in
`crates/nexus-knowledge/src/world_kb/extract_finalize.rs` exposes
`prepare_extract` + `persist_prepared_extract`: preparation validates the
canonical name, body and trusted job-policy governance, allocates the entry ID
once, and attaches the source anchor and governance pair; persistence inserts
that exact prepared `KnowledgeEntryRecord` through `KbStore` without allocating
another ID or rebuilding defaults. The caller retains job-lifecycle ownership;
this seam is separate from the relationship-suggestion path. Relationship persistence runs
**after** endpoint resolution and writes idempotent suggestions only when both
endpoints already exist as non-deleted KnowledgeEntries (entity-scope-model §5.6.7).
The `needs_review` gate + GET graph default-filter + confidence-weighting UX
complete the γ surface; see entity-scope-model §5.6.7 + llm-extract.md §5.2.

#### 5.5.1 Cross-chapter reconciliation (Normative)

The work-scoped rescan extends the chapter-scoped
`creator world kb rescan <work_ref>/<chapter>` with a work-scoped mode
`creator world kb rescan --work <work_ref>`. The work-scoped mode reconciles
extraction candidates **across all chapters** of a Work so a recurring
entity (e.g. a character appearing in chapters 3, 5, 7) collapses to a
single `pending` candidate row carrying cross-chapter provenance, rather
than N independent pending rows the author must adopt one-by-one.

```text
creator world kb rescan --work <work_ref>
  → resolve_work(work_ref) → world_id
  → require_world_owner(world_id, creator)         (§5.5.3 author gate)
  → work_chapters::list_chapters(work_id)          (ordered by volume, chapter)
  → for each chapter with a body_path:
       read chapter prose → extract_candidates_from_text (heuristic)
  → aggregate_candidates_by_canonical_name(...)    (group by lowercased name)
       → one AggregatedCandidate per canonical_name
         carrying source_chapters: [3,5,7] provenance
  → [non-dry only] acquire Works/<work_ref>/.lock  (advisory lock)
  → upsert_pending_candidate ONCE per aggregate   (DB uniqueness collapses
       (creator, canonical_name, world) → 1 row; source_chapter_id = lowest;
       proposed_payload carries source_chapters array)
  → diff_and_apply refreshes confirmed KnowledgeEntry bodies (§5.5 unchanged)
```

**Reconciliation rules (entity-scope-model §5.5.2 invariant preserved):**

- The `kb_extract_jobs` DB uniqueness `(creator_id, work_entry_id =
  canonical_name_guess, world_id) WHERE status NOT IN ('failed')` (P1
  migration) is what collapses N same-name per-chapter candidates into 1 row.
  The work-scoped upsert calls `upsert_pending_candidate` **once per
  aggregate** (not once per chapter), so the merged row's `source_chapter_id`
  is the lowest referencing chapter and its `proposed_payload` carries a
  `source_chapters` array (e.g. `[3,5,7]`) recording every chapter that
  referenced the entity.
- A `confirmed` row is terminal (§5.5.2): the rescan never mutates a promoted
  `KnowledgeEntry`'s origin candidate; it only refreshes the confirmed `KnowledgeEntry`
  **body** via `diff_and_apply` (same as the chapter-scoped path).
- A `pending` row whose canonical_name matches an aggregate is `Updated`
  (payload + `source_chapter_id` refreshed); a brand-new aggregate is
  `Inserted`; a previously-pending candidate whose name vanished from **all**
  chapters is removed (stale cleanup across the whole work, not just one
  chapter).

**`--dry-run` cross-chapter reuse summary.** Before any DB write, the dry
path groups aggregates and reports, per canonical_name, the chapter list and
whether an active `KnowledgeEntry` already exists for that name (advisory "no new
candidate needed" when the entity is already confirmed). Example line:
`Entity 'Aelin' referenced in chapters 3, 5, 7; existing KB row found → no
new candidate`. The dry path acquires **no** advisory lock (it is read-only).

**Extraction pathway used.** Work-scoped rescan uses the **heuristic**
(`extract_candidates_from_text`), identical to the chapter-scoped path,
so the two modes produce consistent candidates for the same prose. The
`canonical_name` field is the grouping key.
Wiring the rescan to the `nexus.llm.extract` LLM pathway (so aggregates carry
LLM-judged `block_type` + `confidence` + verbatim `source_quote`) is
**out of scope** for the rescan (the LLM pathway is a review-time/finalize-time
concern; rescan is a sync tool). The aggregation is pathway-agnostic:
`aggregate_candidates_by_canonical_name` operates on `KbCandidate` regardless
of origin, so the extractor can be swapped without touching the
reconciliation logic.

**Advisory lock integration.** Because the work-scoped rescan
mutates `kb_extract_jobs` rows that may also be touched by the daemon cron or
`creator run`, it acquires `Works/<work_ref>/.lock` (file `flock` + heartbeat)
**before** the cross-chapter upsert, on the non-dry path only. On contention
it returns `E_LOCK` (exit 75, `EX_TEMPFAIL`); on I/O failure it returns
`E_LOCK_IO` (exit 78, `EX_CONFIG`) — the dual exit-code contract.
This is the same lock `creator world kb adopt`, `creator works cron set`, and
`creator run` acquire on the same Work; the lock path comes from the rescan's
individual Work and the acquisition is a no-op on non-Unix platforms. Lock
ordering is file-lock-before-DB, never reversed.

**CAS guards by path.** The adopt path (§6.1) is the version-CAS path: it reads
the `kb_extract_jobs.version` preimage and calls `mark_confirmed_in_tx_with_cas`,
refusing on a version change. The work-scoped rescan does not use version CAS.
`upsert_pending_candidate` looks up the candidate by Creator, World and canonical
name (not by Work); it returns unchanged for a confirmed row, or when payload,
source chapter and block type all match, and otherwise updates that pending row by
job id. The `Works/<work_ref>/.lock` file lock coordinates callers that resolve
the same Work directory on Unix — `creator world kb rescan`, the daemon cron,
`creator run`, and CLI adopt — and is a no-op on non-Unix platforms. A rescan in a
different Work of the same World can therefore update the same pending candidate
under a different lock. Nothing on this path supplies a payload preimage or a
row-version guard; the shared invariant is a requirement, not enforced by this
lock: a confirmed row is terminal and no writer should overwrite a fresher
`proposed_payload` / `promotion_status`.

---

### 6. Read path

#### 6.1 OCC protection

`kb_extract_jobs.version` (migration `202606190001`) closes the
TOCTOU window between promotion-row reads and `mark_confirmed` writes in the
`creator world kb adopt` path. The adopt flow must:

1. Read the promotion row — capture `version = V`.
2. Validate and create the `KnowledgeEntry`.
3. Call `mark_confirmed_in_tx_with_cas(tx, job_id, V)` — the UPDATE includes
   `AND version = V`.
4. On `VersionMismatch` (rows_affected == 0, version changed), surface
   `E_VERSION` (exit 76) to the CLI and advise retry.

Cross-chapter rescan writes `kb_extract_jobs` through the non-versioned
`upsert_pending_candidate` helper under the per-Work advisory lock (no-op off
Unix). Its equality check (payload + source chapter + block type) avoids a rewrite
only for an identical pending row; the lookup is Creator/World/canonical-name
scoped, so a different Work can update the same pending candidate, and there is no
payload-preimage or row-version CAS on this path. Finalize-time missing-KB
detection does **not** write `kb_extract_jobs`: it writes only the advisory log
under `Logs/kb/missing/` (`quality_loop.rs`), so missing candidates never become
pending jobs.

```text
┌────────────────────────────────────────────────┐
│ creator world kb adopt <extract_job_id>        │
├────────────────────────────────────────────────┤
│ 1. load_pending_candidate() → version = 0     │
│ 2. validate → KnowledgeEntry                   │
│ 3. BEGIN TRANSACTION                           │
│ 4. insert KnowledgeEntry                       │
│ 5. mark_confirmed_in_tx_with_cas(version=0)    │
│    ┌─ UPDATE ... SET version=version+1         │
│    │  WHERE job_id=? AND status='pending'      │
│    │  AND version=0                            │
│    └─ rows_affected==1 → COMMIT               │
│       rows_affected==0 → check cause:          │
│         - status≠pending → rollback (already   │
│           confirmed/rejected by another writer)│
│         - version≠0 → E_VERSION exit 76        │
│           (stale preimage; retry)              │
└────────────────────────────────────────────────┘
```

The CAS is applied **inside** the file-lock scope (concurrency.md §2.4): file lock
→ DB transaction → CAS. No deadlock risk.

#### 6.2 Query path

```text
novel-writing outline/draft
  → refactor of fetch_world_kb → format_chapter_kb_block (moment-context-assembly)
  → KbStore::query (nexus-knowledge)
  → compact YAML block in preset template vars

platform context assemble-moment
  → assemble_moment → fetch_world_kb (existing)
  → wider scope / token budget than chapter block
```

Do **not** implement a second query implementation inside `nexus-orchestration`.

---

### 8. Explicit non-goals

- Merging `novel-review-master` and `kb-extract` into one preset.
- World KB logic in `embedded-rules/` or preset-only prompt strings.
- Backward compatibility with work-entry-only job rows (may wipe in pre-release).
- Renaming `kb.extract_work` or adding parallel `BlockType` enum.

## Invariants

The normative constraints for this surface are stated in §Current state; a change must not break them.

## Where it lives

- `crates/nexus-knowledge/src/world_kb/`
- `crates/nexus-local-db/src/kb_store.rs`
- `crates/nexus-local-db/src/kb_relationships.rs`
- `crates/nexus-core/src/`
- `apps/nexus42/src/commands/creator/world/kb/pack.rs`
- `crates/nexus-core/src/world_pack.rs`
- `crates/nexus-orchestration/embedded-rules/writing-craft.md`
- `crates/nexus-knowledge/src/world_kb/extract_finalize.rs`

## Change obligations

Any change that alters the behavior, paths, contracts, or commands described in §Current state updates this page in the same PR.
