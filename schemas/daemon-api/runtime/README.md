# Daemon API — Runtime Trust Schemas

JSON Schemas for the daemon runtime trust surface.

## Endpoints

| Endpoint | Schema files |
| --- | --- |
| `GET /v1/daemon/runtime/cert-fingerprint` | `cert-fingerprint-response.schema.json` — SHA-256 fingerprint of the daemon TLS certificate for TOFU pinning; no authentication required |

## Related

- **Consumer:** `@42ch/nexus-contracts` (npm) — generated TypeScript types
- **Layout spec:** [schemas-directory-layout.md](../../../docs/specs/architecture/schemas-directory-layout.md)
