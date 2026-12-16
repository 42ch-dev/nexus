# Daemon API — Chapter Content Schemas

JSON Schemas for the chapter content and structure routes (V1.65 P0) under `/v1/daemon/works/{work_id}/chapters`.

## Endpoints

| Endpoint | Schema files |
| --- | --- |
| `GET /v1/daemon/works/{work_id}/chapters` | `list-chapters-query.schema.json`, `list-chapters-response.schema.json`, `chapter-summary.schema.json` |
| `GET /v1/daemon/works/{work_id}/chapters/{n}` | `chapter-detail.schema.json`, `chapter-content-query.schema.json` |
| `PATCH /v1/daemon/works/{work_id}/chapters/{n}` | `patch-chapter-request.schema.json`, `chapter-content-query.schema.json` |
| `GET /v1/daemon/works/{work_id}/chapters/{n}/outline` | `chapter-outline.schema.json`, `chapter-content-query.schema.json` |
| `GET /v1/daemon/works/{work_id}/chapters/{n}/body` | `chapter-body.schema.json`, `chapter-content-query.schema.json` |

## Shared enums

| File | Title | Role |
| --- | --- | --- |
| `chapter-protection.schema.json` | `Nexus ChapterProtection` | Protection level describing what UI actions are allowed for a chapter. |
| `chapter-status.schema.json` | `Nexus ChapterStatus` | Lifecycle status of a work chapter. |

## Related

- **Consumer:** `@42ch/nexus-contracts` (npm) — generated TypeScript types
- **Parent index:** [`../README.md`](../README.md)
- **Layout spec:** [schemas-directory-layout.md](../../../../docs/specs/architecture/schemas-directory-layout.md)
