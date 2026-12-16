# Daemon API — Agent Host schemas

JSON Schemas for Agent Host session and operation contracts under `/v1/daemon/agent-host`.

## Endpoints

| Endpoint | Schema files |
|----------|-------------|
| `GET/PUT /v1/daemon/agent-host/config` | `agent-host-config.schema.json` |
| `POST /v1/daemon/agent-host/scan` | `scan-request.schema.json`, `scan-response.schema.json`, `agent-scan-entry.schema.json` |
| `POST /v1/daemon/agent-host/sessions` | `create-session-request.schema.json`, `session-response.schema.json` |
| `GET /v1/daemon/agent-host/sessions` | `agent-host-list-sessions-query.schema.json`, `session-list-response.schema.json` |
| `GET /v1/daemon/agent-host/sessions/{session_id}` | `session-response.schema.json` |
| `DELETE /v1/daemon/agent-host/sessions/{session_id}` | `shutdown-session-response.schema.json` |
| `POST /v1/daemon/agent-host/sessions/{session_id}/operations` | `execute-operation-request.schema.json`, `operation-response.schema.json` |
| `POST /v1/daemon/agent-host/operations/{operation_id}:cancel` | `cancel-operation-response.schema.json` |
| `GET/PUT /v1/daemon/agent-host/profile` | `agent-profile.schema.json`, `agent-profile-response.schema.json` |
| `GET /v1/daemon/agent-host/operations/{operation_id}` | `character-operation-result.schema.json`, `character-run-capture-outcome.schema.json` |

Paired Actor fields: `session-viewpoint.schema.json` plus domain `actor-ref.schema.json`. Both absent is the legacy path; both present is Actor mode.

Operation observation: `operation-response.schema.json` carries optional `capture` (`character-run-capture-outcome.schema.json`); `GET /v1/daemon/agent-host/operations/{operation_id}` returns `character-operation-result.schema.json` for owner-authorized Character operations.
