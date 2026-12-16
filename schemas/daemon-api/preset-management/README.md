# Daemon API — Preset Management Schemas

JSON Schemas for the **Preset Management** daemon endpoints under `/v1/daemon/presets`. These are cross-language contracts consumed by future WebApp/Web-UI clients.

V1.63 P3 — promoted from inline handler DTOs in `apps/nexus-service/src/presets.ts`.

**Scope:** Full CRUD surface (list, get, scaffold, update, validate, reload, delete). `DELETE /v1/daemon/presets/{id}` returns 204 with no response schema.

## Endpoints

| Endpoint | Schema files |
|----------|-------------|
| `GET /v1/daemon/presets` | `preset-summary.schema.json`, `list-presets-response.schema.json` |
| `GET /v1/daemon/presets/{id}` | `get-preset-response.schema.json` |
| `POST /v1/daemon/presets` | `scaffold-preset-request.schema.json`, `scaffold-preset-response.schema.json` |
| `PATCH /v1/daemon/presets/{id}` | `update-preset-request.schema.json`, `update-preset-response.schema.json` |
| `DELETE /v1/daemon/presets/{id}` | 204 (no response schema) |
| `POST /v1/daemon/presets:validate` | `validate-preset-request.schema.json`, `validate-preset-response.schema.json` |
| `POST /v1/daemon/presets/{id}:reload` | `reload-preset-response.schema.json` |

## Related

- **Consumer:** `@42ch/nexus-contracts` (npm) — generated TypeScript types
- **Handler:** `apps/nexus-service/src/presets.ts`
- **Compass:** v1.63 §1.1 Track C T13 (local record)
