# Daemon API — Worlds Schemas

JSON Schemas for World creation/forking, world-attached findings reads and structured World rules.

## Endpoints

| Endpoint | Schema files |
| --- | --- |
| `POST /v1/daemon/worlds` | `create-world-request.schema.json`, `create-world-response.schema.json` |
| `POST /v1/daemon/worlds/:world_id/forks` | `create-fork-request.schema.json`, `create-fork-response.schema.json` |
| `GET /v1/daemon/worlds/{world_id}/findings` | `world-findings-list-response.schema.json` |
| `GET /v1/daemon/worlds/{world_id}/rules` | `world-rules-list-response.schema.json`, `world-rule-response.schema.json` |
| `POST /v1/daemon/worlds/{world_id}/rules` | `world-rule-create-request.schema.json`, `world-rule-response.schema.json` |
| `PATCH /v1/daemon/worlds/{world_id}/rules/{rule_id}` | `world-rule-update-request.schema.json`, `world-rule-response.schema.json` |

## Related

- **Consumer:** `@42ch/nexus-contracts` (npm) — generated TypeScript types
- **Layout spec:** [schemas-directory-layout.md](../../../docs/specs/architecture/schemas-directory-layout.md)
