# Daemon API — Findings CRUD Schemas

JSON Schemas for the **Quality Findings** daemon endpoints under `/v1/daemon/works/{work_id}/findings` and `/v1/daemon/findings/stale`. These are cross-language contracts consumed by future WebApp/Web-UI clients.

V1.63 P1 — promoted from inline handler DTOs in `apps/nexus-service/src/knowledge.ts`.

## Endpoints

| Endpoint | Schema files |
|----------|-------------|
| `POST /v1/daemon/works/{id}/findings` | `create-finding-request.schema.json` |
| `GET /v1/daemon/works/{id}/findings` | `list-findings-query.schema.json`, `list-findings-response.schema.json` (F-P2 V1.64, cursor pagination) |
| `GET/POST response` | `finding-detail-response.schema.json` |
| `PATCH /v1/daemon/works/{id}/findings/{fid}` | `update-finding-request.schema.json` |
| `GET /v1/daemon/works/{id}/findings/{fid}` | `finding-detail-response.schema.json` (also create/update response) |
| `PATCH /v1/daemon/findings/batch` | `batch-update-findings-request.schema.json`, `finding-batch-patch.schema.json`, `batch-update-findings-response.schema.json` |
| `GET /v1/daemon/findings/stale` | `stale-findings-response.schema.json` |

## Related

- **Consumer:** `@42ch/nexus-contracts` (npm) — generated TypeScript types
- **Layout spec:** `docs/specs/architecture/schemas-directory-layout.md`
