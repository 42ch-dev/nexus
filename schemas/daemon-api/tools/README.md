# Daemon API — Tool Bridge Schemas

JSON Schemas for the dispatchable spine tool catalog (AR-68 #7).

## Endpoints

| Endpoint | Schema files |
| --- | --- |
| `GET /v1/daemon/tools` | `catalog-response.schema.json`, `catalog-tool.schema.json` |

`catalog-tool.schema.json` covers static `nexus.*` rows, admitted user capabilities and `PeerToolTable` entries.

## Related

- **Consumer:** `@42ch/nexus-contracts` (npm) — generated TypeScript types
- **Layout spec:** [schemas-directory-layout.md](../../../docs/specs/architecture/schemas-directory-layout.md)
