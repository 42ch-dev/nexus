# Daemon API — Reading Schemas

JSON Schemas for the reading progress and annotation routes under `/v1/daemon/reading`.

## Endpoints

| Endpoint | Schema files |
| --- | --- |
| `GET /v1/daemon/reading/progress` | `reading-progress-query.schema.json`, `reading-progress-response.schema.json` |
| `PUT /v1/daemon/reading/progress` | `reading-progress-request.schema.json`, `reading-progress-response.schema.json` |
| `POST /v1/daemon/reading/annotations` | `reading-annotation-create-request.schema.json`, `reading-annotation.schema.json` |
| `GET /v1/daemon/reading/annotations` | `reading-annotation-list-query.schema.json`, `reading-annotation-list-response.schema.json`, `reading-annotation.schema.json` |
| `PATCH /v1/daemon/reading/annotations/{annotation_id}` | `reading-annotation-patch-request.schema.json`, `reading-annotation.schema.json` |

Annotation requests are anchored by character offsets into the chapter body plain text; creator scope is inferred from the active session.

## Related

- **Consumer:** `@42ch/nexus-contracts` (npm) — generated TypeScript types
- **Layout spec:** [schemas-directory-layout.md](../../../docs/specs/architecture/schemas-directory-layout.md)
