# Nexus Agent Host Architecture

## Scope

Host boundaries, provider model, capability contract, ownership/readiness semantics and security/supervision invariants.

## Current state

### 0. Document position

| Attribute | Value |
| --- | --- |
| **Status** | Normative — `agents-hub 0.6.2` is the harness implementation source; Nexus retains the wire and product contracts |
| **Document class** | Master |
| **Normative scope** | Host boundaries, provider model, capability contract, ownership/readiness semantics, security/supervision invariants |
| **Related** | [`local-runtime-boundary.md`](../architecture/local-runtime-boundary.md), [`acp-client-tech-spec.md`](acp-client-tech-spec.md), [`2026-12-29-replace-agent-harness-with-agents-hub.md`](../../../.agents/adr/implemented/architecture/2026-12-29-replace-agent-harness-with-agents-hub.md) |

---

### 1. Purpose

Define the Nexus agent-host boundary hosted by the core/service composition (`nexus-core` + `nexus-core-node`, served by `apps/nexus-service`) under **Managed-only** supervision. The local harness implementation layer — discovery, supervision, process/driver glue and third-party SDK integration — is provided by `agents-hub = 0.6.2`. Nexus keeps its communication contracts and product ownership, admission, readiness and capability semantics.

---

### 2. Frozen decisions

1. **Managed-only** — every session and provider process is host-owned, observable and cleanup-supervised; cancellation is advertised only when the provider supports it. No unmanaged attach.
2. **Hybrid providers** — ACP-backed adapters and selected native CLI adapters live behind `agents-hub` drivers under the narrower retained capability contract.
3. **ACP-first preferred** — native CLI is supplementary, not a second control plane.
4. **Host is not an ACP Server** — hosting agents does not make the local host an ACP Agent advertised on Registry.
5. **Tool execution is mediated** — external clients never speak raw provider protocol; normalized host operations only.
6. **No Nexus host library** — `nexus-agent-host` and `nexus-acp-host` are retired; there is no replacement library or maintained equivalent layer. The primary wiring calls `agents-hub` directly at the `nexus-core` host location; the `apps/nexus42` CLI is the second direct `agents-hub` caller (`PathEnrichment` in `main.rs`, plus `acp doctor`, `acp probe --agent`, `acp run`, and the `agent list` local harness summary table in `apps/nexus42/src/commands/acp/mod.rs`). The former raw-spawn ACP CLI residual (ADR:60) is closed.
7. **SDK single source of truth** — `agents-hub` owns the local third-party SDK settings and edges (`agent-client-protocol`, `claude-codes`, `codex-codes`, `deepseek-harness-sdk`). Nexus manifests keep no direct edges to those SDKs.
8. **Fail-closed permissions** — interactive approval defaults to deny-all; no trusted grant surface is introduced by the replacement.

---

### 3. Topology

```text
OSS CLI (cli-spec) / apps/nexus42 (direct agents-hub PATH enrichment, acp doctor/probe/run/agent list summary)
  └─ apps/nexus-service (TS host — serves /v1/daemon/agent-host/* over core)
       ├─ /v1/daemon/agent-host/*  (Daemon API wire family — retained surface)
       └─ crates/nexus-core (`provider-host` feature) / crates/nexus-core-node
            └─ crates/nexus-core/src/host.rs + crates/nexus-core/src/host/
                 ├─ HostHandle + retained product DTOs
                 ├─ agents_hub.rs: direct agents-hub runtime/session/driver calls
                 ├─ discovery.rs: config/PATH/registry merge, 26-harness metadata and readiness
                 ├─ wire.rs: TurnFrame/TurnOutcome -> ProviderHostEvent mapping + sanitized telemetry
                 └─ types.rs: retained product DTOs
                      └─ agents-hub 0.6.2 (crates.io)
                           ├─ acp driver
                           ├─ claude driver
                           ├─ codex driver
                           ├─ dsh driver
                           ├─ omp-rpc driver
                           ├─ omp-structured-shot driver
                           ├─ pi-rpc driver
                           └─ tracing (sanitized closed-set lifecycle events)
```

Retained communication contracts sit beside the wiring, not inside `agents-hub`:

- `schemas/core/provider-host-event.schema.json`, `provider-call.schema.json`, `provider-reply.schema.json` and `provider-event-batch.schema.json`;
- generated `nexus-contracts` types (`ProviderHostEvent`, `ProviderCall`, `ProviderReply`, `ProviderEventBatch`);
- daemon API routes and SSE subscription;
- `nexus-provider-ports::ProviderPort`.

Removed implementation crates: `crates/nexus-agent-host` (HostManager/HostFacade, discovery/catalog, providers/acp, providers/native_cli claude/codex/dsh, policy/admission, capability model) and `crates/nexus-acp-host` (ACP client/registry/transport/localset bridge). Both crates and their workspace, manifest, lockfile, CI, graph-pin and test edges are deleted; no equivalent Nexus-owned library is kept.

Multica / OpenDesign are reference architectures only, not runtime dependencies.

---

### 4. Provider model and ownership

| Kind | Role | Notes |
| --- | --- | --- |
| ACP adapter | `agents-hub` ACP driver | Preferred for Registry-listed agents; generic configured ACP recipes remain supported |
| Native CLI adapter | `agents-hub` Claude, Codex and DSH drivers | Narrower capability surface; same retained `HostOperation`/`ProviderHostEvent` contract |

**Runtime wiring:** `nexus-core`'s `provider-host` feature enables `agents-hub` with `default-features = false`; the workspace dependency enables all seven drivers plus tracing: `acp`, `claude`, `codex`, `dsh`, `omp-rpc`, `omp-structured-shot`, `pi-rpc`, and `tracing` (`cli` stays off). Active host wiring retains the `acp`, `claude`, `codex`, and `dsh` catalog while discovery exposes 26-harness metadata (`display_name`, `homepage`, `login_hint`, `install_hint`) and `native_scan_entries` description hints. On Linux, `start_host_runtime` (and CLI `acp probe --agent` / `acp run` / `acp doctor --probe`) makes a best-effort call to `agents_hub::enable_child_subreaper()`. `validate_structured_output_schema` delegates to `agents_hub::validate_portable_output_schema`. Discovery, session open, turn streaming, approval handling, cancellation and reclaim call `agents-hub` directly at the `crates/nexus-core/src/host/` wiring location. Service boot loads validated provider configuration once; a configured or discovered recipe is a candidate, not evidence of availability.

**Ownership and session binding:** each lazy Host session binds verified `SessionOwner { creator_id, workspace_root, orchestration_run_id }` from existing admission provenance, never from request-body assertions. The canonical workspace cwd is validated against the owner before any subprocess spawn; a cwd outside the workspace or a foreign owner is rejected before provider effects. Same run and role may reuse a session serially; different runs or Creators MUST NOT share a subprocess. Launch uses the admitted Creator workspace, never daemon cwd or a newly selected Creator's workspace. A boot-global shared ACP child is forbidden. Public Host/Character admission populates the owner from verified scope.

**Orchestration path:** orchestration uses the in-process `PromptExecutor` → Host plane specified in [`orchestration-engine.md`](../orchestration/orchestration-engine.md) §15. All graph and capability prompt consumers share the same Host; standalone Character execution stays on the same Host without a new Actor IR.

**Permissions and approvals:** every permission request is denied by design. The retained behavior is fail-closed: the Rust host selects `PermissionMode::DenyAll` and a deny-all approval handler; a missing handler, handler error or cancel decision denies or cancels the request and never allows it. Admission and workspace bounds constrain sessions; `crates/nexus-core/src/host/agents_hub.rs` (`validate_prompt_permission_scope`) enforces `PromptPermissionScope` fail-closed before `begin_operation` (ACP ignores it because it enforces `DenyAll` internally, `claude`/`codex` reject it, `dsh` accepts only the all-false scope, and any non-deny-all scope on other providers is rejected without consuming an op slot or invoking `turn`), and a peer's tool description is never authorization input. Nothing is persisted.

**Turn lifecycle:** `HostFacade`-equivalent calls in the wiring use `agents-hub` session/turn/cancel/close operations and map results to the retained wire events. Cancellation requests the provider's supported primitive, then waits boundedly for owned cleanup. Dropping a future or deleting a session-map entry is not teardown. Unconfirmed cleanup remains visibly interrupted/retained; direct-child exit does not establish a process-tree or restart no-leak guarantee. Host owns transport handles and process identity; the daemon does not implement a second SDK client.

Nexus remains ACP Client and the host is not an ACP Server. CLI-only `nexus42 acp run` is a standalone CLI ACP runner separate from daemon/workflow host execution and recovery and is not a host driver; daemon and JS host operations are served only by the `nexus-core` host over `agents-hub`.

**Runtime rule:** the serving host (`apps/nexus-service` over `nexus-core` / `nexus-core-node`) depends only on retained host contracts, never on provider-specific crates or direct third-party SDKs.

---

### 5. Capability and streaming

1. Execution flows through normalized retained **`ProviderHostEvent`** / **`ProviderCall`** / **`ProviderReply`** / **`ProviderEventBatch`** contracts. Wire shapes live in `schemas/` and generated `nexus-contracts`.
2. **Provider-native streaming, unified relay:** `agents-hub` drivers may use internal transports; the host exposes a single normalized event stream to HTTP clients (SSE over the daemon API wire family).
3. Cancel and health are **control-plane** actions, not execution operations.
4. **Capability translation:** `agents-hub` `Capabilities`, `CapabilitySupport`, and `ProfileBindingAdaptation` are translated into the retained product capability descriptor (`set_model` reflects `ProfileBindingAdaptation::supports_set_model`, and `HubRuntime::session_supports_persist` reports `ProfileBindingAdaptation::supports_persist_session`). An unproven capability is not advertised; the descriptor must never claim what the driver cannot deliver. Static ACP catalog rows use the same conservative projection (`set_mode`, `structured_tool_calls`, `mcp_http` false), so catalog and session descriptors agree. Capability negotiation remains part of session creation and admission, and later descriptor-gated operations check the negotiated descriptor.
5. **Wire mapping and losses:** `crates/nexus-core/src/host/wire.rs` maps `TurnFrame`, `TurnOutcome`, `StopReason` and `Refused` to `ProviderHostEvent`:
   - `Text` → `MessageDelta`; `Thought` → `ThoughtDelta`; `Plan` → `PlanUpdate`;
   - `ToolCall` → `ToolCall` (structured input is dropped; the retained wire event has only call id and tool name);
   - `ToolCallUpdate` → `ToolCallUpdate` (only `output` maps to `content`; status, `is_error`, `exit_code` and `diff` are dropped);
   - `Status` → `Status` (`info` level; the active session id);
   - `StopReason::EndTurn` → `OpFinished(EndTurn)`; `StopReason::MaxTurns` → `OpFinished(MaxTurnRequests)`; `StopReason::Cancelled` → `OpFinished(Cancelled)`;
   - ACP `max_tokens` and `refusal` are both mapped by `agents-hub 0.6.2` to post-dispatch `Refused(Unsupported)` (`src/acp/shared/mod.rs:895-902`); the two stop reasons are indistinguishable at the Nexus boundary, so both map to `OpFinished(MaxTokens)` (incomplete, never fabricated as success);
   - `Err(Refused)` → `OpFailed` with a retained closed 7-token `error_category` and a 512-byte-bounded message, while `FailureStage`/`DiagnosticContext` (`exit_code`, `protocol_code`) and `recovery_class` are preserved into `HostError` (`failure_stage()`, `diagnostic_source()`) and sanitized `tracing` events on `nexus_core::host::wire` without raw `refused.message`;
   - unrecognized future frames are dropped, and unrecognized stop reasons map to `OpFailed` rather than fabricated success;
   - `TurnFrame::Usage` and `TurnOutcome::usage` emit no wire event (the retained wire schema stays frozen per R2) and are recorded as internal sanitized numeric `tracing` telemetry on target `nexus_core::host::usage`;
   - `HostContentBlock::ResourceLink` in prompt content is dropped (only `Text` blocks are forwarded, joined with `\n`).
6. **Terminal invariants:** every turn emits exactly one terminal event (`OpFinished` or `OpFailed`); no frame or second terminal may follow it. `WireTurn` latches the terminal and rejects post-terminal frames or duplicate terminals.
7. **dsh message-level real time:** complete root assistant messages become ordered nonempty `MessageDelta` events during the driver run, after one `OpStarted`. If any root text was emitted, ignore `final_response` entirely; otherwise emit its nonempty text once. Malformed recognized content, empty-only/non-success results, premature exit and overflow produce one terminal failure, including after partial text. No text follows the terminal. This is not token streaming; dsh advertises streaming true and cancellation false.
8. **Bounds and causality:** Nexus delivery bounds are 64 queued messages, 256 KiB serialized event, 1 MiB pending payload and 4 MiB text per operation. The driver/SDK may accumulate unbounded internal events/frames; no end-to-end RSS bound is claimed. Observer output is not proof of causal submitted-message identity.

---

### 6. Discovery and readiness

Discovery uses `agents-hub` discovery/manifest/probe surfaces while retaining the product merge rules:

- explicit configuration;
- PATH / known command scan;
- ACP Registry metadata (see [registry-integration](registry-integration.md)).

**Readiness contract:**

- Preserve config → PATH → registry precedence and disabled suppression. Reject malformed enabled recipes, unsupported native IDs/args/protocols and unusable structural config rather than silently serving defaults.
- Registry discovery is not an installer or availability proof. A configured or discovered recipe is a candidate, not evidence of availability.
- Probes receive canonical cwd and verified `SessionOwner` from the same admission provenance. They perform bounded executable/initialize handshakes without a model prompt; dsh probes both ordinary and sealed deny-all recipes where the driver exposes that distinction.
- Publish ready only after the successful handshake and confirmed temporary direct-child close, and only against the unchanged candidate identity. Failed/unconfirmed cleanup remains unavailable with retained evidence. No verified owner means no ready transition.
- Later launch/initialize/session failure invalidates that same health; a prompt-content timeout after initialization does not. Public setup followed by daemon/Host restart is the existing re-probe path, not a new retry daemon.
- Public health diagnostics contain static safe categories, never raw SDK/subprocess/config/env text. `GET /v1/daemon/agent-host/providers` keeps its existing wire fields.

**Known residuals (PM-accepted):** the provider-only raw lane (`providerCall`/`nextProviderEvents`) without JS provider callbacks is served by `HostProviderPort` over the current `HostRuntime` slot: probe, launch, execute, cancel and shutdown delegate to the runtime. Launch creates a Host session and returns its id; execute parses the `HostOperation` from the payload, runs it through `HostRuntime::exec`, registers the returned stream in a `ProviderEventReader` keyed by the operation id, and returns ok with the session and operation ids; `next` streams the resulting wire events (for example a `MessageDelta` text delta) through exactly one terminal (`OpFinished(EndTurn)` for a completed prompt). With JS provider callbacks installed, `AdmittingProviderPort` wraps the JS port. `reload_host` replaces the runtime and shuts down sessions on the previous runtime instead of migrating them; a non-confirmed previous shutdown returns `cleanup_unconfirmed` naming the retained sessions and restores the previous runtime for retry (the new runtime is published only after confirmed reclaim). The former `apps/nexus42` raw-spawn ACP CLI residual (ADR:60) is **closed**: `apps/nexus42/src/commands/acp/mod.rs` now uses `agents-hub` (`register_acp_agent`, trust checks, `DenyAll` approvals, `ReclaimProof`) alongside `nexus42 acp doctor` and the 26-harness summary in `agent list` table mode; only the local ACP registry cache remains CLI-local. See the replacement ADR residual record.

---

### 7. dsh runtime and Windows launch risk

`agents-hub 0.6.2` requires `deepseek-harness-sdk 0.2.6`. The runtime contract is the SDK 0.2 line: configured command, then nonblank `DSH_RUNTIME_BIN`, then PATH `dsh`; a bad explicit override fails without fallback. Ordinary argv is `--profile sdk`; the pre-0.2 helper and SDK 0.1 compatibility fields are not supported.

The all-false permission scope uses an exclusively owned `DSH_HOME` and a closed SDK-profile patch with the tool-producing services omitted, no user profile/plugin/MCP overlays, native tools, no subagents and zero provider retries. Before the first deny-all prompt, close the ordinary initialized harness and initialize this sealed recipe. Retain the recipe and reject later policy changes. The sealed recipe and its zero-advertised-tools and unsolicited shell/editor/run-code rejection behavior are owned by `agents-hub 0.6.2`; Nexus does not currently carry a real-`dsh` runtime proof or CI leg for that enforcement (the prior `nexus-agent-host` `dsh_real_runtime` suite and its `NEXUS_REQUIRE_REAL_DSH=1` step were deleted with that crate), so the claim is not runtime-gated in CI. This is model-tool denial, not an OS/network sandbox; runtime persistence and model networking remain possible.

One cleanup owner retains the session and sealed-home lease through SDK close. A caller's wait deadline neither aborts that owner nor proves the child stopped. Confirmed direct-child exit permits completion; otherwise retain actionable `Interrupted`/`cleanup_unconfirmed`. Restart without birth-verified identity must not blindly kill a PID or claim process-tree cleanup. On macOS and Linux, `agents-hub 0.6.2`'s reclaim observation is fail-closed: survivors observed during polling are re-checked directly on the final pass, an unverifiable or unaccounted previously observed PID yields `Unverified`, and a previously observed zombie prevents a `Gone` classification (`src/supervise/reclaim.rs:120-135,161-207,229-252,511-512`); the Windows reclaim path is unchanged.

**Windows dsh launch risk:** `deepseek-harness-sdk 0.2.6` rejects non-PE Windows launch programs through its own `validate_launch_program`; `agents-hub 0.6.2`'s `DshDriver` uses the SDK only for protocol types and framing and launches through its own supervisor, which discovers `.cmd` shims via `PATHEXT`, verifies file trust, validates batch argv (`--profile sdk` is batch-safe) and contains the tree in a Windows Job Object. The old `nexus-agent-host` direct SDK edge that called the SDK launch path is deleted, so `deepseek-harness-sdk 0.2.6` is reached only transitively through `agents-hub`. Assessment conclusion: residual-risk — the source-level launch path and the cross-platform stub test (`crates/nexus-core/tests/windows_dsh_launch.rs`) pass on Unix, and the Windows CI leg runs the same test with a `dsh.cmd` fixture; real Windows execution (`CreateProcess`/`cmd.exe` `.cmd` launch, npm global bin DACL trust, Job Object reclaim) remains unverified locally and is covered by that Windows CI leg. A Windows install whose only entry point is `dsh.ps1` stays unsupported; use `dsh.exe` or `dsh.cmd`. The replacement ADR records the full assessment.

---

### 8. Policy, security and streaming transport

**Admission gates** run before provider launch and before operation dispatch:

- provider allow/deny;
- capability allow/deny;
- canonical workspace root check;
- concurrency limits (max sessions, max ops per session).

Admission is one of four structural execution boundaries: service/loopback/desktop **authentication**, canonical **workspace bounds**, host **admission**, and per-prompt **`PromptPermissionScope`**. The first three bound sessions; `validate_prompt_permission_scope` in `crates/nexus-core/src/host/agents_hub.rs` validates an explicit `PromptPermissionScope` before `begin_operation` (ACP ignores it while enforcing `DenyAll` internally, `claude`/`codex` reject it, `dsh` accepts only the all-false scope, and any non-deny-all scope is rejected fail-closed). Nexus host-tool `permissions.toml` admission (`crates/nexus-core/src/owner/capabilities.rs`) is separate from provider permission handling.

**Path and input validation:** config and workspace paths are validated against traversal (`..`, non-absolute or escaping paths), using canonical resolution and prefix checks before provider effects. Session IDs in daemon routes are parsed as UUIDs at the handler boundary; invalid IDs are `400`, unknown valid UUIDs are `404`.

**Streaming transport:** the daemon exposes one normalized SSE endpoint (`GET /v1/daemon/agent-host/sessions/{id}/events`) that relays retained `ProviderHostEvent` values. `agents-hub` drivers own their internal ACP/native transports; the wiring maps frames to the normalized stream and the SSE relay is provider-agnostic. Stage timeouts remain bounded by retained `TimeoutConfig` values; on timeout the operation is cancelled and emits one `OpFailed` with the retained timeout category.

**Configuration:** `{NEXUS_HOME}/agent-host/config.toml` remains the product configuration location, resolved through `nexus-home-layout` helpers. The retained fields cover concurrency limits, stage timeouts, policy toggles and `[[providers]]` rows; `agents-hub` owns driver/SDK-specific settings. Live sessions are in memory and inspectable/shutdown through `/v1/daemon/agent-host/sessions`; no host-level session persistence is claimed.

---

### 9. Host API routes

The serving host reaches the agent host through the retained core host API. `apps/nexus-service` (`routes.ts` + `provider.ts`/`discovery.ts`) serves this route family over `nexus-core` (`provider-host` feature) / `nexus-core-node`:

| Method | Route | Purpose |
| --- | --- | --- |
| `GET` | `/v1/daemon/agent-host/providers` | list the route-facing provider catalog |
| `POST` | `/v1/daemon/agent-host/scan` | scan registry-known and native providers on local `PATH` |
| `POST` | `/v1/daemon/agent-host/sessions` | create managed session |
| `GET` | `/v1/daemon/agent-host/sessions` | list managed sessions and health |
| `GET` | `/v1/daemon/agent-host/sessions/{id}` | get one managed session |
| `POST` | `/v1/daemon/agent-host/sessions/{id}/operations` | execute prompt or config op |
| `POST` | `/v1/daemon/agent-host/operations/{operation_id}` | cancel active operation; the final path segment is the bare operation id |
| `GET` | `/v1/daemon/agent-host/sessions/{id}/events` | SSE event stream |
| `DELETE` | `/v1/daemon/agent-host/sessions/{id}` | shut down one session (must not shut down entire host) |

The cancel route carries the bare operation id as its final path segment. A segment that is not a UUID is rejected with `400 invalid_input`; clients send `/v1/daemon/agent-host/operations/{operation_id}`.

---

### 10. Actor admission and lifecycle leases

Stored Actor admission and per-Character fencing are owned by `nexus-core` (`CoreService`), not by the transport. Current facts:

- **Admitted identity.** `AdmittedActor` (`Creator` / `Character`) is opaque: no `Serialize`/`Deserialize`, so a serialized context can never be replayed as authority. `classify_pair` accepts only the both-present or both-absent `actor_ref`/`viewpoint` pair; a partial pair is a stable input rejection. `CoreActorAdmission` and `CoreService::admit_actor` admit against stored ownership only — active owned Character, active owned World, active binding in the World — and load the bounded admitted `KnowledgeView`. The trusted owner recorded on the context is the verified caller, never a payload claim.
- **Non-blocking fences.** The per-Character fence (`ActorFenceTable`) has an in-process `RwLock` and an OS shared/exclusive file lock. Both layers are acquired with `try_*` only: an outstanding activity refuses a transition and an outstanding transition refuses an activity with the same observable `character_busy` refusal. Nothing waits on a provider or another core; contention is observable, never parked.
- **Leases.** `CoreService::acquire_actor_activity` owner-checks before allocating a fence, takes the shared lease non-blockingly, and re-reads the Character status/`lifecycle_epoch` under the fence. The caller holds an `ActorActivityLease` through every DB/file/provider/terminal-capture effect; drop releases both layers. `acquire_character_transition` takes the exclusive lease for archive/restore and re-reads the pre-transition epoch under the fence; the committed epoch is written back onto the lease so hosts retire old-epoch sessions only after a material transition.
- **Stale sessions.** An indexed session whose stored `lifecycle_epoch` no longer matches the epoch re-read under a fresh activity lease is `actor_session_stale` and is denied before any provider effect.
- **Fail-closed storage binding.** `CoreService::open_with_expected_binding` refuses an open whose resolved workspace database is not the one the caller already bound (`auth_required` before any pool is initialized or joined). Every subsequent operation re-verifies the on-disk selection.

---

### 11. Core Host authority and provider multiplex

- **Single Host owner.** `CoreService::open_host` composes the one Host authority per open service: the host runtime over `agents-hub`, the retained provider port and the process-lifetime Actor session registry (`HostHandle`). An established-owner slot admits exactly one authority — a second `open_host` is a typed `owner_busy` rejection, a failed start releases the slot, a confirmed close frees it, and an unconfirmed close keeps it held.
- **Authority admission.** Every `HostHandle` method verifies the principal first (`verify_principal`: open/closing state, principal identity, and the on-disk active creator/workspace selection). Indexed and retired Actor sessions carry their own stored owner gate — list, get-session and get-operation are owner-scoped and foreign rows are invisible; a stale-epoch prompt is denied before any provider effect; `set_model`/`set_mode` are rejected on Actor-indexed sessions and routed into the real Host for legacy sessions. Character prompts hold the activity lease through the server-owned drain and terminal settle.
- **Provider selection.** The composed provider port selects the owning provider once per session from the Rust-admitted catalog entry (protocol/launch agreement is checked before any provider call) and retains that owner: later calls never reselect by payload and never probe or fall back to a second adapter after an effect. Claude, Codex and DSH run through the `agents-hub` native drivers; ACP sessions use the `agents-hub` ACP driver. DSH reports cancellation as not-supported and performs no cancel RPC.
- **Private journal identity.** The durable provider journal is owned by `CoreService` (`journal_provider_write_internal`, `provider_operation_row_internal`, `forget_provider_session_internal`, `settle_provider_orphans`); no pool handle leaves the service. Journal rows are write-once attributed: identity columns (`session_id`, `provider_id`) are set at first insert and a later status update never re-attributes the operation. An already-terminal status is never downgraded. On open, orphaned non-terminal operations settle to `interrupted` before the host accepts new work, so a restart never re-dispatches a journaled operation. A terminal consumed from the provider during a journal failure is retained and re-delivered exactly once after the journal retry succeeds.

---

### 12. Acceptance criteria (architecture level)

1. Daemon can start/stop the host subsystem with drain semantics.
2. At least one ACP-backed session and one native adapter path operate under Managed-only rules through `agents-hub`.
3. No code path advertises the daemon or host as an ACP Registry agent.
4. Daemon API consumers use host-mediated operations only.
5. Wire schemas, generated contracts and daemon routes remain unchanged across the replacement.
6. No Nexus-owned `nexus-agent-host` library or equivalent replacement layer remains.

---

## Invariants

The normative constraints for this surface are stated in §Current state; a change must not break them:

- `agents-hub` is the sole implementation source for discovery, supervision, drivers and local third-party SDK settings.
- Nexus keeps wire schemas, generated `nexus-contracts`, daemon routes, `ProviderPort` and product ownership/admission/readiness/capability semantics.
- Verified owner binding precedes any session spawn; foreign owners and cwds outside the admitted workspace are rejected before provider effects.
- Every turn emits exactly one terminal wire event and no events follow the terminal; unknown stop reasons fail closed.
- Permission requests are denied by design; no grant surface is introduced.
- Readiness follows config → PATH → registry precedence, disabled suppression and owner-verified bounded probes; unconfirmed cleanup is never reported as success.

## Where it lives

- `crates/nexus-core/src/host.rs`
- `crates/nexus-core/src/host/`
- `crates/nexus-core/src/host/wire.rs`
- `crates/nexus-contracts`
- `schemas/core/provider-host-event.schema.json`
- `schemas/core/provider-call.schema.json`
- `schemas/core/provider-reply.schema.json`
- `schemas/core/provider-event-batch.schema.json`
- `crates/nexus-core-node`
- `apps/nexus-service`
- `apps/nexus-service/src/routes.ts`
- `apps/nexus-service/src/provider.ts`
- `crates/nexus-core/src/owner/capabilities.rs`
- `.agents/adr/implemented/architecture/2026-12-29-replace-agent-harness-with-agents-hub.md`

## Change obligations

Any change that alters the behavior, paths, contracts or commands described in §Current state updates this page in the same PR.
