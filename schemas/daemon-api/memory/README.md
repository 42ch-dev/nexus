# Daemon API — Memory Schemas

JSON Schemas for the memory pending-review, fragment, review and SOUL narrative routes under `/v1/daemon/memory`.

## Endpoints

| Endpoint | Schema files |
| --- | --- |
| `GET /v1/daemon/memory/pending-review/count` | `count-pending-reviews-query.schema.json`, `count-pending-reviews-response.schema.json` |
| `POST /v1/daemon/memory/pending-review` | `create-pending-review-request.schema.json`, `create-pending-review-response.schema.json` |
| `GET /v1/daemon/memory/pending-review` | `list-pending-reviews-query.schema.json`, `list-pending-reviews-response.schema.json`, `pending-review-info.schema.json` |
| `DELETE /v1/daemon/memory/pending-review/{id}` | `delete-pending-review-query.schema.json`, `delete-pending-review-response.schema.json` |
| `GET /v1/daemon/memory/fragments` | `list-memory-fragments-query.schema.json`, `list-memory-fragments-response.schema.json`, `memory-fragment-info.schema.json` |
| `POST /v1/daemon/memory/review` | `review-request.schema.json`, `review-response.schema.json` |
| `POST /v1/daemon/memory/soul/reflect` | `soul-narrative-request.schema.json`, `soul-narrative-response.schema.json` |

The paginated pending-review list response reuses the shared `PaginationInfo` from [`../kb/pagination-info.schema.json`](../kb/pagination-info.schema.json); the fragments list is unpaginated and returns up to `limit` rows.

## Related

- **Consumer:** `@42ch/nexus-contracts` (npm) — generated TypeScript types
- **Layout spec:** [schemas-directory-layout.md](../../../docs/specs/architecture/schemas-directory-layout.md)
