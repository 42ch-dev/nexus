# ADR: Replace the Nexus agent-harness implementation layer with agents-hub

Status: proposed — `agents-hub = 0.5.2` is added as the dependency edge and the `nexus-core` host wire mapping skeleton lands; replacing the live `nexus-agent-host` / `nexus-acp-host` runtime and deleting those crates remain staged follow-up work
Date: 2026-12-29
Scope: The local agent-harness implementation layer behind the daemon agent-host surface: `nexus-agent-host`, `nexus-acp-host`, the ACP and native CLI provider adapters, provider discovery/readiness, process supervision and the direct third-party SDK edges (`agent-client-protocol`, `claude-codes`, `codex-codes`, `deepseek-harness-sdk`).
Related: [`docs/specs/agents/agent-host.md`](../../../../docs/specs/agents/agent-host.md) (current topology and retained contracts), [`docs/specs/architecture/rust-core-service-boundary.md`](../../../../docs/specs/architecture/rust-core-service-boundary.md) (core/service composition), [`2026-12-10-acp-stateless-permission-boundary.md`](../implemented/architecture/2026-12-10-acp-stateless-permission-boundary.md) (fail-closed permission handling).

## Problem

Nexus owns and maintains its own agent-harness implementation layer: `crates/nexus-agent-host` (~30.5k lines) implements discovery, provider catalogs, readiness, session/operation lifecycle, policy admission, capability negotiation and native CLI adapters for Claude, Codex and DSH; `crates/nexus-acp-host` (~10.4k lines) implements the ACP client, registry, transport bridge and localset bridge. Both crates sit beside direct workspace dependencies on the third-party SDKs `agent-client-protocol`, `claude-codes`, `codex-codes` and `deepseek-harness-sdk`, so every SDK version, protocol drift, process-supervision fix and driver-behavior change is reconciled in Nexus as well as upstream.

That duplication has no product boundary. Discovery, supervision, process/driver glue and third-party SDK settings are implementation details, not Nexus communication contracts. Keeping a Nexus-owned layer means:

- every SDK bump is paid twice and two implementations can disagree while both pass their own tests;
- the retained product boundary — wire schemas, `nexus-contracts`, daemon routes, owner validation, policy admission, readiness and capability semantics — is obscured by a large local library that looks like part of the contract;
- the `deepseek-harness-sdk` pin was split between Nexus (`=0.2.4`) and the harness layer that needs `0.2.6`; Cargo cannot resolve two semver-compatible versions of the same crate, so the old direct edge must follow `0.2.6` until it is deleted, activating the Windows dsh launch regression risk.

Owner rulings R2–R5 require the implementation layers to be fully replaced by published `agents-hub = 0.5.2` while Nexus keeps its communication contracts, does not retain a `nexus-agent-host` library or equivalent, and treats `agents-hub` as the single source of truth for local third-party SDK settings.

## Proposal

### Replacement boundary

Nexus stops maintaining its own agent-harness implementation. `agents-hub = 0.5.2` from crates.io becomes the sole source for:

- harness discovery, manifests, PATH/registry probing and readiness evidence;
- session/turn supervision, cancellation and process-tree reclaim;
- ACP, Claude, Codex and DSH drivers and their protocol/SDK glue;
- third-party SDK versions and settings (`agent-client-protocol`, `claude-codes`, `codex-codes`, `deepseek-harness-sdk`).

Nexus keeps the communication and product-contract side:

- `schemas/core/provider-host-event.schema.json`, `provider-call.schema.json`, `provider-reply.schema.json` and `provider-event-batch.schema.json`, plus their generated `nexus-contracts` types (`ProviderHostEvent`, `ProviderCall`, `ProviderReply`, `ProviderEventBatch`);
- daemon agent-host routes, SSE event subscription and response shapes;
- `nexus-provider-ports::ProviderPort`;
- verified Creator/workspace/run session ownership, policy admission, capability translation, readiness aggregation and cleanup-unconfirmed retention semantics.

The wiring location is single and inside the existing `nexus-core` host module: `crates/nexus-core/src/host.rs` plus submodules under `crates/nexus-core/src/host/` (`agents_hub.rs` for runtime/session/driver calls, `discovery.rs` for config/PATH/registry merge and readiness, `wire.rs` for frame/operation mapping, `types.rs` for retained product DTOs). There is no new `nexus-agent-host` library and no maintained equivalent facade crate; `agents-hub` is called directly at that wiring location. `nexus-core`'s `provider-host` feature enables `agents-hub` with `default-features = false` and the driver features required by the retained catalog: `acp`, `claude`, `codex` and `dsh`.

### Retained contracts

- Wire schemas under `schemas/` and generated `nexus-contracts` shapes are unchanged; daemon routes keep paths and behavior.
- `nexus-provider-ports` keeps the `ProviderPort` trait unchanged.
- Product ownership/admission remains fail-closed: a session binds verified `SessionOwner { creator_id, workspace_root, orchestration_run_id }`, rejects a cwd outside the verified workspace before any spawn, and never shares a subprocess across runs or Creators.
- Permission requests remain deny-by-design (`PermissionMode::DenyAll`, fail-closed approval handler); there is no trusted grant surface.
- Readiness keeps config → PATH → registry precedence, disabled suppression, bounded owner-verified probes, and the rule that launch/initialize/session failure invalidates health while a prompt-content timeout does not.
- Capability negotiation translates `agents-hub` `Capabilities`/`CapabilitySupport` into the retained product descriptor and never claims an unproven capability.
- Cleanup-unconfirmed sessions remain visibly interrupted/retained; a turn or close never reports success without confirmed reclaim.

### Removed crates and dependency ownership

`crates/nexus-agent-host` and `crates/nexus-acp-host` are retired, together with every workspace member, manifest, lockfile, CI, graph-pin and test edge. Direct Nexus dependencies on `agent-client-protocol`, `claude-codes`, `codex-codes` and `deepseek-harness-sdk` are removed; those edges follow `agents-hub` only. Consumer migration moves `HostHandle`, host config/catalog/readiness and the prompt executor boundary to `nexus-core` host APIs, with `nexus-core-node` consuming those APIs and `apps/nexus42` ACP CLI using `agents-hub` discovery/session equivalents.

The migration is staged: the ADR/spec, dependency edge and mapping skeleton land first; runtime/discovery/session migration and consumer/test migration follow; deletion and old-SDK-edge cleanup land last so the workspace stays compiling until the replacement is proven.

### Task 7 residual record: provider-only lane and reload_host

Two behavior differences from the old `HostManager` path are recorded for PM disposition:

- **Provider-only lane without JS callbacks.** The old no-JS path built `ProviderPortAdapter` over `HostManager`'s registered native adapters (`HostManager::build_provider_port`), so `providerCall`/`nextProviderEvents` drove native providers through that raw port. The replacement drives native providers only through the `agents-hub` `HostRuntime` (the single Host execution path); with no JS provider callbacks installed, `nexus-core-node` composes `UnavailableProviderPort`, whose `call`/`next` return `not_supported` ("provider port unavailable without JS provider callbacks"). `AdmittingProviderPort` still wraps an installed JS callback port. Rationale: `agents-hub` exposes no raw `ProviderCall`/`ProviderReply` port, and a second native port would duplicate session state and bypass the single Host. Residual: any caller that used the provider-only lane with native providers and no JS callbacks now receives `not_supported`; accepting this or specifying a native `ProviderPort` projection is a PM disposition.
- **`reload_host` session replacement.** Old `HostManager::reload` cleared the provider set and re-ran `start` in place, leaving existing sessions registered across the provider swap. New `HostHandle::reload_host` builds a fresh `HubRuntime` (with its own bounded probe) and swaps it in, then calls `previous.shutdown()` so sessions on the previous runtime do not survive; a non-confirmed previous shutdown is not surfaced by `reload_host` (`let _ =`). Rationale: an `agents-hub` session is bound to its hub/runtime handle and cannot move across hubs; `restart_execution_owner` already retires the execution owner before reloading. Residual: provider-config reload is a session boundary (active sessions are closed, not migrated) and unconfirmed old-session cleanup is not reported by `reload_host`; PM disposition is needed if cross-reload session survival or surfacing unconfirmed cleanup is required.

### Lossy wire mapping

The retained `ProviderHostEvent` schema is narrower than `agents-hub`'s turn surface. The mapping in `crates/nexus-core/src/host/wire.rs` is explicit about what is dropped and never fabricates success:

| agents-hub input | Retained wire event | Loss / rule |
| --- | --- | --- |
| `TurnFrame::Text { delta }` | `MessageDelta` | none |
| `TurnFrame::Thought { delta }` | `ThoughtDelta` | none |
| `TurnFrame::ToolCall { id, name, input }` | `ToolCall` | `input` is dropped; the wire event has only call id and tool name |
| `TurnFrame::ToolCallUpdate { id, output, status, is_error, exit_code, diff }` | `ToolCallUpdate` | only `output` maps to `content`; `status`, `is_error`, `exit_code`, `diff` are dropped |
| `TurnFrame::Plan { text }` | `PlanUpdate` | none |
| `TurnFrame::Status { message }` | `Status` | agents-hub has no level; mapped to `info`, session id is the active session |
| unrecognized future frame | no event | dropped rather than mapped to a different event |
| `StopReason::EndTurn` | `OpFinished(EndTurn)` | none |
| `StopReason::MaxTurns` | `OpFinished(MaxTurnRequests)` | closest retained finish reason |
| `StopReason::Cancelled` | `OpFinished(Cancelled)` | none |
| unrecognized future stop reason | `OpFailed(provider_error)` | fail-closed, never fabricated as success |
| `TurnOutcome::usage` | dropped | retained wire event has no usage field |
| `Err(Refused)` | `OpFailed` | refusal code maps onto the retained closed `error_category` set; message is capped at 512 bytes |

Every turn emits exactly one terminal event (`OpFinished` or `OpFailed`) and no frame or second terminal may follow it; `WireTurn` latches the terminal and rejects post-terminal frames or duplicate terminals.

### Windows dsh launch risk

`agents-hub 0.5.2` requires `deepseek-harness-sdk 0.2.6`. Nexus previously pinned `deepseek-harness-sdk = "=0.2.4"` because `0.2.6` rejects non-PE Windows launch programs through `validate_launch_program`, which breaks npm `.cmd`/`.ps1` shims and the Windows hermetic stubs (recorded by commit `2d62c77cd`). Cargo cannot resolve two semver-compatible versions of `deepseek-harness-sdk`, so adding the `agents-hub` `dsh` feature requires the retained direct edge to move to `=0.2.6` as well; that pin change lands with the dependency edge and keeps both `nexus-agent-host` and `agents-hub` compiling against `0.2.6` until the old crate is deleted. Before the old crates and direct SDK edges are deleted, the migration must explicitly assess Windows dsh launch under `0.2.6`: either prove a directly executable Windows runtime path works, or record the unsupported shim path as a product limit/blocker rather than silently regressing Windows dsh launch. This risk is a release gate for the replacement, not a reason to keep a second Nexus-owned DSH adapter.

## Alternatives considered

**Keep `nexus-agent-host` and `nexus-acp-host`.** This preserves the existing behavior and all current tests without migration, but it keeps two implementations of a published harness contract, keeps the SDK bumps and Windows launch fixes in Nexus, and contradicts owner rulings R2–R4. Rejected.

**Extract a thin Nexus host library over `agents-hub`.** A small facade crate could hide driver differences and keep call sites stable, but it recreates the `nexus-agent-host` library boundary that R3 forbids and gives Nexus a maintained equivalent layer. The retained product contracts belong at the existing `nexus-core` wiring location, not in a new crate. Rejected.

**Keep local SDK pins beside `agents-hub`.** Pinning `agent-client-protocol`, `claude-codes`, `codex-codes` or `deepseek-harness-sdk` directly in Nexus would preserve the old DSH 0.2.4 pin, but it splits SDK ownership and can force duplicate or incompatible protocol stacks. R4 makes `agents-hub` the SSOT; direct SDK edges leave with the old crates. Rejected.

**Vendor or fork `agents-hub`.** Copying the harness into Nexus would avoid some integration work but violates the no-vendoring/no-upstream-copy constraint and leaves Nexus maintaining the implementation again. Rejected.

**Delete the old crates in the first change.** This would make the target topology visible immediately, but it breaks compilation before discovery, session, approval, reclaim and consumer migrations are proven. Staging the dependency edge and mapping skeleton first keeps the workspace compiling and gives the replacement tests a stable seam. Rejected.

## Acceptance criteria

1. The replacement ADR and updated `docs/specs/agents/agent-host.md` describe the new topology, retained contracts, removed crates and lossy mapping; `python3 tooling/check-docs-specs.py` exits 0.
2. `agents-hub 0.5.2` is present in `cargo metadata --locked --format-version 1`, enabled by `nexus-core`'s `provider-host` feature with `default-features = false` and the required driver features.
3. `crates/nexus-core/src/host/wire.rs` maps `TurnFrame`, `TurnOutcome`, `StopReason` and `Refused` to `ProviderHostEvent` with focused unit tests proving frame/terminal mapping, exactly-one-terminal and no-post-terminal invariants; `cargo check --workspace` and the scoped wire tests pass.
4. The live runtime, discovery/readiness, session/approval/reclaim and consumer migrations land behind `nexus-core` host APIs without introducing a `nexus-agent-host` equivalent library.
5. `crates/nexus-agent-host` and `crates/nexus-acp-host` are deleted with every manifest/workspace/lockfile/CI/graph-pin/test edge; no direct `agent-client-protocol`, `claude-codes`, `codex-codes` or `deepseek-harness-sdk` dependency remains in Nexus manifests; `Cargo.lock` follows `agents-hub 0.5.2` and `deepseek-harness-sdk 0.2.6`.
6. Existing host/provider contract tests and provider readiness tests are migrated and pass; wire schemas and daemon routes are unchanged; Windows dsh launch under `deepseek-harness-sdk 0.2.6` is assessed and recorded.

## Risks

| Risk | Concrete breakage | Containment |
| --- | --- | --- |
| Windows dsh launch regression | `deepseek-harness-sdk 0.2.6` rejects npm `.cmd`/`.ps1` shims via `validate_launch_program`; Windows dsh and hermetic stubs fail at launch. | The direct edge moves to `=0.2.6` with the dependency edge because Cargo cannot resolve both versions; before deletion, assess Windows dsh under `0.2.6` and either prove a direct executable path or record the unsupported shim limit/blocker. |
| Driver behavior differences | `PermissionMode` defaults, approval handling, MCP `env_keys`, refusal taxonomy and timeout semantics may differ from the old adapters. | Preserve fail-closed `DenyAll` and approval behavior in wiring; add mapping/ownership/readiness tests using isolated fixtures and mocks, never live providers. |
| Lossy event mapping | Tool input/status, status level and usage disappear from wire events; unrecognized frames are dropped. | Document losses in this ADR, spec and `wire.rs`; map unknown stop reasons to `OpFailed`, never fabricated success; retain terminal invariants in tests. |
| Partial migration leaves two stacks | During staging both `nexus-agent-host` and `agents-hub` compile, and call sites can drift or accidentally keep old SDK edges. | Stage behind one wiring location; make deletion of old crates/direct SDK edges a tracked final step with `git grep` and manifest checks. |
| Shared-file conflict with the memory track | Root `Cargo.toml`, `Cargo.lock`, `crates/nexus-core/Cargo.toml` and `crates/nexus-core/src/lib.rs` are touched by both tracks. | Rebase the agent track onto the memory track's merged `main` and resolve shared-file changes there. |
| Capability overclaim | Translating `Capabilities`/`CapabilitySupport` to the retained descriptor could advertise unproven features. | Translate only proven support; keep the truthfulness invariant and readiness/capability contract tests. |
