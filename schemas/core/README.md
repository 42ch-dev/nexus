# Core Slice Contracts

Cross-language contracts for the core slice. This directory contains **84** JSON Schema files: 54 at the top level plus `findings/` (1), `narrative/` (3), `orchestration-presets/` (11) and `works/` (15).

**Codegen:** dual-language — Rust into `crates/nexus-contracts/src/generated/core/` (`generated::core`) and TypeScript into `packages/nexus-contracts/src/generated/core/` (including `CoreSliceClient.ts`). `apps/web` consumes the generated Core types.

**Drift detection:** `crates/nexus-contracts/tests/schema_drift_detection.rs` registers 35 `schemas/core/` entries.

## Top-level schemas (54)

| File | Title | Role |
| --- | --- | --- |
| `core-actor-admission-request.schema.json` | `Nexus CoreActorAdmissionRequest` | Stored-data Actor admission request: closed ActorRef plus session viewpoint; Rust mints the opaque admitted Actor. |
| `core-actor-context.schema.json` | `Nexus CoreActorContext` | Serializable owned projection of an admitted Actor: Creator ownership, active World/binding/branch/event anchors, Character lifecycle epoch. |
| `core-change-row.schema.json` | `Nexus CoreChangeRow` | Change-feed row: sequence, World/resource identity and revision, change kind, writer id. |
| `core-changes-request.schema.json` | `Nexus CoreChangesRequest` | Change-feed pull request: `after_sequence` and optional `limit`. |
| `core-changes-response.schema.json` | `Nexus CoreChangesResponse` | Change-feed page: rows, `next_sequence`, `snapshot_sequence`, `resync_required`. |
| `core-chapter-content-query.schema.json` | `Nexus CoreChapterContentQuery` | Core-owned chapter content query; `allOf` alias to the existing chapter content query parameters. |
| `core-character-transition-request.schema.json` | `Nexus CoreCharacterTransitionRequest` | Direct Character lifecycle transition request; old activity tokens are invalid after transition. |
| `core-character-transition-response.schema.json` | `Nexus CoreCharacterTransitionResponse` | Core-owned Character transition result; `allOf` alias to the existing character detail record. |
| `core-close-report.schema.json` | `Nexus CoreCloseReport` | Close report: state, `cleanup_confirmed`, `pending_operations`, optional reason. |
| `core-connect-gap-event.schema.json` | `Core Connect Gap Event` | Connect stream gap notification: reason, transcript-reconciliation flag, operation id, resync flag, inspect URL. |
| `core-connect-invoke-request.schema.json` | `Nexus CoreConnectInvokeRequest` | Canonical Connect invoke request: operation name plus extensible JSON args; non-served operations are refused. |
| `core-connect-invoke-response.schema.json` | `Nexus CoreConnectInvokeResponse` | Canonical Connect invoke result envelope: closed success/failure union reusing shared CoreError codes. |
| `core-connect-subscribe-request.schema.json` | `Core Connect Subscribe Request` | Connect subscribe request: stream plus optional `last_event_id`. |
| `core-connect-subscribe-response.schema.json` | `Core Connect Subscribe Response` | Connect subscribe acknowledgement: stream, epoch, `resumed_from`. |
| `core-error.schema.json` | `Nexus CoreError` | Wire error envelope for nexus-core / native / service adapters (NexusApiError-compatible categories). |
| `core-home-configuration.schema.json` | `Nexus CoreHomeConfiguration` | Home/configuration projection: resolved home roots and selected creator/workspace; carries no workspace pool or execution state. |
| `core-host-query-response.schema.json` | `Nexus CoreHostQueryResponse` | Host query response envelope with optional typed branches. |
| `core-host-query.schema.json` | `Nexus CoreHostQuery` | Native `hostQuery` discriminator over the existing HostFacade registry. |
| `core-operation-receipt.schema.json` | `Nexus CoreOperationReceipt` | One durable operation receipt mirroring an `operation_receipts` row (first-writer-wins logical-operation record). |
| `core-outbox-resolve-request.schema.json` | `Nexus CoreOutboxResolveRequest` | Resolve a stuck local outbox entry: retry now or discard; only `conflicted`/`failed` entries are resolvable. |
| `core-outbox-status.schema.json` | `Nexus CoreOutboxStatus` | Local outbox status: bounded page of durable send-queue entries with delivery state, retry accounting and last error. |
| `core-peer-control-options.schema.json` | `Nexus CorePeerControlOptions` | Peer control start options: reverse-invoke enabled flag and bounded operation allowlist (empty allowlist is fail-closed). |
| `core-peer-control-request.schema.json` | `Nexus CorePeerControlRequest` | Authenticated peer control request: session peer identity, operation to drive, extensible JSON payload. |
| `core-peer-control-state.schema.json` | `Nexus CorePeerControlState` | Current peer control state: whether the operator cohort is enabled and which peers are active. |
| `core-provider-journal-write.schema.json` | `Nexus CoreProviderJournalWrite` | Owned write command for the durable JS-provider operation journal (store-assigned sequence). |
| `core-provider-operation.schema.json` | `Nexus CoreProviderOperation` | One durable JS-provider operation journal record (bounded retention, newest-first read). |
| `core-register-creator-request.schema.json` | `Nexus CoreRegisterCreatorRequest` | Local creator registration request through the home/configuration entry. |
| `core-run-events-request.schema.json` | `Nexus CoreRunEventsRequest` | Bounded run-events pull request with its own cursor/terminal source. |
| `core-run-events-response.schema.json` | `Nexus CoreRunEventsResponse` | Bounded run-events page with terminal and resync inspection. |
| `core-service-discovery.schema.json` | `Nexus CoreServiceDiscovery` | Closed v1 service discovery record published to `<user_home>/.nexus42/run/service.json` and emitted as `NEXUS_SERVICE_READY`. |
| `core-service-operations.schema.json` | `Nexus CoreServiceOperations` | Metadata for `CoreSliceClient` method declaration codegen. |
| `core-service-stop-request.schema.json` | `Nexus CoreServiceStopRequest` | Instance-bound stop request for the runtime stop endpoint; instance id/engine epoch mismatch returns conflict. |
| `core-strategy-patch-response.schema.json` | `Nexus CoreStrategyPatchResponse` | Core-owned Strategy patch result; `allOf` alias to the existing Strategy patch response. |
| `core-timeline-events-query.schema.json` | `Nexus CoreTimelineEventsQuery` | Owned query for one World's timeline events (branch/status defaults, bounded opaque keyset cursor). |
| `core-timeline-overview-query.schema.json` | `Nexus CoreTimelineOverviewQuery` | Owned query for the cross-World timeline overview (keyset cursor by world id). |
| `core-tool-execute-response.schema.json` | `Nexus CoreToolExecuteResponse` | Host tool execution result: success flag plus extensible JSON result. |
| `core-work-selection.schema.json` | `Nexus CoreWorkSelection` | Owned persisted record of the Work selected for the caller's creator/workspace scope. |
| `core-workflow-event-batch.schema.json` | `Nexus CoreWorkflowEventBatch` | One bounded pull from a workflow event subscription (at most 16 frames and 1 MiB, encoded in ring order). |
| `core-workflow-run-request.schema.json` | `Nexus CoreWorkflowRunRequest` | Workflow run admission request; identity is minted from the authenticated Principal and selected workspace. |
| `core-workflow-run-response.schema.json` | `Nexus CoreWorkflowRunResponse` | Authoritative workflow run record projection: run identity, status and CAS state revision. |
| `core-workflow-subscribe-request.schema.json` | `Nexus CoreWorkflowSubscribeRequest` | Open an authorized subscription to a durable workflow run's bounded event stream. |
| `core-workflow-subscription.schema.json` | `Nexus CoreWorkflowSubscription` | Environment-local opaque subscription handle bound to principal, core generation and root run. |
| `core-workspace-commit-request.schema.json` | `Nexus CoreWorkspaceCommitRequest` | Workspace session commit request (camelCase wire spelling; changes manifest). |
| `core-workspace-commit-response.schema.json` | `Nexus CoreWorkspaceCommitResponse` | Durable workspace commit result: revision identifier and accepted flag. |
| `findings-api.schema.json` | `Nexus FindingsApi` | Core-lane findings PATCH payload; `allOf` alias to the daemon-api `update-finding-request`. |
| `native-compatibility.schema.json` | `Nexus NativeCompatibility` | Fixed compatibility manifest returned by `nativeCompatibility()` before any DB open. |
| `native-open-options.schema.json` | `Nexus NativeOpenOptions` | Native core open options; `allow_uninitialized` is service-only. |
| `provider-call.schema.json` | `Nexus ProviderCall` | Schema-owned provider effect port envelope (`probe|launch|execute|cancel|shutdown`). |
| `provider-event-batch.schema.json` | `Nexus ProviderEventBatch` | Bounded pull batch for provider events (max 16 events / 256 KiB). |
| `provider-host-event.schema.json` | `Nexus ProviderHostEvent` | Externally tagged provider host event union. |
| `provider-reply.schema.json` | `Nexus ProviderReply` | Provider call reply envelope; `execute` returns `operation_id` only. |
| `runtime-api.schema.json` | `Nexus CoreServiceStopResponse` | Response for `POST /v1/daemon/runtime/stop`. |
| `tools-api.schema.json` | `Nexus ToolsApi` | Host tool invocation request shared by HTTP, the internal agent-host route and schedule dispatch. |
| `validated-provider-recipe.schema.json` | `Nexus ValidatedProviderRecipe` | Rust-admitted provider launch recipe; never accepted from HTTP or JS callers. |

## Subdirectories

- [`findings/`](findings/README.md) — 1 file: findings prune response.
- [`narrative/`](narrative/README.md) — 3 files: narrative World projection/read DTOs.
- [`orchestration-presets/`](orchestration-presets/README.md) — 11 files: orchestration preset list and profile DTOs.
- [`works/`](works/README.md) — 15 files: work pool/inspiration and reconcile DTOs.

## Related

- **Consumer:** `@42ch/nexus-contracts` (npm) — generated TypeScript types (`CoreSliceClient.ts`); Rust `generated::core`
- **Layout spec:** [schemas-directory-layout.md](../../docs/specs/architecture/schemas-directory-layout.md) §1–§2
