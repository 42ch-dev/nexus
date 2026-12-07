# Chapter Content Daemon API

## Scope

Chapter list/detail, outline read, structure PATCH, and body read-only Daemon API contracts under `/v1/daemon/works/{work_id}/chapters/

## Current state

| Attribute | Value |
| --- | --- |
| **Status** | Shipped — chapter content surface; whole-document outline PUT route is retired in favor of the canvas patch route |
| **Document class** | Feature line |
| **Scope** | Chapter list/detail, outline read, structure PATCH, and body read-only Daemon API contracts under `/v1/daemon/works/{work_id}/chapters/*` |
| **Coordinates with** | [daemon-api-surface-conventions.md](daemon-api-surface-conventions.md), [schemas-directory-layout.md](../architecture/schemas-directory-layout.md), repo-root [`DESIGN.md`](../../../DESIGN.md) |
| **Implementation owner** | `crates/nexus-core/src/content.rs` (chapter content/metadata service) + `crates/nexus-core/src/outline.rs` (outline/structure operations), exposed through `crates/nexus-core-node/src/domain.rs`; metadata persistence: `crates/nexus-local-db/src/work_chapters.rs`. Web UI consumes only through `NexusClient`. |

---

### 1. Purpose and boundary

This surface exposes the existing `work_chapters` metadata and file-backed
chapter content to the bundled local Web UI so authors can plan and restructure
a Work without turning the browser SPA into a manuscript co-writer.

Route and schema names in this document are current. Conditional “P0” wording
inside DTO/implementation discussions does not override the shipped source or
schema tree.

The surface is intentionally split:

- **Structure and outline are writable.**
- **Body markdown is read-only** — the AI owns prose writing via orchestration through the host-tool path; there is **no manual body editor** (Nexus is an AI-autonomous executor; see [canvas-strategy-surface.md](../surfaces/canvas-strategy-surface.md)). Any future human body interaction is a canvas concern (structured/node-granular, no-raw-file-editing), not a per-chapter manual write route.
- All routes stay under the Daemon API and are consumed through the frontend `NexusClient` interface; no browser-only filesystem assumptions are part of the contract.

### 2. Existing implementation facts this contract builds on

- `work_chapters` is the chapter metadata SSOT: `chapter`, `volume`, `slug`, `planned_word_count`, `actual_word_count`, `status`, `outline_path`, `body_path`, `created_at`, `updated_at`.
- Reconcile diff computation loads all chapter metadata for a Work in one query, keyed by `(volume, chapter)`. It reads and retains only each chapter's closed frontmatter block for parsing, then streams the remaining bytes through a fixed-size UTF-8 validation buffer. Body text is never retained or decoded; invalid UTF-8 anywhere still skips the chapter, preserving dry-run/apply parity and legacy skip behavior. Unclosed or opening-less blocks are read to EOF so their existing skip and word-count decisions remain unchanged.
- `seed_chapters` initializes `outline_path` as `Works/{work_ref}/Outlines/chapters/chNN-outline.md` and `body_path` as `Works/{work_ref}/Stories/chNN-{slug}.md`.
- `work_chapters::update_paths` and `update_status` update DB metadata with `updated_at`.
- P0 reuses `nexus_core::outline::persist_chapter_outline_content`, which already writes per-chapter outline prose through `nexus_core::content::atomic_write_text` (sibling temp file, flush, atomic rename, and best-effort temp cleanup on failure).
- `crates/nexus-core/src/content.rs` owns the body-read guard: `chapter_body` reads the DB-sourced `body_path` through `read_guarded_file` and `resolve_guarded_path_async` / `resolve_guarded_path`, canonicalizing under the workspace root and failing closed when the resolved path escapes it.

### 3. Endpoint summary

All endpoints use the Daemon API error convention: non-2xx responses are emitted as the daemon error wire envelope with `error` shaped by `schemas/daemon-api/common/error-response.schema.json`.

| Method | Path | Purpose | Mutates file | Mutates DB |
| --- | --- | --- | --- | --- |
| `GET` | `/v1/daemon/works/{work_id}/chapters` | Cursor-paginated chapter summaries | No | No |
| `GET` | `/v1/daemon/works/{work_id}/chapters/{n}` | Chapter detail including paths | No | No |
| `GET` | `/v1/daemon/works/{work_id}/chapters/{n}/outline` | Read outline markdown | No | No |
| `PATCH` | `/v1/daemon/works/{work_id}/chapters/{n}` | Structure metadata update | No | Yes |
| `GET` | `/v1/daemon/works/{work_id}/chapters/{n}/body` | Read body markdown | No | No |

`{n}` is the chapter number within a volume. Detail/content/patch routes MUST support `volume` as an optional query parameter; when omitted it defaults to `1` to preserve single-volume behavior.

### 4. Common query and DTO rules

#### 4.1 Chapter identity

`ChapterIdentity` is represented inline in request paths and DTOs:

| Field | Type | Required | Rule |
| --- | --- | --- | --- |
| `work_id` | string | yes | Owning Work ID from the path. |
| `chapter` | integer | yes | Positive chapter number. |
| `volume` | integer | yes in responses | Positive volume number; default `1` when omitted by clients. |

#### 4.2 Chapter status enum

The chapter status vocabulary is:

```text
not_started | outlined | draft | finalized | published
```

Unknown status values from legacy rows SHOULD be passed through in read DTOs only if already present in DB, but write validation MUST reject values outside the enum.

#### 4.3 Chapter summary DTO

`ChapterSummary` is the list-row shape for `GET /chapters`:

| Field | Type | Required | Source / rule |
| --- | --- | --- | --- |
| `work_id` | string | yes | DB row. |
| `chapter` | integer | yes | DB row. |
| `volume` | integer | yes | DB row; default `1` if stored null by older data. |
| `title` | string or null | no | Human title if materialized by P0; otherwise clients may derive display text from `slug`/chapter number. |
| `slug` | string or null | no | DB row. |
| `planned_word_count` | integer | yes | DB row. |
| `actual_word_count` | integer or null | no | DB row. |
| `status` | chapter status | yes | DB row. |
| `outline_path` | string or null | no | Relative path from DB; UI may show/copy only after path guard has allowed reads/writes. |
| `body_path` | string or null | no | Relative path from DB; body remains read-only. |
| `created_at` | string date-time | yes | DB row. |
| `updated_at` | string date-time | yes | DB row. |

If P0 decides not to add a `title` column to `work_chapters` in V1.65, `title` MUST remain optional/null in the DTO and structure PATCH MUST reject title writes with a clear `chapter_title_unsupported` error or store title in the agreed metadata field before exposing the write.

#### 4.4 Chapter detail DTO

`ChapterDetail` includes all `ChapterSummary` fields plus content metadata:

| Field | Type | Required | Rule |
| --- | --- | --- | --- |
| `can_edit_outline` | boolean | yes | True for existing chapter rows with an in-bounds outline path or initializable outline path. |
| `can_edit_structure` | boolean | yes | False only if Work/chapter policy blocks all structural edits. |
| `body_read_only` | boolean | yes | Always `true`. |
| `protection` | object | yes | See finalized/published policy below. |

Suggested `protection` shape:

```json
{
  "level": "none | confirm_structure_edit | hard_block_delete",
  "reason": "Chapter is finalized; structural edits require confirmation."
}
```

### 5. Endpoint contracts

#### 5.1 `GET /v1/daemon/works/{work_id}/chapters`

Query:

| Parameter | Type | Default | Rule |
| --- | --- | --- | --- |
| `cursor` | string | absent | Opaque cursor; clients MUST NOT parse. |
| `limit` | integer | `50` | Handler-bounded. |
| `status` | chapter status | absent | Optional filter for table filtering. |

Response schema: `schemas/daemon-api/works/chapters/list-chapters-response.schema.json`.

```json
{
  "items": [
    {
      "work_id": "wrk_...",
      "chapter": 1,
      "volume": 1,
      "title": null,
      "slug": "ch01",
      "planned_word_count": 4000,
      "actual_word_count": null,
      "status": "not_started",
      "outline_path": "Works/WRK/Outlines/chapters/ch01-outline.md",
      "body_path": "Works/WRK/Stories/ch01-ch01.md",
      "created_at": "2026-06-25T00:00:00Z",
      "updated_at": "2026-06-25T00:00:00Z"
    }
  ],
  "pagination": {
    "limit": 50,
    "next_cursor": null,
    "has_more": false
  }
}
```

Rules:

- New list endpoint MUST use `items` + `pagination` from day one; do not introduce a `chapters` array key.
- Ordering defaults to `volume ASC, chapter ASC`.
- This endpoint does not read markdown files.

#### 5.2 `GET /v1/daemon/works/{work_id}/chapters/{n}`

Query:

| Parameter | Type | Default | Rule |
| --- | --- | --- | --- |
| `volume` | integer | `1` | Positive volume number. |

Response schema: `schemas/daemon-api/works/chapters/chapter-detail.schema.json`.

Returns `ChapterDetail`.

Rules:

- Verifies the Work belongs to the active creator before returning chapter data.
- Returns `work_not_found`/`chapter_not_found` style errors using the shared `ErrorResponse` convention.
- Does not read outline/body content; path strings are metadata only.

#### 5.3 `GET /v1/daemon/works/{work_id}/chapters/{n}/outline`

Query:

| Parameter | Type | Default | Rule |
| --- | --- | --- | --- |
| `volume` | integer | `1` | Positive volume number. |

Response schema: `schemas/daemon-api/works/chapters/chapter-outline.schema.json`.

```json
{
  "work_id": "wrk_...",
  "chapter": 1,
  "volume": 1,
  "outline_path": "Works/WRK/Outlines/chapters/ch01-outline.md",
  "content": "# Chapter 1\n\n- Beat...\n",
  "updated_at": "2026-06-25T00:00:00Z"
}
```

Rules:

- `outline_path` MUST be DB-sourced. If absent and P0 chooses to initialize a canonical outline path on read, the DB update must be explicit and documented; otherwise return `chapter_outline_not_found` with remediation.
- Before reading, resolve the path inside the workspace root and apply the W-002 path guard described in §7.
- Missing but in-bounds files return a typed file-read/not-found error; path traversal returns validation failure.

#### 5.4 `PATCH /v1/daemon/works/{work_id}/chapters/{n}`

Query:

| Parameter | Type | Default | Rule |
| --- | --- | --- | --- |
| `volume` | integer | `1` | Positive current volume. |

Request schema: `schemas/daemon-api/works/chapters/patch-chapter-request.schema.json`.

```json
{
  "title": "The Third Layer",
  "slug": "the-third-layer",
  "planned_word_count": 4200,
  "volume": 1,
  "status": "outlined",
  "confirm_structural_edit": false,
  "transition_reason": "Outline reviewed"
}
```

Response: `ChapterDetail`.

Writable fields:

| Field | Type | Rule |
| --- | --- | --- |
| `title` | string or null | Optional in V1.65; only expose if storage exists. |
| `slug` | string | Slug-safe filename segment; changing it does not rename body/outline files in V1.65 unless P0 explicitly implements safe path migration. |
| `planned_word_count` | integer | Positive bounded integer. |
| `volume` | integer | Positive volume assignment; must preserve `(work_id, volume, chapter)` uniqueness. |
| `status` | chapter status | Only allowed automatic progression is `not_started → outlined`. |
| `confirm_structural_edit` | boolean | Required by UI when editing protected `finalized` chapters. |
| `transition_reason` | string | Required for explicit reverse/terminal transitions when P0 exposes them. |

Status rules:

- `not_started → outlined` is allowed through this PATCH.
- `outlined → draft → finalized → published` remain orchestration/review-owned unless a later explicit endpoint/action is designed.
- Reverse transitions (for example `draft → outlined` or `finalized → outlined`) MUST NOT happen implicitly as a side effect of metadata or outline edits. If P0 implements any reverse transition in V1.65, it must require an explicit action field and a reason; otherwise return `chapter_status_transition_invalid`.
- `published` is terminal for V1.65 UI editing; structural edits should be rejected unless a future publish-retraction design exists.

Protection rules:

- Deletion is not part of this V1.65 surface. If any delete route is later added, `finalized` and `published` chapters are hard-blocked.
- Structural edits to `finalized` chapters require `confirm_structural_edit: true`; without it return `chapter_structure_confirmation_required`.
- Structural edits to `published` chapters are hard-blocked in V1.65.
- Edits to `draft` chapters are allowed but should surface a warning in UI because the body may already exist.

#### 5.5 `GET /v1/daemon/works/{work_id}/chapters/{n}/body`

Query:

| Parameter | Type | Default | Rule |
| --- | --- | --- | --- |
| `volume` | integer | `1` | Positive volume number. |

Response schema: `schemas/daemon-api/works/chapters/chapter-body.schema.json`.

```json
{
  "work_id": "wrk_...",
  "chapter": 1,
  "volume": 1,
  "body_path": "Works/WRK/Stories/ch01-ch01.md",
  "content": "---\nstatus: draft\n---\n\nBody prose...\n",
  "frontmatter": {
    "status": "draft"
  },
  "read_only": true,
  "updated_at": "2026-06-25T00:00:00Z"
}
```

Rules:

- Body is read-only: no PUT/PATCH body route exists.
- `body_path` is DB-sourced and path-guarded exactly like outline reads.
- API may return raw markdown content plus parsed frontmatter metadata for UI rendering. If P0 does not parse frontmatter, `frontmatter` may be omitted from schema v1; the UI can parse client-side. The read-only flag remains required.

### 6. Work profile classification decision

`work_profile` addition to `CreateWorkRequest` and `PatchWorkRequest` is classified as **additive optional**.

Rationale:

1. It preserves existing UI behavior where omitted profile values let the daemon apply its default/profile inference.
2. It lets the Web UI select a profile explicitly without forcing every existing consumer to send the field.
3. It avoids a gratuitous breaking schema change even though the repository is pre-1.0 and could tolerate one.
4. It keeps the P0 backend change small: validate the field when present; default when absent.

Schema consequence: add `work_profile` as an optional property to both request schemas; do not add it to `required`. If P0 needs a DB invariant, enforce/default at persistence time rather than making the wire field required.

### 7. Path-guard specification

All outline/body file routes must treat DB paths as untrusted until resolved.

Algorithm:

1. Load `outline_path` or `body_path` from `work_chapters` after verifying active creator ownership of `work_id`.
2. Join the relative DB path to the daemon workspace root.
3. Canonicalize the workspace root.
4. For an existing target, canonicalize the target and require it to start with the canonical workspace root.
5. For a missing target that is expected to be creatable, canonicalize the nearest existing parent or normalize the joined path and require the resulting absolute path to remain under the workspace root. Do not allow `..` traversal to escape before creation.
6. Reject escape with a typed validation error; do not attempt to create parent directories outside the workspace.

This uses the W-002 defense-in-depth authority in `crates/nexus-core/src/content.rs` (`resolve_guarded_path` / `resolve_guarded_path_async`), including guarded resolution for outline writes where the target may not exist yet.

### 8. Host-agnostic frontend boundary

The Web UI must consume this surface through `NexusClient` methods such as:

```ts
listChapters(workId, query)
getChapter(workId, chapter, query)
getChapterOutline(workId, chapter, query)
patchChapter(workId, chapter, patch, query)
getChapterBody(workId, chapter, query)
```

The contract deliberately returns markdown strings and relative workspace paths; it does not require browser filesystem access. Browser-only APIs such as clipboard writes are UI affordances around `Copy path`, not transport semantics. The desktop host is Electron, which consumes this surface through the same `NexusClient` boundary; native `open with` / `reveal` affordances stay outside this API.

### 9. Schema placement

The current chapter contracts live under:

```text
schemas/daemon-api/works/chapters/
├── chapter-body.schema.json
├── chapter-content-query.schema.json
├── chapter-detail.schema.json
├── chapter-outline.schema.json
├── chapter-protection.schema.json
├── chapter-status.schema.json
├── chapter-summary.schema.json
├── list-chapters-query.schema.json
├── list-chapters-response.schema.json
└── patch-chapter-request.schema.json
```

## Invariants

The normative constraints for this surface are stated in §Current state; a change must not break them.

## Where it lives

- `crates/nexus-core/src/content.rs`
- `crates/nexus-core/src/outline.rs`
- `crates/nexus-core-node/src/domain.rs`
- `crates/nexus-local-db/src/work_chapters.rs`
- `schemas/daemon-api/common/error-response.schema.json`
- `schemas/daemon-api/works/chapters/list-chapters-response.schema.json`
- `schemas/daemon-api/works/chapters/chapter-detail.schema.json`
- `schemas/daemon-api/works/chapters/chapter-outline.schema.json`
- `schemas/daemon-api/works/chapters/patch-chapter-request.schema.json`
- `schemas/daemon-api/works/chapters/chapter-body.schema.json`

## Change obligations

Any change that alters the behavior, paths, contracts, or commands described in §Current state updates this page in the same PR.
