# Core — Narrative Schemas

Read DTOs for the narrative World surface under `/v1/daemon/narrative/worlds`.

## Endpoints

| Endpoint | Schema files |
| --- | --- |
| `GET /v1/daemon/narrative/worlds` | `narrative-worlds-list-response.schema.json` (empty list when no Worlds are seeded) |
| `GET /v1/daemon/narrative/worlds/{world_id}` | `narrative-world-response.schema.json` (404 for an unknown World id) |
| Read-model payload | `narrative-world-state.schema.json` — projection of one World; mirrors `nexus-narrative` serialized `WorldState` verbatim, never the stored row |

## Related

- **Parent index:** [`../README.md`](../README.md)
