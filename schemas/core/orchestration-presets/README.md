# Core — Orchestration Preset Schemas

Preset list and manifest-derived profile DTOs for `/v1/daemon/orchestration/presets`.

## Endpoints

| Endpoint | Schema files |
| --- | --- |
| `GET /v1/daemon/orchestration/presets` | `orchestration-preset-list-response.schema.json` (loadable preset ids; named distinctly from canonical `preset-management` types) |
| `GET /v1/daemon/orchestration/presets/{id}/profile` | `preset-profile-response.schema.json` (AR-20..23; manifest-derived profile) |

## Profile shapes

| File | Title | Role |
| --- | --- | --- |
| `preset-profile-state.schema.json` | `PresetProfileState` | One state of the outer state machine; `exitWhen`/`next` are absent for terminal states. |
| `preset-profile-next.schema.json` | `PresetProfileNext` | Next transition form (`linear|goNogo|labeled|conditional|branches`). |
| `preset-profile-exit-when.schema.json` | `PresetProfileExitWhen` | Exit condition kind (`llm_judge|rule|graph_complete|manual|timer`). |
| `preset-profile-enter-action.schema.json` | `PresetProfileEnterAction` | One enter action on a state. |
| `preset-profile-conditional-rule.schema.json` | `PresetProfileConditionalRule` | Conditional rule (`expression -> target edge`). |
| `preset-profile-labeled-next.schema.json` | `PresetProfileLabeledNext` | A labeled next edge (`labeled` form). |
| `preset-profile-role.schema.json` | `PresetProfileRole` | Role definition for multi-agent presets. |
| `preset-profile-signal.schema.json` | `PresetProfileSignal` | Declared signal binding (declared, not delivered). |
| `preset-profile-lanes.schema.json` | `PresetProfileLanes` | Trigger-lane classification: four locked PL-3 lanes matching CLI `preset show --json` verbatim (AR-25). |

## Related

- **Parent index:** [`../README.md`](../README.md)
- **Preset management CRUD:** [`../../daemon-api/preset-management/README.md`](../../daemon-api/preset-management/README.md)
