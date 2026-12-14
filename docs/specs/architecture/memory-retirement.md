# Memory Retirement — Surface Inventory and Placeholder Contract

## Scope

The memory surfaces Nexus owns today — the provider and conformance crates, `nexus-creator-memory`, the `nexus-core` memory module, the memory schemas, the `/v1/daemon` memory routes, the memory database tables, the web memory surface and the `creator memory` CLI family — what each one answers to, and the contract that keeps the product answering while those surfaces retire behind a MindCore-backed port. This page states the present inventory and the placeholder answer for the interval in which a surface no longer owns semantics but still has to respond. It does not describe MindCore's internal model, World KB semantics, or the Creator memory product vocabulary (see [Creator Memory SOUL Lifecycle](../creator/creator-memory-soul-lifecycle.md) and [Spoke Memory Provider Binding](spoke-memory-provider-binding.md)).

## Current state

> **Status:** Active inventory and placeholder contract. All six surface kinds are inventoried below with a reproducible count; no runtime file has changed and no surface has been deleted.
> **Document class:** Master
> **Scope:** The Nexus-owned memory surface, its consumer counts, the five retirement stages and the placeholder answer that replaces memory semantics.
> **Related:** [Spoke Memory Provider Binding](spoke-memory-provider-binding.md), [Spoke Memory Conformance Staging](spoke-memory-conformance-staging.md), [Rust Core Service Boundary](rust-core-service-boundary.md), [Daemon API Consumers](../contracts/daemon-api-consumers.md), [Local DB Schema](../runtime/local-db-schema.md), [Embedding Readiness](../runtime/embedding-readiness.md).

Nexus owns memory semantics at three layers that move in one direction. `crates/nexus-memory-provider` and `crates/nexus-memory-conformance` implement and cross-check a durable SPOKE provider and have no product consumer: the only manifests naming them are `nexus-core` (production edge) and test targets. `crates/nexus-creator-memory` is the product-facing pipeline with six product dependents. `crates/nexus-core/src/memory.rs` holds the provider selection and the adapter that turns provider records into memory fragments, and `crates/nexus-core/src/memory_binding.rs` pins one binding per service open. No `mindcore` crate appears in any `Cargo.toml` in this tree, so the port this page paves does not exist yet; the direction it serves is recorded in `.agents/adr/proposed/architecture/2026-12-14-memory-retirement-before-mindcore.md`.

The six kinds and their totals: six crates or modules, 39 schema files (38 under `schemas/daemon-api/`, one domain schema), 17 route rows, 20 live tables, one route plus seven hooks in the web surface, and 27 CLI subcommands across three enum blocks. Each total comes from the command printed beside it in `## Surface inventory`; a number the command does not print is stale.

## Invariants

- **One direction of dependency.** Product crates depend on `nexus-creator-memory`; `nexus-core` selects a provider; nothing in the product names a MindCore type. A retirement stage moves provider-ward first and product-ward last, and no stage reverses that order.
- **The HTTP layer is the only placeholder seam.** `MEMORY_ROUTES` in `apps/nexus-service/src/memory.ts` answers for every memory read, and the web surface renders what the service answers. A UI-only empty state is not a placeholder: it cannot be told apart from a healthy pipeline with no rows.
- **DDL stays Nexus-owned.** `crates/nexus-local-db/migrations/` remains the only writer of `state.db` DDL and stays append-only with its writer-registration guards; no stage hands migration authority to another repository.
- **The MindCore repository is out of bounds.** No stage edits, copies from, or vendors MindCore sources, and no page here assumes its internal model — only that a provider port can be implemented behind the product-facing pipeline.
- **A table or route leaves only when its consumer count reaches zero.** The counts below are the gate: a row with a live consumer is not removable, and an exit that says otherwise is not an exit.
- **The placeholder status code is open.** Q1 is unanswered; this page records the candidate answers and one recommendation, and no stage may pick a code by implementing first.
- **Every count on this page comes from the command's output.** The commands are part of the contract, not illustration.

## Where it lives

- `crates/nexus-memory-provider/`, `crates/nexus-memory-conformance/`, `crates/nexus-creator-memory/`, `crates/nexus-embedding/`, `crates/nexus-knowledge/` — the crates; `crates/nexus-core/src/memory.rs`, `memory_binding.rs`, `memory_selection.rs` — the core module.
- `schemas/daemon-api/memory/`, `schemas/daemon-api/characters/{memory,soul,tom}/`, `schemas/domain/memory.schema.json` — the wire and domain schemas.
- `apps/nexus-service/src/memory.ts` — `MEMORY_ROUTES`; `docs/specs/contracts/daemon-api-consumers.md` — the endpoint-to-consumer map.
- `crates/nexus-local-db/migrations/` — the memory tables; `crates/nexus-local-db/src/` — their writers.
- `apps/web/src/App.tsx`, `apps/web/src/pages/memory-page.tsx`, `apps/web/src/components/memory/`, `apps/web/src/api/queries.ts`, `apps/web/src/lib/nexus/browser-client.ts` — the web surface.
- `apps/nexus42/src/commands/creator/{memory,character,soul}.rs` — the CLI families.
- `.agents/adr/proposed/architecture/2026-12-14-memory-retirement-before-mindcore.md` — the direction record; `tooling/check-docs-specs.py` — the corpus guard.

## Change obligations

- **Surface change.** Adding, moving or removing a memory surface reruns its kind's command and updates the row and the total in the same change. A row for a deleted surface is deleted, never annotated.
- **Stage lands.** A stage that completes moves its rows out of this page in the same change, because the page describes the present state; the record of the decision stays in the ADR.
- **Placeholder answer changes.** A change to the answer in `## Placeholder contract` updates [Daemon API Consumers](../contracts/daemon-api-consumers.md) and [Daemon API Surface Conventions](../runtime/daemon-api-surface-conventions.md) in the same change.
- **Table retires.** Dropping a memory table adds an append-only migration, removes the row here, and proves the writer is gone by the command that produced the row.
- **Page retires.** When the last stage lands and a spec describes the port, delete this page and move the ADR to `implemented/`; do not keep a history sibling.

## Surface inventory

### 1. Crates and modules

`find` over `crates/<crate>/src` prints the source-line total per surface; the dependent count comes from the manifests that name each surface as a dependency.

```bash
cd "$(git rev-parse --show-toplevel)"
for c in nexus-memory-provider nexus-memory-conformance nexus-creator-memory nexus-embedding nexus-knowledge; do
  printf '%-26s ' "$c"; find "crates/$c/src" -name '*.rs' | xargs wc -l | tail -1
done
find crates/nexus-memory-conformance/tests -name '*.rs' | xargs wc -l | tail -1
wc -l crates/nexus-core/src/memory.rs
for c in nexus-memory-provider nexus-memory-conformance nexus-creator-memory nexus-embedding nexus-knowledge; do
  printf '%-26s deps=' "$c"
  git grep -lE "^$c *= *\{" -- '*/Cargo.toml' | grep -v "/$c/Cargo.toml" | wc -l
done
```

| Surface | Source lines | Manifest dependents | Stage |
|---|---|---|---|
| `crates/nexus-memory-provider` | 16,093 | 3 — `nexus-core` (production), `nexus-memory-conformance` and `nexus42` (test-only) | S2, completing in S5 |
| `crates/nexus-memory-conformance` | 24,941 src + 37,167 tests | 1 — `nexus42` (test-only) | S2 |
| `crates/nexus-creator-memory` | 5,303 | 7 — `nexus-core`, `nexus-capability`, `nexus-core-node`, `nexus-execution`, `nexus-orchestration`, `nexus42`, and the S2 target `nexus-memory-provider` | S4 |
| `crates/nexus-core/src/memory.rs` | 6,389 | 10 files name `MemoryProviderBinding`: five `nexus-core` sources plus one core test and four conformance tests | S5 |
| `crates/nexus-embedding` | 591 | 0 — no manifest names it | S3 (state only) |
| `crates/nexus-knowledge` | 6,070 | 9 | not staged |

Two rows need their boundary stated rather than implied. `nexus-embedding` ships a contract with zero execution and zero consumer, so a placeholder is its whole lifecycle; it retires as a `state` row only if S3 has to answer for it. `nexus-knowledge` is the adjacent knowledge surface, not the memory pipeline: it keeps its nine dependents and no stage here touches it, and it is listed so a reader does not mistake "memory retired" for "knowledge retired".

### 2. Schemas

The wire schemas are split by route family, so four directories carry them; the domain schema is one file.

```bash
find schemas/daemon-api/{memory,characters/memory,characters/soul,characters/tom} -name '*.json' | wc -l  # 38
ls schemas/domain/memory.schema.json                                                                     # 1
```

| Surface | Files | Route rows it backs | Stage |
|---|---|---|---|
| `schemas/daemon-api/memory/` | 16 | The 7 Creator-scoped memory rows | S3 |
| `schemas/daemon-api/characters/memory/` | 15 | The 7 Character-scoped memory rows | S3 |
| `schemas/daemon-api/characters/soul/` | 2 | `POST …/soul/reflect` | S3 |
| `schemas/daemon-api/characters/tom/` | 5 | `POST …/tom`, `GET …/tom` | S3 |
| `schemas/domain/memory.schema.json` | 1 | The domain DTO the memory bodies resolve to | S4 |

The generated `nexus-contracts` Rust types and `@42ch/nexus-contracts` are the consumers of all 38 wire files. File counts exceed route rows because a row carries a request, a response, and often a query and a page type: `memory/` holds 16 files for 7 rows, `characters/memory/` 15 for 7. A schema file is removed in the stage that removes the last route row naming it.

### 3. HTTP endpoints

The route array is the endpoint truth; the merged consumer map already counts first-party hits per row, so this page cites it instead of recounting.

```bash
grep -cE "method: '(GET|POST|DELETE)'," apps/nexus-service/src/memory.ts       # 17
grep -c 'family=memory' docs/specs/contracts/daemon-api-consumers.md          # 17
```

| Method | Path (normalized) | Web consumers | Disposition | Stage |
|---|---|---|---|---|
| POST | `/v1/daemon/characters/{param}/memory/pending-review` | 2 | keep | S3 |
| GET | `/v1/daemon/characters/{param}/memory/pending-review` | — (first row: POST) | keep | S3 |
| GET | `/v1/daemon/characters/{param}/memory/pending-review/count` | 2 | keep | S3 |
| DELETE | `/v1/daemon/characters/{param}/memory/pending-review/{param}` | 2 | keep | S3 |
| POST | `/v1/daemon/characters/{param}/memory/review` | 2 | keep | S3 |
| GET | `/v1/daemon/characters/{param}/memory/fragments` | 2 | keep | S3 |
| POST | `/v1/daemon/characters/{param}/memory/fragments/{param}:promote` | 2 | keep | S3 |
| POST | `/v1/daemon/characters/{param}/soul/reflect` | 2 | keep | S3 |
| POST | `/v1/daemon/characters/{param}/tom` | 2 | keep | S3 |
| GET | `/v1/daemon/characters/{param}/tom` | — (first row: POST) | keep | S3 |
| POST | `/v1/daemon/memory/pending-review` | 5 | keep | S3 |
| GET | `/v1/daemon/memory/pending-review` | — (first row: POST) | keep | S3 |
| GET | `/v1/daemon/memory/pending-review/count` | 5 | keep | S3 |
| DELETE | `/v1/daemon/memory/pending-review/{param}` | 5 | keep | S3 |
| POST | `/v1/daemon/memory/review` | 4 | keep | S3 |
| GET | `/v1/daemon/memory/fragments` | 6 | keep | S3 |
| POST | `/v1/daemon/memory/soul/reflect` | 5 | keep | S3 |

All 17 rows carry `nexus42=0`: the CLI reaches these operations through the core, not over `/v1/daemon`. Three rows are not their path's first row and defer consumer evidence to it, so 14 rows carry a count. Two rows answer `201` (`POST …/memory/pending-review`); every other row keeps the family default. The three Character `soul/reflect` and `tom` rows print `schema=characters` in the map because its prefix rule matches `/v1/daemon/characters/` first; their files sit in `characters/soul/` and `characters/tom/` per the next section.

### 4. Database tables

```bash
grep -rhoE 'CREATE TABLE (IF NOT EXISTS )?[a-z_]+' crates/nexus-local-db/migrations \
  | sed -E 's/CREATE TABLE (IF NOT EXISTS )?//' | sort -u \
  | grep -iE 'memory|soul|review' | wc -l                                      # 22 statements
# live tables: drop the two rebuild artifacts a rename migration creates
grep -rhoE 'CREATE TABLE (IF NOT EXISTS )?[a-z_]+' crates/nexus-local-db/migrations \
  | sed -E 's/CREATE TABLE (IF NOT EXISTS )?//' | sort -u \
  | grep -iE 'memory|soul|review' | grep -viE '(_new|_tombstone)$' | wc -l     # 20 live
```

| Table | Writer in `crates/nexus-local-db/src/` | Cohort | Stage |
|---|---|---|---|
| `memory_spaces`, `memory_subjects`, `memory_grants`, `memory_receipts`, `memory_candidates`, `memory_records`, `memory_profiles`, `memory_provider_meta`, `memory_journal`, `memory_reflections` | none — written by `crates/nexus-memory-provider/src/storage.rs` and `crates/nexus-core/src/memory.rs` under the writer protocol (`version.rs` records each schema step) | provider (10) | S5 |
| `memory_fragments`, `memory_pending_review`, `memory_soul_narratives`, `soul_meta` | `memory_fragment.rs`, `pending_review.rs`, `soul_narrative.rs`, `creators.rs`, `character_soul_meta.rs` | Creator (4) | S4 |
| `character_memory_fragments`, `character_memory_pending_review`, `character_soul_narratives`, `character_soul_meta` | `character_memory_fragment.rs`, `character_pending_review.rs`, `character_soul_narrative.rs`, `character_soul_meta.rs`, plus `character.rs` and `actor_world_binding.rs` | Character (4) | S4 |
| `remote_binding_memory_admissions`, `remote_binding_memory_objects` | `actor_world_binding.rs` | binding metadata (2) | S4 |

The two excluded statements are rebuild artifacts, not live tables: `memory_soul_narratives_new` is the renamed temp table two column-list-copy migrations create and drop, and `memory_receipts_tombstone` is the source table of the receipt rebuild. Twenty live tables are the surface. No table is dropped in S1–S3, and a table's stage is its writer's stage: the ten provider tables have no `nexus-local-db` writer, so they cannot drop before S5 removes provider selection.

### 5. UI routes

```bash
git grep -c 'path="memory"' -- 'apps/web/src/App.tsx'                         # apps/web/src/App.tsx:1 — one route
find apps/web/src/components/memory -name '*.tsx' | wc -l                     # 7 files
grep -cE '^export function use(PendingReviews|PendingReviewCount|MemoryFragments|DeletePendingReview|ReviewMemory|SoulNarrative|ReflectSoulNarrative)' \
  apps/web/src/api/queries.ts                                                 # 7 hooks
```

| Surface | Count | Reads memory data | Stage |
|---|---|---|---|
| Route `memory` in `App.tsx` → `MemoryPage` | 1 | page-level `useActiveCreatorId` gate only | S3 |
| `pages/memory-page.tsx` | 70 lines | composes three sections | S3 |
| `components/memory/` source files (`pending-reviews-section`, `fragments-section`, `soul-section`, `memory-detail-panel`, `task-kind-badge`) | 5 | 3 sections, each with loading / empty / error / populated states | S3 |
| `components/memory/` tests (`soul-section.test`, `task-kind-badge.test`) | 2 | no | S3 |
| `api/queries.ts` hooks | 7 — 4 reads (`usePendingReviews`, `usePendingReviewCount`, `useMemoryFragments`, `useSoulNarrative`) and 3 mutations (`useReviewMemory`, `useDeletePendingReview`, `useReflectSoulNarrative`) | yes | S3 |
| `lib/nexus/browser-client.ts` call sites | 14 — 7 Creator-scoped and 7 Character-scoped | yes | S3 |

The page renders three data sections plus one no-creator empty state. Each section's failure mode today is `ErrorState` with a retry and each success-with-zero-rows mode is `EmptyState`, which is exactly why option 1 below cannot express a retirement.

### 6. CLI commands

```bash
awk '/^pub enum MemoryCommand/,/^}/' apps/nexus42/src/commands/creator/memory.rs \
  | grep -cE '^    [A-Z][A-Za-z]+'                                            # 14
awk '/^pub enum CharacterMemoryCommand/,/^}/' apps/nexus42/src/commands/creator/character.rs \
  | grep -cE '^    [A-Z][A-Za-z]+'                                            # 7
awk '/^pub enum SoulCommand/,/^}/' apps/nexus42/src/commands/creator/soul.rs \
  | grep -cE '^    [A-Z][A-Za-z]+'                                            # 6
```

| Family | Subcommands | Stage |
|---|---|---|
| `creator memory` | 14 — `list`, `create`, `show`, `edit`, `delete`, `review`, `fragments`, `pending-list`, `pending` (nested `count`), `pending-show`, `pending-dismiss`, `migrate-legacy`, `capture`, `provider` (`show`, `use`) | S4 |
| `creator character memory` | 7 — `capture`, `pending-list`, `pending-count`, `pending-dismiss`, `review`, `fragments`, `promote` | S4 |
| `creator soul` | 6 — `init`, `show`, `edit-personality`, `validate`, `push-personality`, `refresh-experience` | S4 |

The CLI does own memory: 27 subcommands across three enum blocks, plus the one nested `creator memory pending count`. `creator/moment_directive.rs` matches the string only in a serialized `memory: None` field and owns no memory command. Every one of these subcommands reaches the core directly and none calls `/v1/daemon`, which is why they share the stage of their writer and not the stage of their route.

## Retirement stages

Five stages, ordered provider-ward first. Each row names its files, an exit another reviewer can run, and the rollback that returns the tree to the previous stage.

| Stage | What moves | Files | Exit | Rollback |
|---|---|---|---|---|
| **S1 — record** | No runtime file. The inventory, the stage contract and the direction record land together. | `docs/specs/architecture/memory-retirement.md`, its row in `docs/specs/README.md`, `.agents/adr/proposed/architecture/2026-12-14-memory-retirement-before-mindcore.md` | `python3 tooling/check-docs-specs.py` exits 0; `mstar-harness lint .agents/adr/proposed/architecture/2026-12-14-memory-retirement-before-mindcore.md --type adr --profile mstar` exits 0; `git diff --stat -- '*.rs' '*.ts' '*.tsx' '*.json' '*.yml'` prints nothing; `git status --porcelain` lists exactly those three paths | Delete the three files (or revert the commit); no runtime state to restore |
| **S2 — provider and conformance** | Delete `nexus-memory-conformance` outright — no product consumer — and delete `nexus-memory-provider` with the edge that keeps it alive: `nexus-core` is its only production consumer, so the crate leaves in the change that removes `nexus-core`'s local selection. No table moves here. | `crates/nexus-memory-provider/`, `crates/nexus-memory-conformance/`, `Cargo.toml`, `crates/nexus-core/Cargo.toml`, `apps/nexus42/Cargo.toml`, `Cargo.lock`, the CI feature that enables `dev-graph-memory-remote` | `cargo metadata --no-deps --format-version 1`, with its packages read by `jq -r '.packages[].name'`, lists neither crate; `git grep -n -e nexus-memory-conformance -e nexus-memory-provider -- '*/Cargo.toml'` returns nothing; `cargo check --workspace` passes — the two halves land separately, so the exit is checked once, at the end | Restore both crates and their manifest edges from the previous commit; the database never moved |
| **S3 — placeholder** | Implement the recommended answer in `MEMORY_ROUTES` and mount its state in the web memory surface. The 17 routes keep their tier, auth and paths; only the body and status change. | `apps/nexus-service/src/memory.ts`, `apps/web/src/pages/memory-page.tsx`, `apps/web/src/components/memory/`, `apps/web/src/api/queries.ts`, `docs/specs/contracts/daemon-api-consumers.md`, `docs/specs/runtime/daemon-api-surface-conventions.md` | A `curl` against a running service reproduces the contract's status and body for both a Creator-scoped and a Character-scoped route, and the web surface renders its documented state instead of `EmptyState` | Revert the route handlers and the page state; the route rows in the consumer map return to `keep` with no body change |
| **S4 — creator memory as a port** | Turn `nexus-creator-memory` into a port whose implementation is the MindCore-backed adapter, migrate its six product dependents, and retire the Creator/Character tables in the same change their writer leaves. | `crates/nexus-creator-memory/`, the six dependents' call sites, `crates/nexus-local-db/src/` writers, a new append-only migration, `apps/nexus42/src/commands/creator/` | `git grep -n 'nexus-creator-memory' -- '*/Cargo.toml'` still lists all seven dependents (the port keeps its import path); each dependent's tests pass; the adapter's writes enter through the caller's guarded transaction; the eight Creator and Character tables have no `nexus-local-db/src` writer left and their rows leave this page | Restore the crate implementation, the dependents' manifests and the reverted writer modules; the tables are still present because the drop migration is the last edit of the stage |
| **S5 — core semantics** | Remove provider selection and the adapter from `nexus-core`, delete `nexus-memory-provider` with that edge, and close the record. The ten provider tables drop with the adapter that writes them. | `crates/nexus-core/src/memory_selection.rs`, `memory_binding.rs`, `service.rs`, `memory.rs`, `home.rs`, `crates/nexus-memory-provider/`, `crates/nexus-core/Cargo.toml`, a new append-only migration, `.agents/adr/` move | `git grep -n 'MemoryProviderSelection' -- 'crates/nexus-core/src'` returns nothing; `git grep -n 'nexus-memory-provider' -- '*/Cargo.toml'` returns nothing; the ten provider tables are absent from `sqlite_master` after `cargo test -p nexus-local-db --test migrations_apply`; the ADR is in `implemented/` | Restore `memory_selection.rs`, its `lib.rs` re-export and the three consumers (`home.rs`, `memory_remote.rs`, `service.rs` — five source files name the type in all); the migration's down path is a restore from backup, which is why the drop is the stage's final edit |

Stage 1 changes exactly this page, its index row and the ADR. No later stage may claim them, and the numbering is not a schedule.

Two facts fix the order. `nexus-memory-conformance` has no product consumer, so its deletion is independent of every other stage. `nexus-memory-provider` is not: `crates/nexus-core` is its only production consumer, so the crate cannot leave until the port replaces the adapter that names it — S4 precedes the provider's deletion, and S5's change carries it. S3 is independent of both, and S5 requires S4 for the same reason. A change that deletes a crate while a manifest still names it fails its own exit, which is the point of stating the edges rather than the schedule.

## Placeholder contract

While memory semantics live behind the port, the routes must answer something. Three answers are viable and only one can be shipped; the contract fixes the shape and the UI consequence, not the status code.

| Option | Answer | Wire shape | Web consequence | Cost |
|---|---|---|---|---|
| **1 — empty collection** | `200` with an empty list/array on every read route | The response schema unchanged; zero rows | Each section renders `EmptyState`, indistinguishable from a healthy pipeline that captured nothing | Hides the retirement completely; a consumer cannot tell a retired surface from an empty one, and the UI needs no change — which is the defect |
| **2 — explicit unavailable** *(recommended)* | Non-2xx on every memory route, with the service's existing `ApiErrorBody` envelope naming the missing provider | `{"success": false, "error": {"code": …, "message": …}}` via `HttpError` | One page-level unavailable banner; the three sections are not mounted | Every consumer must handle a non-2xx; the page needs one state and one branch |
| **3 — feature off** | The routes are unregistered and the SPA route is hidden or redirected | No route: the request falls through to the `route_not_migrated` `501` in `server.ts` | The navigation entry disappears; a direct URL gets a 404 from the router | Smallest code, largest client break: the client cannot distinguish "off" from "broken", and the entry lives outside the memory surface |

**Recommendation: option 2.** It is the only option whose answer cannot be read as "you have no memories yet". All four memory read hooks treat a successful empty page as data, so option 1 would render an empty pipeline for as long as the retirement lasts and would keep the routes looking owned after their semantics left. Option 3 removes the routes, which loses the 17 rows from the consumer map in one step and makes the first observable failure a router miss rather than a typed answer. Option 2 keeps every route registered and every row countable, so the map stays true and the S3 exit is a `curl` instead of a screenshot.

The status code is **Q1, open**. Both candidates are defensible and the owner has not chosen: `501` says the operation is not implemented and matches the service's existing `route_not_migrated` refusal and the `not_supported` class in `errors.ts`; `409` would say the request conflicts with the current state of the surface. This page records both, recommends option 2's shape, and fixes neither code — S3 must not answer Q1 by implementing whichever value was easiest.

Three consequences follow from option 2 and are part of the contract:

- **One state, not three.** The page mounts an unavailable banner in `memory-page.tsx` and skips `PendingReviewsSection`, `FragmentsSection` and `SoulSection`; the sections keep their own loading, error and empty states for the interval in which they still render.
- **Auth and tier are unchanged.** Every row stays `tier2` with its principal check, so an unauthenticated caller still gets `401` before the placeholder answers.
- **The CLI keeps its refusal path.** The 27 subcommands already render core refusals; the placeholder adds no CLI surface and no new subcommand.
