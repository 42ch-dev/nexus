# Core — Findings Schemas

Core-lane findings contracts nested under `schemas/core/`.

## Files (1)

| File | Title | Role |
| --- | --- | --- |
| `findings-prune-response.schema.json` | `FindingsPruneResponse` | Response for `POST /v1/daemon/findings/prune` (V1.49 P3): `count` is rows deleted, or that would be deleted under `dry_run`. The PATCH tri-state stays in `update-finding-request`. |

## Related

- **Parent index:** [`../README.md`](../README.md)
- **Related daemon surface:** [`../../daemon-api/findings/README.md`](../../daemon-api/findings/README.md)
