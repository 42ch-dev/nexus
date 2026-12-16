# Daemon API — Check Schemas

JSON Schemas for the retired `POST /v1/daemon/check` route — run `spoke orchestrate_check` over an owned World (V1.148 P2). `apps/nexus-service` does not register this route today; the schema files are retained in this tree for contract history.

## Schemas

| File | Role |
| --- | --- |
| `check-request.schema.json` | Request body for `POST /v1/daemon/check` (contract history; route not served). |
| `check-response.schema.json` | Response mirroring the spoke `CheckResponse` wire contract 1:1 (contract history; route not served). |

## Related

- **Consumer:** `@42ch/nexus-contracts` (npm) — generated TypeScript types
- **Layout spec:** [schemas-directory-layout.md](../../../docs/specs/architecture/schemas-directory-layout.md)
