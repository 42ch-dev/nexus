# Daemon API — Orchestration Schemas

JSON Schema subtree for the **Orchestration** daemon endpoints under `/v1/daemon/orchestration/`. These are cross-language contracts consumed by future WebApp/Web-UI clients.

## Subtrees

| Directory | Contents | Wave |
|-----------|----------|------|
| [sessions/](sessions) | Engine session list + detail-status (READ-only) | V1.63 P3 |
| [capabilities/](capabilities) | Capability registry list | V1.63 P3 |

**Note:** Schedule list DTOs live under [`daemon-api/schedule/`](../schedule) (V1.63 P1) — no duplication needed. Preset management DTOs live under [`daemon-api/preset-management/`](../preset-management) (V1.63 P3).

## Files (12)

| File | Title | Role |
| --- | --- | --- |
| `workflow-document.schema.json` | `NexusWorkflowDocument` | Workflow IR v0 — the single source of truth for the composed workflow document (distinct from `preset.yaml`). |
| `strategy-compose-request.schema.json` | `Nexus StrategyComposeRequest` | Body of `POST /v1/daemon/strategies/{strategy_id}/compose`; exactly one composition operation guarded by `base_revision`. |
| `strategy-compose-response.schema.json` | `NexusStrategyComposeResponse` | Committed compose operation (HTTP 200): complete committed candidate at `new_revision`. |
| `strategy-generate-request.schema.json` | `NexusStrategyGenerateRequest` | Input contract of the `nexus.strategy.generate` agent tool. |
| `strategy-generate-response.schema.json` | `NexusStrategyGenerateResponse` | Generated candidate (HTTP 200): committed candidate at `new_revision`. |
| `strategy-simulation-request.schema.json` | `Nexus StrategySimulationRequest` | Body of the non-mutating simulate route (`POST /v1/daemon/strategies/{strategy_id}/simulate`). |
| `simulation-trajectory.schema.json` | `Nexus SimulationTrajectory` | Deterministic walk trajectory of a candidate workflow document (Simulate output). |
| `strategy-approve-request.schema.json` | `Nexus StrategyApproveRequest` | Body of `POST /v1/daemon/strategies/{strategy_id}/approve`; freezes the candidate at `base_revision`. |
| `approved-strategy-snapshot.schema.json` | `Nexus ApprovedStrategySnapshot` | Immutable approval of one candidate document content, returned by the approve route. |
| `strategy-apply-request.schema.json` | `Nexus StrategyApplyRequest` | Body of `POST /v1/daemon/strategies/{strategy_id}/apply`; installs one approved snapshot as the running identity. |
| `strategy-applied-status.schema.json` | `Nexus StrategyAppliedStatus` | Response of `GET /v1/daemon/strategies/{strategy_id}/applied`; includes `current_apply`. |
| `strategy-approvals.schema.json` | `Nexus StrategyApprovals` | Response of `GET /v1/daemon/strategies/{strategy_id}/approvals`; every approval in total order. |

## Deferred (V1.64+)

- Agent-host sessions/operations/events (SSE) — stateful long-lived DTOs deferred per compass §1.2 non-goal.
- Create/signal/cancel session write-side DTOs.
