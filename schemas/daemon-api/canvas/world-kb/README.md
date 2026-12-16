# Daemon API — Canvas World KB Schemas

JSON Schemas for the World KB canvas graph, candidate promotion and patch routes (V1.73/V1.74; key-block state V1.114 P2) under `/v1/daemon/worlds/{world_id}/kb/*`.

## Endpoints

| Endpoint | Schema files |
| --- | --- |
| `GET /v1/daemon/worlds/{world_id}/kb/graph` | `world-kb-graph-response.schema.json`, `world-kb-entity-projection.schema.json`, `world-kb-source-anchor-projection.schema.json` |
| `POST /v1/daemon/worlds/{world_id}/kb/patch-entity` | `world-kb-patch-entity-request.schema.json`, `world-kb-entity-patch.schema.json`, `world-kb-patch-entity-response.schema.json` |
| `POST /v1/daemon/worlds/{world_id}/kb/patch-relationship` | `world-kb-patch-relationship-request.schema.json`, `world-kb-relationship-input.schema.json`, `world-kb-relationship-kind.schema.json`, `world-kb-patch-relationship-response.schema.json`, `world-kb-relationship-projection.schema.json` |
| `GET /v1/daemon/worlds/{world_id}/kb/candidates` | `world-kb-candidates-response.schema.json`, `world-kb-candidate-projection.schema.json` |
| `POST /v1/daemon/worlds/{world_id}/kb/promote-candidate` | `world-kb-promote-candidate-request.schema.json`, `world-kb-promote-candidate-response.schema.json`, `world-kb-extract-job-projection.schema.json` |
| `GET /v1/daemon/worlds/{world_id}/kb/key-blocks/{key_block_id}/state` | `world-kb-key-block-state-response.schema.json` |

## Error details

| File | Role |
| --- | --- |
| `world-kb-conflict-error.schema.json` | Structured 409 detail placed in `ErrorResponse.details` when `expected_version` is stale. |
| `world-kb-validation-error.schema.json` | Structured 422 detail placed in `ErrorResponse.details` when domain-rule validation fails. |

## Related

- **Consumer:** `@42ch/nexus-contracts` (npm) — generated TypeScript types
- **Sibling canvas schemas:** [`../outline/README.md`](../outline/README.md) and [`../strategy/README.md`](../strategy/README.md)
- **Layout spec:** [schemas-directory-layout.md](../../../../docs/specs/architecture/schemas-directory-layout.md)
