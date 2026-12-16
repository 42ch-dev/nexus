# Daemon API — Canvas Outline and Timeline Schemas

JSON Schemas for the Canvas Outline + Timeline read model and patch routes (V1.72) under `/v1/daemon/works/{work_id}`.

## Endpoints

| Endpoint | Schema files |
| --- | --- |
| Outline + Timeline read model | `work-outline.schema.json` |
| `POST /v1/daemon/works/{work_id}/outline/patch` | `outline-patch-structure-request.schema.json`, `outline-patch-response.schema.json` |
| `POST /v1/daemon/works/{work_id}/chapters/{chapter_id}/patch` | `outline-patch-chapter-request.schema.json`, `outline-patch-chapter-set.schema.json`, `outline-patch-response.schema.json` |
| `POST /v1/daemon/works/{work_id}/timeline/patch` | `timeline-patch-event-request.schema.json`, `outline-patch-response.schema.json` |

## Error details

| File | Role |
| --- | --- |
| `outline-conflict-error.schema.json` | Structured 409 detail placed in `ErrorResponse.details` when `base_revision` is stale. |
| `outline-validation-error.schema.json` | Structured 422 detail placed in `ErrorResponse.details` when domain validation fails. |

## Related

- **Consumer:** `@42ch/nexus-contracts` (npm) — generated TypeScript types
- **Sibling canvas schemas:** [`../strategy/README.md`](../strategy/README.md) and [`../world-kb/README.md`](../world-kb/README.md)
- **Layout spec:** [schemas-directory-layout.md](../../../../docs/specs/architecture/schemas-directory-layout.md)
