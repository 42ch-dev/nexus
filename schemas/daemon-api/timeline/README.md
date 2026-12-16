# Daemon API — Timeline Schemas

JSON Schemas for per-World timeline events and the cross-World timeline overview.

## Endpoints

| Endpoint | Schema files |
| --- | --- |
| `GET /v1/daemon/worlds/:world_id/timeline/events` | `list-timeline-events-response.schema.json`, `timeline-event-info.schema.json` |
| `GET /v1/daemon/timeline/overview` | `timeline-overview-response.schema.json` |

`timeline-event-info.schema.json` maps 1:1 to a `narrative_timeline_events` row.

## Related

- **Consumer:** `@42ch/nexus-contracts` (npm) — generated TypeScript types
- **Layout spec:** [schemas-directory-layout.md](../../../docs/specs/architecture/schemas-directory-layout.md)
