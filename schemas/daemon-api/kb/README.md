# Daemon API — KB Pack Schemas

JSON Schemas for Narrative Knowledge Pack export/import (V1.152 P0 DF-77) and shared cursor pagination metadata.

## Endpoints

| Endpoint | Schema files |
| --- | --- |
| `POST /v1/daemon/worlds/:world_id/kb/pack/export` | `pack-export-request.schema.json`, `pack-export-response.schema.json` |
| `POST /v1/daemon/worlds/:world_id/kb/pack/import` | `pack-import-request.schema.json`, `pack-import-response.schema.json` |

## Shared

| File | Title | Role |
| --- | --- | --- |
| `pagination-info.schema.json` | `Nexus PaginationInfo` | Cursor-based pagination metadata (`limit`, `next_cursor`, `has_more`), `$ref`-shared by cursor-paginated Daemon API list responses. |

## Related

- **Consumer:** `@42ch/nexus-contracts` (npm) — generated TypeScript types
- **Pagination note:** [`../common/README.md`](../common/README.md)
- **Layout spec:** [schemas-directory-layout.md](../../../docs/specs/architecture/schemas-directory-layout.md)
