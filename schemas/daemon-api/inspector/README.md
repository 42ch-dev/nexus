# Daemon API — Inspector Schemas

JSON Schemas for the Moment Directive and Moment Inspector routes (V1.151 P0 DF-76).

## Endpoints

| Endpoint | Schema files |
| --- | --- |
| `POST /v1/daemon/moment-directive` | `moment-directive-request.schema.json`, `moment-directive-response.schema.json` |
| `POST /v1/daemon/inspector/moment` | `moment-inspect-request.schema.json`, `moment-inspect-response.schema.json` |

The response mirrors the enriched inspector packet emitted by `nexus-moment-context-assembly::inspector::build_inspector_packet`.

## Related

- **Consumer:** `@42ch/nexus-contracts` (npm) — generated TypeScript types
- **Layout spec:** [schemas-directory-layout.md](../../../docs/specs/architecture/schemas-directory-layout.md)
