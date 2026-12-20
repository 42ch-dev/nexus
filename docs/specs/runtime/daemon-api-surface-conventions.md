# Daemon API Surface Conventions

## Scope

Cross-resource Daemon API response/query conventions for schemas under `schemas/daemon-api/` and the serving route families in `apps/nexus-service` over `nexus-core

## Current state

| Attribute | Value |
| --- | --- |
| **Status** | Normative — cross-resource conventions for the Daemon API (pagination, error envelope, list-array naming, sort parameters, structured canvas patch routes, and file-backed chapter-content routes). |
| **Document class** | Master |
| **Scope** | Cross-resource Daemon API response/query conventions for schemas under `schemas/daemon-api/` and the serving route families in `apps/nexus-service` over `nexus-core` |
| **Coordinates with** | [schemas-directory-layout.md](../architecture/schemas-directory-layout.md), [schemas-external-consumer-boundary.md](../architecture/schemas-external-consumer-boundary.md), [daemon-runtime.md](../../../.agents/adr/archived/architecture/2026-09-21-daemon-runtime.md) (historical host record), [findings-lifecycle.md](../contracts/findings-lifecycle.md) |
| **Evidence** | `surface-audit.md` |

---

### 1. Purpose

The Daemon API is now consumed across a language boundary by generated TypeScript contracts and the bundled local Web UI. This Master records cross-resource conventions so future `/v1/daemon/*` endpoints do not reintroduce handler DTO drift or per-resource shape divergence.

This document is intentionally about **surface conventions**. Field-level entity semantics remain in the per-resource schemas under `schemas/daemon-api/` and the owning domain specs.

---

### 2. Pagination

#### 2.1 Canonical pattern — cursor pagination

New list endpoints MUST use cursor-based pagination:

```json
{
  "items": [],
  "pagination": {
    "next_cursor": "opaque-or-null",
    "has_more": false
  }
}
```

Request/query parameters:

| Parameter | Type | Rule |
| --- | --- | --- |
| `cursor` | string, optional | Opaque cursor returned by the previous response. Clients MUST NOT parse it. |
| `limit` | integer, optional | Bounded by the handler; default should be resource-appropriate. |

Response:

| Field | Type | Rule |
| --- | --- | --- |
| `items` | array | Canonical list array key for all new endpoints. |
| `pagination.next_cursor` | string or null | Non-null only when another page exists. |
| `pagination.has_more` | boolean | True when the client may request another page. |

`PaginationInfo` is the canonical shared shape. Reuse an existing generated `PaginationInfo` schema where the resource already exposes one; otherwise define it in the closest appropriate `schemas/daemon-api/<resource>/` folder until a shared common pagination schema is promoted.

#### 2.2 Legacy pattern — offset/limit

Offset/limit plus `total` is legacy and is not an allowed shape for new endpoints; new endpoints MUST use cursor pagination (F-P1).

When converting a legacy endpoint:

1. Replace `offset` with `cursor`.
2. Keep `limit` if needed.
3. Return `pagination: PaginationInfo { next_cursor, has_more }`.
4. Coordinate any response array rename separately if it would break existing consumers.

---

### 3. Error envelope

#### 3.1 Canonical wire shape

All Daemon API JSON error responses are emitted by the serving host as a
**wrapped envelope** — emitted by `apps/nexus-service` (`src/errors.ts`,
`mapNativeError`):

```json
{
  "success": false,
  "error": {
    "code": "work_not_found",
    "message": "Work not found. Check the Work ID and try again.",
    "details": { "work_id": "..." },
    "request_id": "req_01h..."
  }
}
```

- `success`: always `false` for errors.
- `error`: the canonical detail object. The inner `{ code, message, details? }`
  is what the shared `ErrorResponse` schema models
  (`schemas/daemon-api/common/error-response.schema.json`); the schema describes
  the **inner detail**, not the full wire body.
- `error.request_id`: correlation ID injected by the request-tracing middleware
  when active (the `apps/nexus-service` error mapping in `src/errors.ts`);
  absent when the middleware is not installed. It lives under `error`, not at
  the top level.

Inner detail fields:

| Field | Required | Rule |
| --- | --- | --- |
| `code` | yes | Stable, machine-readable string. |
| `message` | yes | Human-readable and actionable. |
| `details` | no | JSON object for structured values such as IDs, validation paths, or field names. Do not put unstructured stack traces here. |
| `request_id` | no | Correlation ID; set by middleware, not by handlers. |

> **Implementation note:** transport adapters and consumers MUST read
> `code`/`message`/`details` from `body.error`, not from the top level. Ad-hoc
> `(StatusCode, String)` bodies are not an allowed Daemon API surface; a shared
> error-mapping helper puts every route — including the orchestration handlers
> (`apps/nexus-service/src/execution.ts` / `apps/nexus-service/src/presets.ts`)
> — onto this canonical envelope, so clients do not need an `http_<status>` fallback.

#### 3.2 Error-code naming

Error codes use lowercase snake_case:

```text
<resource>_<failure>
```

Examples:

| Scenario | Code |
| --- | --- |
| Missing Work | `work_not_found` |
| Invalid preset YAML | `preset_invalid` |
| Findings list cursor rejected | `finding_cursor_invalid` |
| API key missing or invalid | `auth_invalid` |
| Workspace boundary rejected | `workspace_path_forbidden` |

Use singular resource nouns (`work`, `preset`, `finding`, `workspace`). For cross-resource failures, use the subsystem noun (`auth`, `runtime`, `schema`, `validation`). Codes are contract surface: change only with a schema/version bump and consumer coordination.

> **Naming convention (`@42ch/nexus-contracts`):** the canonical `CoreError` envelope's `code` module (`schemas/core/core-error.schema.json`) emits lowercase `snake_case` globally (e.g. `uninitialized`, `invalid_input`, `internal`, `auth_required`, `not_found`). This is a global error-module convention, not orchestration-handler-local.

---

### 4. List-array naming

`items` is canonical for plain list responses.

> **F-P3:** the legacy allowance for schema-backed plain lists is removed; every schema-backed per-resource key is `items`:

| Key | Resource | Status |
| --- | --- | --- |
| `works` | Works list | `items` (`GET /v1/daemon/works`). |
| `schedules` | Schedule list | `items` (`GET /v1/daemon/orchestration/schedules`). |
| `sessions` | Orchestration sessions list | `items` (`GET /v1/daemon/orchestration/sessions`). |
| `capabilities` | Capability registry list | `items` (`GET /v1/daemon/orchestration/capabilities`). |
| `items` | chapters / findings / creators / workspace / KB / pending-review / agent-host | Already canonical; no change. |
| `embedded` / `system` / `user` | Preset management grouped response | Intentional **grouped** response, not a plain list — retained. |

Pre-1.0 → no compatibility shim. Hand-written / local-only plain lists not yet schema-backed (`references`, `worlds`, `fragments`, `pool entries`, orchestration `presets` DTO) adopt `items` at their next schema-promotion or feature touch.

New endpoints MUST use `items`. UI adapters must not carry legacy-key normalization after 0.6.0 for the renamed endpoints.

---

### 5. Sort parameters

> **F-F1:** sort is expressed with a single optional `sort` query parameter; the earlier `sort_by` + `sort_order` two-parameter shape is not part of the contract.

List endpoints MAY expose a single optional `sort` query parameter.

Grammar:

```text
sort := term ("," term)*
term := ["-"] key
key  := endpoint-defined stable logical key
```

Examples:

```text
?sort=-updated_at
?sort=-updated_at,name
?sort=volume,chapter
```

Rules:

1. No `sort_by`, `sort_order`, `order`, `direction`, or camelCase variants on Daemon API query schemas.
2. `-key` means descending; `key` means ascending.
3. Each endpoint MUST publish its allowed keys in its query schema/spec.
4. Unsupported keys return the canonical error envelope with `code: "<resource>_sort_invalid"`.
5. Cursor-paginated endpoints MUST document which sort keys are compatible with their cursor. If arbitrary sorting would require a new cursor design, only the default sort is implemented and other keys are deferred in the endpoint spec.

Server-side sort is implemented on: works (`updated_at`/`title`/`status`/`intake_status`), schedules (`created_at`/`updated_at`/`status`/`preset_id`/`label`), sessions (`session_id`/`creator_id`/`preset_id`/`status`), capabilities (`name`). Chapters document/accept default `volume,chapter` only (cursor-keyed). Other lists adopt on next schema-promotion.

---

### 6. File-backed chapter-content routes

The chapter-content Daemon API surface lives under
`/v1/daemon/works/{work_id}/chapters/*`; detailed field contracts live in
[chapter-content-local-api.md](chapter-content-local-api.md). This section is
the normative cross-surface convention for any Daemon API route that exposes
chapter outline/body files through DB-sourced paths.

#### 6.1 Chapter lists use `items` + cursor from day one

`GET /v1/daemon/works/{work_id}/chapters` MUST use the canonical new-list shape:

```json
{
  "items": [],
  "pagination": {
    "limit": 50,
    "next_cursor": null,
    "has_more": false
  }
}
```

Do not introduce a `chapters` array key. Chapter list ordering defaults to
`volume ASC, chapter ASC`; optional filters such as `status` must preserve cursor
semantics and return `chapter_cursor_invalid` / validation errors for bad input.

#### 6.2 Outline-prose `set.content` persistence is atomic file write + DB metadata update

Outline prose writes go through the canvas patch route
`POST /v1/daemon/works/{work_id}/chapters/{chapter_id}/patch` with `set.content`
+ `base_revision` (`outline_revision` CAS) — see §7 and
[canvas-strategy-surface.md](../surfaces/canvas-strategy-surface.md) §3.5. The atomic-write
invariants for that PATCH content path are enforced by
`crates/nexus-core/src/outline.rs::apply_chapter_patch`
(through `persist_chapter_outline_content` →
`nexus_core::content::atomic_write_text`: sibling temp + rename + file fsync +
directory fsync, run while the caller holds a `WorkLock`). The route is
served by `apps/nexus-service` (`content.ts`).

When `set.content` is present on an `outline.patch_chapter` request, the handler
MUST:

1. Load the target `outline_path` from `work_chapters` after Work ownership is
   verified. If absent, initialize the canonical seed path
   (`update_outline_path`) and seed it in the same finalization path as the
   write metadata update.
2. Resolve that path under the active workspace root and apply the path guard in
   §6.5 before creating directories or writing bytes.
3. Write `content` to a sibling temp file, flush/sync, then atomically rename it
   over the final outline file, reusing
   `nexus_core::content::atomic_write_text` (temp + rename + file fsync +
   directory fsync).
4. Persist `work_chapters.outline_path` and `updated_at`, and bump
   `frontmatter.outline_revision`, in the same transactional finalization path
   as the file rename so subsequent reads return the new revision. Failed DB
   update or failed rename must clean up the temp file where possible and must
   not report success.
5. Hold the per-Work `WorkLock` across the validate → DB persist →
   frontmatter mutate → outline-path seed/write sequence, releasing it on every
   exit path (success and error). Body-ownership invariant: handlers MUST NOT
   mutate `body_path` or body markdown files (see §6.4).
6. Return the committed patch response (`OutlinePatchResponse` with
   `new_revision`), not a speculative echo.

A successful outline-prose patch MUST NOT automatically change chapter `status`.
Status is author-controlled through the explicit chapter structure route /
`outline.patch_chapter` metadata fields.

#### 6.3 Structure PATCH status and protection rules

`PATCH /v1/daemon/works/{work_id}/chapters/{n}` is the structure-edit route
for metadata such as title/slug/planned word count/volume/status.

Normative rules:

- The only normal UI-driven status progression is
  `not_started → outlined`.
- Reverse transitions and terminal-state changes MUST be explicit actions with a
  reason if implemented; they must never occur as side effects of ordinary
  structure edits.
- `draft` chapters may be structurally edited, but consumers should warn that a
  body already exists.
- `finalized` structural edits require explicit confirmation from the caller.
- `published` structural edits are hard-blocked unless a future
  publish-retraction design changes the policy.
- Chapter deletion is out of scope; any future delete route MUST
  hard-block `finalized` and `published` chapters.

#### 6.4 Body markdown is read-only

`GET /v1/daemon/works/{work_id}/chapters/{n}/body` may return body markdown and
optional parsed frontmatter for rendering, but no body write route exists. The
orchestration host-tool path remains the body writer; a per-chapter edit lock and
conflict policy would come with a future per-chapter edit design.

#### 6.5 DB-sourced path guard is mandatory

`outline_path` and `body_path` are DB-sourced and must be treated as untrusted
until resolved. Every outline/body read or write route MUST:

1. Join the relative DB path to the daemon workspace root.
2. Canonicalize the workspace root.
3. For existing targets, canonicalize the target and require it to start with
   the canonical workspace root.
4. For missing-but-creatable targets, validate the normalized target or nearest
   existing parent cannot escape the workspace root before creating directories.
5. Reject traversal/symlink escape with a stable validation error, not by falling
   through to an arbitrary filesystem error.

This mirrors the W-002 defense-in-depth guard in
`crates/nexus-core/src/content.rs` (`resolve_guarded_path` /
`resolve_guarded_path_async`) for body reads and applies it to outline writes
(the `outline.patch_chapter set.content` path — see §6.2).

#### 6.6 Soft concurrency semantics

There is no hard per-chapter edit lock. Outline writes are last-write-wins at
the file level, and orchestration reads the outline at draft-time as a natural
snapshot. UI consumers should warn when editing outlines for `draft` or
`finalized` chapters.

The daemon **does** acquire the per-Work runtime lock for the outline/timeline
PATCH routes (`outline/patch`, `chapters/{n}/patch`, `timeline/patch`) to honor
the existing single-writer invariant (`multi-work-lifecycle.md` §4.2). The lock
is released on both success and error paths. This is implementation-specific and
does not change the contract's last-write-wins semantics for clients.

---

### 7. Structured patch routes for canvas-like surfaces

New node/edge edit surfaces that mutate graph-like or structured domain documents SHOULD use an explicit patch route rather than raw file PUTs or broad resource updates:

```text
POST /v1/daemon/{surface}/{id}/{sub}/patch
```

Examples:

| Surface | Route | Request DTO | Response DTO |
| --- | --- | --- | --- |
| Strategy state | `POST /v1/daemon/strategies/{strategy_id}/states/{state_id}/patch` | `StrategyPatchStateRequest` | `StrategyPatchResponse` |
| Strategy transition | `POST /v1/daemon/strategies/{strategy_id}/transitions/patch` | `StrategyPatchTransitionRequest` | `StrategyPatchResponse` |
| Strategy prompt template | `POST /v1/daemon/strategies/{strategy_id}/states/{state_id}/prompt/patch` | `StrategyPatchPromptTemplateRequest` | `StrategyPatchResponse` |

> **Outline `content` field.** `outline.patch_chapter` supports node-scoped chapter edits. In addition to metadata fields (`title`, `slug`, `planned_word_count`, `actual_word_count`, `volume`, `status`), it accepts an optional `set.content` for chapter outline prose. `content` is a chapter-outline markdown string persisted to the chapter row's `outline_path` file under the same `base_revision` / `new_revision` `outline_revision` CAS used by outline structure and timeline patches. `content` is not a body editor: handlers MUST NOT mutate `body_path` or body markdown files, and conflict handling remains the standard 409 `OutlineConflictError` with refetch/reapply UX. The canvas patch route is the sole outline write path.

#### 7.1 Request semantics

Patch request DTOs MUST include:

| Field | Rule |
| --- | --- |
| Resource identifiers | Path identifiers are authoritative. If the body repeats them, the daemon MUST reject mismatches with the canonical error envelope. |
| `base_revision` | Required domain graph/document revision observed by the client during the last canonical read. |
| Patch payload | Minimal, domain-specific mutation shape (`set`, `replace`, `template_patch`, transition target/condition, etc.). Do not accept raw YAML/Markdown/file bytes unless the owning domain spec explicitly authorizes a file-backed route. |

The patch route owns a **single structured operation** at node/edge/subresource granularity. Batch operations require an explicit batch DTO and validation contract; clients must not smuggle multiple unrelated edits through an untyped blob.

#### 7.2 Success response envelope

Successful patch responses SHOULD use a domain response DTO with this shape:

```json
{
  "new_revision": 43,
  "validation_summary": {
    "errors": [],
    "warnings": []
  },
  "side_effects": []
}
```

Rules:

1. `new_revision` is the committed revision after the daemon has persisted the patch.
2. `validation_summary` mirrors the domain validator's structured diagnostics and is present even when empty if the domain exposes validation in the UI.
3. `side_effects` is optional and must list only daemon-owned derived updates (for example, normalized labels or rebuilt projection metadata), not speculative client actions.
4. The response is the committed result or commit metadata, not a speculative echo of the request.

#### 7.3 Error envelope and conflict semantics

Patch routes MUST use the canonical error envelope from §3.

| HTTP status | Use | Details rules |
| --- | --- | --- |
| `400` | Malformed JSON/body/path mismatch | Stable `<surface>_patch_invalid`-style code. |
| `404` | Target resource or subresource not found | Include the missing id(s) in `details`. |
| `409` | Revision conflict | Include `current_revision`, the target id, `conflicting_path` or equivalent structured locator, and a recovery hint. |
| `422` | Domain validation failure | Include structured validation paths so the UI can focus the failing node/field. |
| `500` | Unexpected daemon failure | Do not leak raw stack traces; include `request_id` when middleware supplies it. |

Revision conflicts are **pre-write** failures: if `base_revision` does not equal the current canonical revision, the handler MUST return 409 before mutating files or DB rows. Validation failures are also non-mutating and MUST NOT increment the revision.

#### 7.4 Revision storage and future reuse

The owning domain chooses the revision storage location, but it MUST name a single source of truth and expose the current revision on canonical reads. The Strategy canvas uses a `revision:` key in the preset YAML header; existing presets without the key read as revision `0` and write `revision: 1` on the first accepted patch.

Outline+Timeline canvas surfaces reuse this convention with an outline markdown frontmatter `outline_revision:` key (mirroring the Strategy preset YAML `revision:` choice): existing outlines without the key read as revision `0` and write `1` on the first accepted patch. The owning domain chooses the revision storage location, but it MUST name a single source of truth and expose the current revision on canonical reads; a future DB-backed revisions table is deferred until audit history, multi-device sync, or collaborative edits require it, and would backfill from frontmatter rather than become a second source of truth. **Durable roadmap:** DR-56 (DB-backed revisions table).

Three outline/timeline patch routes follow the convention:

1. `POST /v1/daemon/works/{work_id}/outline/patch` with `OutlinePatchStructureRequest` (operations: `move_chapter`, `link_event`, `attach_to_volume`) → `OutlinePatchResponse`.
2. `POST /v1/daemon/works/{work_id}/chapters/{chapter_id}/patch` with `OutlinePatchChapterRequest` (fields: title, slug, wc, volume binding, status) → `OutlinePatchResponse`.
3. `POST /v1/daemon/works/{work_id}/timeline/patch` with `TimelinePatchEventRequest` (operations: `add_event`, `remove_event`, `attach_event_to_chapter`, `link_foreshadow`) → `OutlinePatchResponse`.

Error envelope (mirrors the Strategy convention): `OutlineConflictError` (409) extends canonical `ErrorResponse.details` with `current_revision`, `node_id`, `conflicting_path`, recovery hint; `OutlineValidationError` (422) carries structured `validation_summary` mirroring `StrategyValidationError`.

The World KB canvas surface reuses this convention with per-row OCC rather than a single graph/document revision:

1. Client reads a canonical graph/candidate projection with row `version` values.
2. Client submits a node/subresource patch or candidate promotion with `expected_version`.
3. Daemon validates path identifiers, row identifiers, entity-scope-model §5.5 promotion-state invariants, merge/adopt/reject rules, and entity patch payloads.
4. Daemon persists atomically and returns the updated row `version`, or rejects stale writes with 409 and structured recovery data.

This convention does **not** authorize direct browser/desktop-webview writes to raw files. File-backed routes remain domain-specific and must be separately specified like the chapter-content routes in §6.

#### 7.5 World KB canvas β routes

The World KB entities + candidates surface of the structured canvas convention ships **2 mutating patch routes** plus **2 read projection routes**; typed relationship CRUD remains `tbd-v1.74-world-kb-relationships`.

| Use | Route | Request DTO | Response DTO |
| --- | --- | --- | --- |
| Patch a World KB entity row | `POST /v1/daemon/worlds/{world_id}/kb/patch-entity` | `WorldKbPatchEntityRequest` | `WorldKbPatchEntityResponse` |
| Promote a pending candidate | `POST /v1/daemon/worlds/{world_id}/kb/promote-candidate` | `WorldKbPromoteCandidateRequest` | `WorldKbPromoteCandidateResponse` |
| Read World KB graph projection | `GET /v1/daemon/worlds/{world_id}/kb/graph` | — | `WorldKbGraphResponse` |
| Read pending candidates | `GET /v1/daemon/worlds/{world_id}/kb/candidates` | query params as endpoint-defined | `WorldKbCandidatesResponse` |

DTO naming follows the generated filename convention from `schemas/daemon-api/canvas/world-kb/world-kb-*.schema.json`: generated symbols use the `WorldKb...` entity-prefix form (`WorldKbPatchEntityRequest`, `WorldKbPromoteCandidateRequest`, etc.) even where a schema `title` string uses a verb-prefix phrase. This matches the V1.71/V1.72 generated-contract convention: filenames govern generated public names.

World KB request semantics:

| Field / rule | Requirement |
| --- | --- |
| Path-authoritative `world_id` | The `world_id` path segment is authoritative for World ownership and workspace scoping. Request bodies MUST NOT override it; any repeated/mismatched identifier is a 400 path/body mismatch under the canonical error envelope. |
| Row identifiers | `WorldKbPatchEntityRequest.entity_id` identifies the KnowledgeEntry row under the path `world_id`; `WorldKbPromoteCandidateRequest.job_id` + `candidate_id` identify the pending extraction job/candidate row under the path `world_id`. |
| `expected_version` | Required on both mutating requests. It is the row version observed on the last canonical read: `kb_key_blocks.revision` for entity patches and `kb_extract_jobs.version` for candidate promotion (NULL/absent normalized to `0` where applicable). |
| Response `version` | Mutating success responses return the committed row `version` after persistence. Clients MUST update their local projection from the response or refetch before issuing the next patch. |
| Patch payload | `WorldKbPatchEntityRequest.patch` edits entity fields such as title/body/aliases/block_type. `WorldKbPromoteCandidateRequest.action` is `adopt` / `reject` / `merge`; `merge` requires `merge_target_id`; optional `patch` may refine fields during adoption. |

Conflict and validation errors:

| HTTP status | DTO | Rule |
| --- | --- | --- |
| `409` | `WorldKbConflictError` | Returned before mutation when `expected_version` is stale. Details include `current_version`, `entity_id`, `conflicting_path`, and `recovery_hint`. |
| `422` | `WorldKbValidationError` | Returned for domain-rule failures such as invalid promotion action/target, invalid merge target, invalid entity patch, or entity-scope lifecycle violations. Details carry `validation_summary.errors[]` / `warnings[]`. |

Graph reads expose source-anchor provenance edges; `relationships` is populated by the relationship route in §7.6. Relationship editing must not be tunneled through `patch-entity` or `promote-candidate` blobs.

#### 7.6 World KB relationship patch route

The World KB canvas β routes include a first-class relationship patch route and populated relationship projections on the graph read.

| Use | Route | Request DTO | Response DTO |
| --- | --- | --- | --- |
| Patch a World KB relationship row | `POST /v1/daemon/worlds/{world_id}/kb/patch-relationship` | `WorldKbPatchRelationshipRequest` | `WorldKbPatchRelationshipResponse` |
| Read World KB graph projection | `GET /v1/daemon/worlds/{world_id}/kb/graph?include_suggested=true` | — | `WorldKbGraphResponse` with `relationships: WorldKbRelationshipProjection[]` |

DTO naming follows the generated filename convention from `schemas/daemon-api/canvas/world-kb/world-kb-*.schema.json`: generated public symbols use the `WorldKb...` entity-prefix form (`WorldKbPatchRelationshipRequest`, `WorldKbPatchRelationshipResponse`, `WorldKbRelationshipInput`, `WorldKbRelationshipProjection`, `WorldKbRelationshipKind`). Schema `title` text may use a verb-prefix phrase for human readability, but public generated symbols are filename-derived.

**`needs_review` + `source` (extraction suggestions):** `WorldKbRelationshipProjection`
exposes `needs_review` (boolean) and `source` (`manual` | `extraction`). `source`
is read-only provenance — `manual` marks author-created rows, `extraction` marks
`nexus.llm.extract`-proposed suggestions. `needs_review` is the lightweight
curation gate: `GET .../kb/graph` defaults to excluding `needs_review = 1` rows
(confirmed graph); `?include_suggested=true` surfaces both confirmed and
suggested relationships and preserves the symmetric-reverse projection rule.
Promotion is clearing `needs_review` through the existing patch-relationship
`update` action (the `relationship` payload carries an optional `needs_review`
field; `false` confirms the suggestion). Omitting `needs_review` on update
preserves the existing flag so a routine edit does not accidentally confirm a
suggestion.

Relationship request semantics:

| Field / rule | Requirement |
| --- | --- |
| Path-authoritative `world_id` | The path segment is authoritative for World ownership and workspace scoping. Request bodies MUST NOT override it; source, target, and anchors must resolve within this World. |
| `action` | Required discriminator: `add`, `update`, or `remove`. |
| `relationship_id` | Server-assigned for `add`; required for `update` and `remove`. |
| `expected_version` | Required for `update` and `remove`; omitted or `0` for `add`. It is the row version observed on the last canonical read and compares against `kb_relationships.revision`. |
| Response `version` | Mutating success responses return the committed row version after persistence. Clients MUST update from the response or refetch before issuing another patch. |
| `relationship` payload | Required for `add` and `update`, omitted for `remove`. Contains `source_entity_id`, `target_entity_id`, `relation_type`, optional `custom_label`, `symmetric`, optional `confidence`, optional `source_anchor_ids`, optional `metadata`, and optional `needs_review` (`false` promotes/confirm a suggestion; omit to preserve). |

Conflict and validation errors:

| HTTP status | DTO | Rule |
| --- | --- | --- |
| `409` | `WorldKbConflictError` | Returned before mutation when `expected_version` is stale. Details include `current_version`, `relationship_id`, `conflicting_path`, and `recovery_hint`. |
| `422` | `WorldKbValidationError` | Returned for domain-rule failures such as self-loop, invalid relation type/custom label, cross-World source/target, invalid source anchor ids, out-of-range confidence, or missing relationship payload for add/update. Details carry `validation_summary.errors[]` / `warnings[]`. |

Graph read projection rule: `kb_relationships` stores one directed row. When `symmetric=true`, the graph response emits both the stored direction and a derived reverse projection with the same `relationship_id` and `projection_direction = "symmetric_reverse"`. The reverse projection is read-side only; implementations MUST NOT create a second storage row for the reverse edge.

---

### 8. Handler/schema drift closure

Handlers that serve schema-promoted Daemon API routes MUST emit `generated::daemon_api::*` response shapes or structurally equivalent types verified by `schema_drift_detection.rs` in `CheckMode::Strict`.

Future endpoint acceptance requires:

1. JSON Schema under `schemas/daemon-api/<resource>/` (or `daemon-api/common/` for shared envelopes).
2. Codegen output committed for Rust and TypeScript.
3. Handler response body aligned to generated Rust DTOs.
4. Strict drift detection coverage.
5. README inventory updated under the affected schema subtree.

---

### 9. Evidence and decision IDs

A cross-resource Daemon API surface audit identified:

- F-P1: Works uses offset/limit while peers use cursor pagination.
- F-P2: Findings list endpoint lacks a response schema.
- F-P3: List array keys differ across resources.
- F-E1: No standardized error envelope.
- F-F1: Sort parameters are not standardized.

F-P1, F-P2, and F-E1 are closed; F-P3 and F-F1 are carried as the conventions in §4 and §5.

---

### 10. Daemon port discovery

Daemon API clients that connect over loopback HTTP use a **resolved daemon base URL**, not a schema-defined discovery endpoint.

The desktop-shell convention:

1. Default port is `8420` (`DESKTOP_SERVICE_PORT` in `apps/desktop-electron/src/env.ts`).
2. `NEXUS_DAEMON_PORT` may override the default when the client/launcher environment provides it.
3. The desktop launcher passes the resolved port explicitly to the standalone TypeScript service (`apps/nexus-service`) it hosts for browser/Electron, so launch configuration and environment cannot diverge. There is no CLI daemon command — `/v1/daemon/*` is retained wire vocabulary, not a live daemon process (root `STRATEGY.md`).
4. Readiness is confirmed by:
   ```text
   GET http://127.0.0.1:<resolved_port>/v1/daemon/runtime/health
   ```
   (NOT stdout parsing — rationale in the historical host record [daemon-runtime.md](../../../.agents/adr/archived/architecture/2026-09-21-daemon-runtime.md) §12.2).
5. Clients MUST treat health-probe failure as transport/lifecycle failure, not as a schema mismatch.
6. **No dynamic port handshake endpoint or daemon-lifecycle Daemon API schema is introduced** (`wire_contracts_changed: false`).

If dynamic port allocation is introduced, it must define a separate launcher-to-app handshake contract **before** adding any Daemon API schema.

---

### 11. Findings PATCH route (non-OCC resource PATCH)

The findings PATCH route (`PATCH /v1/daemon/works/{work_id}/findings/{finding_id}`) is a **non-OCC resource PATCH** — last-writer-wins, no `revision`/`version` field, no conflict detection. It is consumed by the findings-remediation UI surface (Control-Room table → full triage authoring surface).

#### 11.1 Route

```text
PATCH /v1/daemon/works/{work_id}/findings/{finding_id}
```

Request body: `UpdateFindingRequest` (7 optional fields — `severity`, `status`, `title`, `description`, `target_executor`, `kind`, `rule_suggestion`). All fields optional; absent fields are not patched.

Response: `FindingDetailResponse` (the canonical finding DTO, same shape as `GET` detail).

Error codes:

| HTTP | Code | Condition |
|------|------|-----------|
| 422 | `invalid_transition` | Status transition violates the 6-state lifecycle adjacency (e.g. `resolved → open`, `duplicate → anything`, self-loop). |
| 422 | `invalid_input` | Patched enum value is not a member of its allowed set (e.g. unknown status/severity/target_executor). |
| 404 | `not_found` | Finding or Work not found for the active creator. |

#### 11.2 OCC / conflict policy

**Last-writer-wins.** The findings table has no `revision`/`version`/`expected_version` column or field. The UPDATE is a simple `WHERE creator_id = ? AND finding_id = ?` with no compare-and-swap predicate (`crates/nexus-local-db/src/findings.rs:1037-1039`).

This is intentional and distinct from the canvas OCC surfaces (§7): the canvas surfaces (Strategy/Outline/Timeline/World KB) have concurrent-author conflict scenarios because the author and AI orchestration both write to the same graph; findings triage is single-author (the author triages their own findings — the producer creates, the author triages, no concurrent-author conflict). No conflict modal is needed for the findings PATCH.

The transition-guard read-before-write (`enforce_status_transition`, `findings.rs:863-895`) is best-effort under SQLite's serialized writer. A stronger atomic CAS was identified as an upgrade path (`findings.rs:851-856` doc comment) but has not been implemented.

#### 11.3 Relationship to canvas OCC convention

The findings PATCH does **not** follow the structured canvas patch convention in §7. Specifically:

- **No `base_revision`/`expected_version`** — the route has no revision field and no OCC predicate.
- **No `new_revision`/`version` in response** — `FindingDetailResponse` has no revision field.
- **No 409 Conflict** — the route returns 422 for transition/enum errors, 404 for not-found, but never 409.
- **No `validation_summary` or `side_effects`** — the response is the canonical `FindingDetailResponse` DTO.

This is the correct shape for a simple CRUD PATCH on a non-OCC resource. Future resources that need row-level OCC should follow the §7 canvas convention; resources that don't should follow this findings pattern.

#### 11.4 Contract status

- **Schema on disk**: `schemas/daemon-api/findings/update-finding-request.schema.json`.
- **Codegen**: `UpdateFindingRequest` + `CreateFindingRequest` are fully codegen'd into both Rust and TypeScript and barrel-exported by `@42ch/nexus-contracts` (confirmed `generated/index.ts:66,71`).
- **Handler**: the findings PATCH is served today by `apps/nexus-service` (`src/knowledge.ts` findings routes) over the `nexus-core-node` `update_finding` projection (`src/domain.rs`).
- **DAO enforcement**: `update_finding` in `crates/nexus-local-db/src/findings.rs:927-1042` (enum validation + transition enforcement + dynamic SET clause builder).
- **`wire_contracts_changed`**: `FALSE` — the route, schema, codegen, and handler are unchanged; only consumer-side consumption is additive.
- **Spec cross-reference**: [findings-lifecycle.md](../contracts/findings-lifecycle.md) — the 6-state lifecycle, `target_executor` routing, and UI remediation surface.

### 12. Compute registry and KB state read routes

Two read-only surfaces join the Daemon API inventory:

#### 12.1 Compute module registry

| Use | Route | Response DTO |
| --- | --- | --- |
| List installed compute modules | `GET /v1/daemon/compute/modules` | `ListModulesResponse` |
| Read a module's full manifest | `GET /v1/daemon/compute/modules/{module_id}` | `ModuleDetail` |

Both endpoints reuse the existing `manifest.json` shape from
[compute-module-abi.md](../compute/compute-module-abi.md) §7; they do not introduce a
parallel module DTO. `ListModulesResponse` follows the §2 cursor-list convention
(`items`, `has_more`).

#### 12.2 Computable KnowledgeEntry state read

| Use | Route | Response DTO |
| --- | --- | --- |
| Read a computable KnowledgeEntry's runtime state | `GET /v1/daemon/worlds/{world_id}/kb/key-blocks/{key_block_id}/state` | `WorldKbKeyBlockStateResponse` |

Response semantics:

- `state`: the block's `body.state` when `is_computable` is true; otherwise `null`.
- `is_computable`: mirrors `body.computable`.
- `version`: the row's OCC revision (`kb_key_blocks.revision`, normalized to `0` when NULL).

This route is intentionally read-only and distinct from the World KB canvas
patch routes in §7.5; it gives clients a focused, cacheable state dump without
a full graph projection.

#### 12.3 Compute direct lane and World timeline events routes

The **direct Control Room compute lane** provides invoke/accept/discard of
installed WASM compute modules against owned Worlds over HTTP, plus a
per-World timeline-events read. These routes are mounted in tier-2 (behind
`checkApiKey` + `withPrincipal` (active-principal resolution), like the timeline/compute
surfaces) and are schema-backed by `schemas/daemon-api/compute/` (run wire
contracts; `@42ch/nexus-contracts` 0.25.0 → 0.26.0) and
`schemas/daemon-api/timeline/`.

| Use | Route | Response DTO |
| --- | --- | --- |
| Invoke a module on an owned World (direct lane) | `POST /v1/daemon/compute/run` | `RunResponse` |
| Accept a succeeded Run (atomic apply of its proposals) | `POST /v1/daemon/compute/runs/{run_id}/accept` | `RunAcceptResponse` |
| Discard a succeeded Run (no World writes) | `POST /v1/daemon/compute/runs/{run_id}/discard` | `{ "run_id", "status": "discarded" }` (inline) |
| Read a Run's full detail (proposals / error / invocation params) | `GET /v1/daemon/compute/runs/{run_id}` | `RunDetail` |
| List Runs (cursor-paginated; filters `world_id` / `module_id` / `status`) | `GET /v1/daemon/compute/runs` | `RunListResponse` (`items`, `has_more`, `next_cursor`) |
| Clear history — delete terminal Runs for an owned World | `DELETE /v1/daemon/compute/runs?world_id=&status=` | `{ "deleted": number }` (inline) |
| Read a World's timeline events (cursor-paginated; filters `branch_id` / `status` / `event_type`) | `GET /v1/daemon/worlds/{world_id}/timeline/events` | `ListTimelineEventsResponse` (`items`, `has_more`, `next_cursor`) |

**Run lifecycle:** `running → succeeded | failed`; a succeeded Run stays
**needs-review** until the author explicitly `Accept`s (→ `applied`) or
`Discard`s (→ `discarded`). The direct lane **never auto-applies** — Accept is
one atomic transaction that applies the Run's proposals (state deltas, new
knowledge, timeline events together) and stamps **canon** `compute_result`
events with `extensions.nexus.compute` provenance
(`{"compute": {"module_id", "module_version", "run_id", "source_kind":
"direct_invoke"}}`); see `compute-module-abi.md` §5.5 for the apply order.
Failed and discarded Runs never produce Timeline events on the direct lane —
the Timeline stays narrative truth, not an ops log.

**Clear history (`DELETE`):** `world_id` is required (per-World scope — never
a world-wide purge) and the optional `status` filter is limited to terminal
states `applied | discarded | failed`; `running` and `succeeded` (needs-review)
rows are never deleted. The response is the schema-less inline `{ "deleted":
number }` count (trivial-shape precedent — no contract bump).

**Error-code family (compute direct lane)** — all errors use the canonical §3
envelope:

| HTTP | Code | Condition |
|------|------|-----------|
| 403 | `forbidden` | World not owned (all run routes + DELETE) |
| 404 | `not_found` | Module or Run not found |
| 409 | `conflict` | Run already `applied` / `discarded` (accept/discard) |
| 422 | `invalid_input` | Input-validation family: ComputeInput build failures (no computable entries, referenced entry missing / cross-World), manifest/entry validation with per-entry detail (`details.invalid_entries`: entry id + reason), unknown or other-World branch, DELETE missing scope or non-terminal status, unknown `timeline_event_ids_to_accept` |
| 422 | `invalid_state` | Accept on a Run not in `succeeded` |
| 422 | `compute_fuel_exhausted` / `compute_wall_time_exceeded` / `compute_memory_cap_exceeded` / `compute_module_trapped` / `compute_module_error` | Sandbox / module failures — honest to the caller |
| 500 | `internal` | Database / host / serialization failures |

Sandbox, validation, and build failures persist the Run row as `failed` with
the same error code — never a silent skip of invalid entries, never a
misleading 500.

### 13. World structured-rule lifecycle

**Normative target (implementation pending).**
The Rust `CoreService` is the lifecycle and ownership authority; the
standalone TS service and native bridge translate requests only.

| Surface | Contract |
| --- | --- |
| `POST /v1/daemon/worlds/{world_id}/rules` | Create accepts `draft`, `active`, `deprecated`, default `active`; rejects `archived` with `invalid_input`, `details.field=status`. |
| `PATCH /v1/daemon/worlds/{world_id}/rules/{rule_id}` | Write vocabulary adds `archived`. From a non-archived row, archiving retains id, content, extensions, ownership and created_at and refreshes updated_at. Archived accepts only `{ "status": "archived" }`; any other supplied member or status exit is refused. No restore or DELETE route. |
| `GET /v1/daemon/worlds/{world_id}/rules?include_archived=true` | `include_archived` is optional; absent or `false` omits only archived, `true` includes it. Values are exactly `true`/`false`; invalid values, duplicate keys and unknown query keys produce the existing 400 field-level `invalid_input` envelope. |

World/principal admission and addressed-rule World filtering precede core
lifecycle/semantic validation, preserving foreign/unknown-rule non-disclosure. Archived writes
are rejected with the existing 400 `invalid_input` field envelope, not a
synthetic success. Empty PATCH still names `patch`; status exit names
`status`; other supplied members name the first such field in the existing
request-field order. Supplied empty objects/arrays or explicit nulls cannot
be silently discarded to turn a mixed PATCH into an archive-only repeat.
The guard and update must share one serialized storage decision so a
concurrent edit cannot resurrect or alter a tombstone.

Default visibility is decided once in `CoreService::list_world_rules`.
Storage executes the caller-selected exclusion **before** `ORDER BY
canonical_name ASC, rule_id ASC LIMIT 501`; SQL NULL/unknown read statuses
remain visible. `truncated` means more than 500 selected rows, not more than
500 total rows. Inclusion does not alter active-only evaluation. The web
rules panel inherits omission without adding an archived-browsing control.

#### Schema and generated-contract ownership

The current create/update `status` carriers in
`schemas/daemon-api/worlds/world-rule-{create,update}-request.schema.json`
are strings, **not enums**; value validation remains core-owned to preserve
field-level errors. The list/single-response status is nullable open string.
Update the create description to explicitly reject archived, PATCH
description to include its terminal transition, and list/single-response
descriptions to document archived and selected-set cap semantics. Do not
close the read vocabulary or introduce schema enums.

The native/core list input is `include_archived: bool`; TS uses
`includeArchived?: boolean` with omitted → false. The existing
`schemas/core/core-service-operations.schema.json` `listWorldRules`
operation gains the optional boolean `includeArchived` argument after
`worldId`, generating the service client signature. This primitive does
not need a second handwritten query DTO or a new query schema. Existing
response DTO shapes and schema_version remain unchanged. Schema edits
and all generated Rust/TS artifacts land together through the checked-in
codegen pipeline.

The generated PATCH DTO alone currently collapses absent/empty constraint
maps and absent/null optional members. Preserve the supplied-member set
alongside that DTO at the core boundary: native decoding captures JSON
object keys before typed decoding; direct CLI leaves supply the fields
they authored. This is internal presence metadata, not a second wire DTO
or a second value validator. Core combines supplied keys with nonempty typed
members so inconsistent metadata cannot authorize an archived edit. It applies
the terminal guard after scoped lookup; ordinary non-archived PATCH replacement
semantics remain intact.

## Invariants

The normative constraints for this surface are stated in §Current state; a change must not break them.

## Where it lives

- `schemas/daemon-api/`
- `apps/nexus-service`
- `schemas/daemon-api/<resource>/`
- `schemas/daemon-api/common/error-response.schema.json`
- `schemas/core/core-error.schema.json`
- `crates/nexus-core/src/outline.rs::apply_chapter_patch`
- `schemas/daemon-api/canvas/world-kb/world-kb-*.schema.json`
- `crates/nexus-local-db/src/findings.rs`
- `schemas/daemon-api/findings/update-finding-request.schema.json`
- `schemas/daemon-api/compute/`

## Change obligations

Any change that alters the behavior, paths, contracts, or commands described in §Current state updates this page in the same PR.
