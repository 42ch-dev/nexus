# Core — Work Pool and Inspiration Schemas

Work pool/inspiration and reconcile DTOs for the authoring-pool routes under `/v1/daemon/works/pool`.

## Endpoints

| Endpoint | Schema files |
| --- | --- |
| `GET /v1/daemon/works/pool` | `work-pool-list-query.schema.json`, `work-pool-list-response.schema.json`, `work-pool-entry.schema.json` |
| `POST /v1/daemon/works/pool` | `work-pool-set-active-request.schema.json` (durable pool-active Work selection) |
| `POST /v1/daemon/works/pool/archive` | `work-pool-archive-request.schema.json` |
| `POST /v1/daemon/works/pool/promote` | `work-pool-promote-request.schema.json` |
| `GET /v1/daemon/works/pool/inspiration` | `work-inspiration-list-query.schema.json`, `work-inspiration-list-response.schema.json`, `work-inspiration-item.schema.json` |
| `POST /v1/daemon/works/pool/inspiration` | `work-inspiration-add-request.schema.json`, `work-inspiration-add-response.schema.json` |
| `POST /v1/daemon/works/pool/inspiration/archive` | `work-inspiration-archive-request.schema.json` |
| `POST /v1/daemon/works/pool/inspiration/promote` | `work-inspiration-promote-request.schema.json`, `work-inspiration-promote-response.schema.json` |

## Shared

| File | Title | Role |
| --- | --- | --- |
| `work-pool-entry.schema.json` | `WorkPoolEntry` | One authoring-pool entry as served on the wire (stored `creator_id` intentionally not serialized). |
| `work-inspiration-item.schema.json` | `WorkInspirationItem` | One inspiration-pool item as served on the wire (stored `creator_id` intentionally not serialized). |
| `work-reconcile-report.schema.json` | `WorkReconcileReport` | Chapter reconcile counters (DB-as-SSOT resync); the dry-run preview reports the same counters. |

## Related

- **Parent index:** [`../README.md`](../README.md)
