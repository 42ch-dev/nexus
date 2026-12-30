# ADR: Replace the Nexus agent-harness implementation layer with agents-hub

Status: implemented — replacement landed: `agents-hub = 0.6.2` is the sole agent-harness implementation, `nexus-agent-host` / `nexus-acp-host` and the direct SDK workspace edges are deleted, and the Windows dsh launch assessment is recorded below
Date: 2026-12-29
Scope: The local agent-harness implementation layer behind the daemon agent-host surface: `nexus-agent-host`, `nexus-acp-host`, the ACP and native CLI provider adapters, provider discovery/readiness, process supervision and the direct third-party SDK edges (`agent-client-protocol`, `claude-codes`, `codex-codes`, `deepseek-harness-sdk`).
Related: [`docs/specs/agents/agent-host.md`](../../../../docs/specs/agents/agent-host.md) (current topology and retained contracts), [`docs/specs/architecture/rust-core-service-boundary.md`](../../../../docs/specs/architecture/rust-core-service-boundary.md) (core/service composition), [`2026-12-10-acp-stateless-permission-boundary.md`](2026-12-10-acp-stateless-permission-boundary.md) (fail-closed permission handling).

## Problem

Nexus owns and maintains its own agent-harness implementation layer: `crates/nexus-agent-host` (~30.5k lines) implements discovery, provider catalogs, readiness, session/operation lifecycle, policy admission, capability negotiation and native CLI adapters for Claude, Codex and DSH; `crates/nexus-acp-host` (~10.4k lines) implements the ACP client, registry, transport bridge and localset bridge. Both crates sit beside direct workspace dependencies on the third-party SDKs `agent-client-protocol`, `claude-codes`, `codex-codes` and `deepseek-harness-sdk`, so every SDK version, protocol drift, process-supervision fix and driver-behavior change is reconciled in Nexus as well as upstream.

That duplication has no product boundary. Discovery, supervision, process/driver glue and third-party SDK settings are implementation details, not Nexus communication contracts. Keeping a Nexus-owned layer means:

- every SDK bump is paid twice and two implementations can disagree while both pass their own tests;
- the retained product boundary — wire schemas, `nexus-contracts`, daemon routes, owner validation, policy admission, readiness and capability semantics — is obscured by a large local library that looks like part of the contract;
- the `deepseek-harness-sdk` pin was split between Nexus (`=0.2.4`) and the harness layer that needs `0.2.6`; Cargo cannot resolve two semver-compatible versions of the same crate, so the old direct edge must follow `0.2.6` until it is deleted, activating the Windows dsh launch regression risk.

Owner rulings R2–R5 require the implementation layers to be fully replaced by published `agents-hub = 0.6.2` while Nexus keeps its communication contracts, does not retain a `nexus-agent-host` library or equivalent, and treats `agents-hub` as the single source of truth for local third-party SDK settings.

## Decision

### Replacement boundary

Nexus does not maintain its own agent-harness implementation. `agents-hub = 0.6.2` from crates.io is the sole source for:

- harness discovery, manifests, PATH/registry probing and readiness evidence;
- session/turn supervision, cancellation and process-tree reclaim;
- ACP, Claude, Codex and DSH drivers and their protocol/SDK glue;
- third-party SDK versions and settings (`agent-client-protocol`, `claude-codes`, `codex-codes`, `deepseek-harness-sdk`).

Nexus keeps the communication and product-contract side:

- `schemas/core/provider-host-event.schema.json`, `provider-call.schema.json`, `provider-reply.schema.json` and `provider-event-batch.schema.json`, plus their generated `nexus-contracts` types (`ProviderHostEvent`, `ProviderCall`, `ProviderReply`, `ProviderEventBatch`);
- daemon agent-host routes, SSE event subscription and response shapes;
- `nexus-provider-ports::ProviderPort`;
- verified Creator/workspace/run session ownership, policy admission, capability translation, readiness aggregation and cleanup-unconfirmed retention semantics.

The primary wiring location is inside the existing `nexus-core` host module: `crates/nexus-core/src/host.rs` plus submodules under `crates/nexus-core/src/host/` (`agents_hub.rs` for runtime/session/driver calls, `discovery.rs` for config/PATH/registry merge, 26-harness metadata, and readiness, `wire.rs` for frame/operation mapping and sanitized telemetry, `types.rs` for retained product DTOs). The second direct `agents-hub` caller is the `apps/nexus42` CLI: `apps/nexus42/src/main.rs` calls `agents_hub::PathEnrichment` for process PATH enrichment and `apps/nexus42/src/commands/acp/mod.rs` routes `acp doctor`, `acp probe --agent`, `acp run`, and the `agent list` local harness summary table through `agents-hub` (`register_acp_agent`, trust checks, fail-closed `DenyAll` approvals, and `ReclaimProof`; the former raw-spawn residual below is closed while the local registry cache remains). There is no new `nexus-agent-host` library and no maintained equivalent facade crate; `agents-hub` is called directly at those locations. `nexus-core`'s `provider-host` feature enables `agents-hub` with `default-features = false`; the workspace dependency enables all seven drivers plus tracing: `acp`, `claude`, `codex`, `dsh`, `omp-rpc`, `omp-structured-shot`, `pi-rpc`, and `tracing` (`cli` stays off). Active host wiring retains the `acp`, `claude`, `codex`, and `dsh` catalog while discovery exposes 26-harness metadata (`display_name`, `homepage`, `login_hint`, `install_hint`) and `native_scan_entries` description hints.

### Retained contracts

- Wire schemas under `schemas/` and generated `nexus-contracts` shapes are unchanged; daemon routes keep paths and behavior.
- `nexus-provider-ports` keeps the `ProviderPort` trait unchanged.
- Product ownership/admission remains fail-closed: a session binds verified `SessionOwner { creator_id, workspace_root, orchestration_run_id }`, rejects a cwd outside the verified workspace before any spawn, and never shares a subprocess across runs or Creators.
- Permission requests remain deny-by-design (`PermissionMode::DenyAll`, fail-closed approval handler); there is no trusted grant surface.
- Readiness keeps config → PATH → registry precedence, disabled suppression, bounded owner-verified probes, and the rule that launch/initialize/session failure invalidates health while a prompt-content timeout does not.
- Capability negotiation translates `agents-hub` `Capabilities`/`CapabilitySupport` into the retained product descriptor and never claims an unproven capability.
- Cleanup-unconfirmed sessions remain visibly interrupted/retained; a turn or close never reports success without confirmed reclaim.

### Removed crates and dependency ownership

`crates/nexus-agent-host` and `crates/nexus-acp-host` are retired, together with every workspace member, manifest, lockfile, CI, graph-pin and test edge. Direct Nexus dependencies on `agent-client-protocol`, `claude-codes`, `codex-codes` and `deepseek-harness-sdk` are removed; those edges follow `agents-hub` only. Consumer migration moves `HostHandle`, host config/catalog/readiness and the prompt executor boundary to `nexus-core` host APIs, with `nexus-core-node` consuming those APIs and `apps/nexus42` ACP CLI using `agents-hub` PATH enrichment while keeping its raw-spawn ACP CLI runner as an accepted residual.

### Provider-only lane and reload_host residual record

Behavior differences from the old `HostManager` path are recorded; the `apps/nexus42` raw-spawn CLI approach remains an accepted residual:

- **Provider-only lane without JS callbacks (Base-equivalent).** The old no-JS path built `ProviderPortAdapter` over `HostManager`'s registered native adapters (`HostManager::build_provider_port`), so `providerCall`/`nextProviderEvents` drove native providers through that raw port. The replacement keeps the same wire behavior through `HostProviderPort` (`crates/nexus-core/src/host/provider_port.rs`) over the shared `HostRuntimeSlot`: probe and launch verify the provider in the current runtime catalog and delegate to the runtime (`launch` creates a Host session and returns its id); execute parses the operation payload, runs it through `HostRuntime::exec`, registers the returned stream in a `ProviderEventReader` keyed by the operation id, and returns ok with the session and operation ids; `next` streams the resulting wire events through exactly one terminal (a completed prompt yields its text deltas and one `OpFinished(EndTurn)`); cancel and shutdown delegate to the runtime. `AdmittingProviderPort` still wraps an installed JS callback port.
- **`reload_host` session replacement.** Old `HostManager::reload` cleared the provider set and re-ran `start` in place, leaving existing sessions registered across the provider swap. New `HostHandle::reload_host` builds a fresh `HubRuntime` (with its own bounded probe), reads the incumbent from the slot, awaits `previous.shutdown()` first, and publishes the replacement only after confirmed reclaim so sessions on the previous runtime do not survive and concurrent readers never observe an unconfirmed replacement. A non-confirmed previous shutdown is surfaced as `cleanup_unconfirmed` (naming the unconfirmed sessions); the incumbent stays published for retry and the never-published fresh runtime is shut down and dropped. Rationale: an `agents-hub` session is bound to its hub/runtime handle and cannot move across hubs; `restart_execution_owner` already retires the execution owner before reloading. Residual: provider-config reload is a session boundary (active sessions are closed, not migrated).
- **`apps/nexus42` raw-spawn ACP CLI (closed).** Previously recorded as a residual when `apps/nexus42/src/commands/acp/mod.rs` spawned agent processes directly through `tokio::process::Command`. **Closed:** `acp probe --agent` and `acp run` now register through `AgentsHub::register_acp_agent` (enforcing pure-Rust `PATH` resolution and executable/shebang trust checks), open sessions with `PermissionMode::DenyAll` and a fail-closed approval handler, and require confirmed `ReclaimProof` on close; `acp doctor` (`--json`, `--agent`, `--probe`, `--login-shell`) exposes sanitized 26-harness diagnostics and `agent list` appends the local harness summary in table mode only. Only the minimal ACP registry cache remains CLI-local. `nexus42 acp run` remains a standalone CLI ACP runner separate from daemon/workflow host execution.
- **Real-`dsh` sealed-runtime proof (decision: qualify the spec).** Deletion of `nexus-agent-host` removes the `dsh_real_runtime` suite and its `NEXUS_REQUIRE_REAL_DSH=1` macOS CI leg. Restoring it cleanly would require re-implementing the proof over `agents-hub`'s sealed recipe and reinstalling the upstream runtime in CI, so the decision is to qualify `docs/specs/agents/agent-host.md` §7: `agents-hub 0.6.2` owns the sealed recipe and its enforcement behavior, and Nexus does not currently runtime-gate that claim in CI.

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
| ACP `max_tokens` / `refusal` (both mapped by `agents-hub 0.6.2` to post-dispatch `Refused(Unsupported)`) | `OpFinished(MaxTokens)` | 0.6.2 limitation (`src/acp/shared/mod.rs:895-902`): the two stop reasons are indistinguishable at the Nexus boundary; reported as the incomplete `max_tokens` row, never fabricated as success |
| unrecognized future stop reason | `OpFailed(provider_error)` | fail-closed, never fabricated as success |
| `TurnFrame::Usage` / `TurnOutcome::usage` | no wire event (internal `tracing`) | retained wire schema stays frozen per R2; numeric-only snapshots emit on `tracing` target `nexus_core::host::usage` |
| `HostContentBlock::ResourceLink` in prompt content | dropped | only `Text` blocks are forwarded to the agentic turn (joined with `\n`); `ResourceLink` has no forwarded form in this wiring |
| `Err(Refused)` | `OpFailed` | refusal code maps onto the retained closed 7-token `error_category` set; message is capped at 512 bytes; `FailureStage`/`DiagnosticContext` (`exit_code`, `protocol_code`) and `recovery_class` are preserved into `HostError` and sanitized `tracing` target `nexus_core::host::wire` without raw `refused.message` |

Every turn emits exactly one terminal event (`OpFinished` or `OpFailed`) and no frame or second terminal may follow it; `WireTurn` latches the terminal and rejects post-terminal frames or duplicate terminals.

### Windows dsh launch risk

`agents-hub 0.6.2` requires `deepseek-harness-sdk 0.2.6`. Nexus previously pinned `deepseek-harness-sdk = "=0.2.4"` because `0.2.6` rejects non-PE Windows launch programs through `validate_launch_program`, which breaks npm `.cmd`/`.ps1` shims and the Windows hermetic stubs (recorded by commit `2d62c77cd`). Cargo cannot resolve two semver-compatible versions of `deepseek-harness-sdk`, so adding the `agents-hub` `dsh` feature moved the retained direct edge to `=0.2.6`; after deletion of the old crates and direct SDK edges, `deepseek-harness-sdk 0.2.6` is reached only transitively through `agents-hub 0.6.2`.

#### Windows dsh launch assessment

**Conclusion: `residual-risk`.** The SDK 0.2.6 Windows rejection is not on the `agents-hub 0.6.2` DSH launch path, so deletion does not carry the `2d62c77cd` regression; real Windows execution could not be run on the local macOS host, so the conclusion records the verified source/test scope and the exact unverified Windows scope instead of claiming `verified`.

**Verified scope (source inspection + cross-platform fixture test):**

- `deepseek-harness-sdk 0.2.6` calls `validate_launch_program` only from its own runtime launch path: `src/runtime.rs:293` (`resolve_runtime_with`) and `src/client/core.rs:196` (`client` launch). The Windows branch (`src/platform.rs:23-76`) rejects `.cmd`/`.bat`/`.ps1`, Node scripts and extensionless non-PE shims.
- `agents-hub 0.6.2`'s `DshDriver` (`src/native/shared/dsh.rs`) imports only protocol types/framing from `deepseek-harness-sdk` (`ClientTimeouts`, `ContentBlock`, `Error`, `IncomingFrame`, `InitializeParams`, `InitializeResult`, `JsonRpcId`, `JsonRpcLineTransport`, `JsonRpcResponse`, `SessionPromptParams`, `SessionPromptResult`, `SessionResumeParams`, notifications). It never calls `resolve_runtime`, `DeepSeekHarness`, `Config` or `validate_launch_program`; the kernel owns discovery, trust, spawn and reclaim (`src/native/shared/dsh.rs:1-4`).
- `agents-hub` Windows launch path: PATH discovery honors `PATHEXT` (default `.COM;.EXE;.BAT;.CMD`) and appends candidate extensions (`src/discovery/mod.rs:356-490`); `VerifiedRuntime::verify` on Windows accepts any regular file whose owner/DACL pass `windows_acl::validate_dacl`, with no PE/extension check (`src/handles.rs:824-870`; Windows trust via `validate_mode` at `src/handles.rs:364-377` and `validate_dacl` at `src/handles.rs:693-787`); the supervisor validates batch argv for cmd.exe metacharacters (`src/supervise/spawn.rs:111-135`, `src/supervise/tree.rs:290,350-353`), spawns with `CREATE_NO_WINDOW` and `CREATE_SUSPENDED`, assigns the child to a kill-on-close Job Object and resumes it (`src/supervise/spawn.rs:41-78`, `src/supervise/tree.rs:32-80,305-337`, `src/supervise/win32_job.rs:11,14-18`).
- DSH launch argv is sealed: `SEALED_ARGS = ["--profile", "sdk"]` with `ExtraArgPolicy::Refuse` (`src/native/shared/dsh.rs:40-41,599-600,1310-1315,1414-1419`); model discovery adds only `--dump-config`. Both argv forms contain no cmd.exe metacharacters, so `.cmd` batch validation accepts them.
- **0.6.2 Unix reclaim observation is more conservative (cross-platform note).** `src/supervise/reclaim.rs` records live survivors seen during group observations (`ObservedSurvivors` at `:120-135`; `tracked.record` at `:227`), and the final verification pass (`observe_group(..., verify_tracked = true)` at `:511-512`) directly re-inspects previously observed PIDs that are no longer in the group enumeration through `inspect_pid` (`:170-185,229-252`; macOS `:585-588`, Linux `:590-593`). A previously observed PID that is still live keeps `TreeExit::Alive`; a PID that cannot be verified or accounted for yields `TreeExit::Unverified` (`:240-249`); a PID re-inspected as a zombie sets the zombie flag and prevents a `Gone` classification (`:228,238,267-274,281-285`), surfacing `TreeExit::ZombiesOnly`. This is fail-closed observation tightening on macOS and Linux; the Windows reclaim path (`src/supervise/win32_job.rs` and the `#[cfg(windows)]` branch of `reclaim.rs`) is unchanged, so the Windows dsh launch conclusion remains `residual-risk`.
- Dependency graph after cleanup: `cargo tree -p nexus-core-node --locked --edges normal,build -i deepseek-harness-sdk` resolves the single chain `deepseek-harness-sdk v0.2.6 -> agents-hub v0.6.2 -> nexus-core -> nexus-core-node`.
- Cross-platform assessment test: `crates/nexus-core/tests/windows_dsh_launch.rs` installs a hermetic stdio stub (`dsh` on Unix, `dsh.cmd` + Python stub on Windows), runs `AgentsHub::discover` over a fixture PATH, asserts the verified canonical target is `dsh`/`dsh.cmd`, runs `hub.probe_for(handle, SessionProfile::Agentic)` (model discovery + initialize handshake) and asserts the stub recorded `["--profile", "sdk"]` (plus one `--profile sdk --dump-config`) with batch-safe arguments. Command/output on macOS: `cargo test -p nexus-core --features provider-host --test windows_dsh_launch -- --nocapture` -> `1 passed; 0 failed`. On the Windows CI leg the same fixture is a `.cmd` shim, so a green run there proves `.cmd` discovery/trust/spawn end to end.

**Unverified scope (requires Windows runtime CI):**

- Actual Windows execution could not run locally: no proof here of `CreateProcessW`/Rust std batch-file invocation of a real npm-installed `dsh.cmd`, Windows DACL trust on files in the npm global bin, `PATHEXT` resolution against a real Windows `PATH`, or Job Object assignment/termination of the `cmd.exe`/node child tree.
- `.ps1` shims are not directly launchable by Rust std `Command` (only `.cmd`/`.bat` get batch handling), so a Windows install whose only entry point is `dsh.ps1` remains unsupported; a directly executable `dsh.exe` or `dsh.cmd` shim is required.
- Required Windows CI coverage (added in `.github/workflows/platform-behaviour.yml`): the `windows-latest` leg runs `cargo test --target x86_64-pc-windows-msvc -p nexus-core --features provider-host --test windows_dsh_launch`; a red run reopens this gate. No live provider or credential is involved.

## Alternatives considered

**Keep `nexus-agent-host` and `nexus-acp-host`.** This preserves the existing behavior and all current tests without migration, but it keeps two implementations of a published harness contract, keeps the SDK bumps and Windows launch fixes in Nexus, and contradicts owner rulings R2–R4. Rejected.

**Extract a thin Nexus host library over `agents-hub`.** A small facade crate could hide driver differences and keep call sites stable, but it recreates the `nexus-agent-host` library boundary that R3 forbids and gives Nexus a maintained equivalent layer. The retained product contracts belong at the existing `nexus-core` wiring location, not in a new crate. Rejected.

**Keep local SDK pins beside `agents-hub`.** Pinning `agent-client-protocol`, `claude-codes`, `codex-codes` or `deepseek-harness-sdk` directly in Nexus would preserve the old DSH 0.2.4 pin, but it splits SDK ownership and can force duplicate or incompatible protocol stacks. R4 makes `agents-hub` the SSOT; direct SDK edges leave with the old crates. Rejected.

**Vendor or fork `agents-hub`.** Copying the harness into Nexus would avoid some integration work but violates the no-vendoring/no-upstream-copy constraint and leaves Nexus maintaining the implementation again. Rejected.

**Delete the old crates in the first change.** This would make the target topology visible immediately, but it breaks compilation before discovery, session, approval, reclaim and consumer migrations are proven. Staging the dependency edge and mapping skeleton first keeps the workspace compiling and gives the replacement tests a stable seam. Rejected.

## Consequences

### Landed outcome

- `agents-hub 0.6.2` is present in `cargo metadata --locked --format-version 1`, enabled by `nexus-core`'s `provider-host` feature with `default-features = false` and the workspace feature set (`acp`, `claude`, `codex`, `dsh`, `omp-rpc`, `omp-structured-shot`, `pi-rpc`, `tracing`; `cli` off).
- `crates/nexus-core/src/host/wire.rs` maps `TurnFrame`, `TurnOutcome`, `StopReason` and `Refused` to `ProviderHostEvent` with focused unit tests proving frame/terminal mapping, exactly-one-terminal and no-post-terminal invariants; `cargo check --workspace` and the scoped wire tests pass.
- The live runtime, discovery/readiness, session/approval/reclaim and consumer migrations live behind `nexus-core` host APIs without introducing a `nexus-agent-host` equivalent library.
- `crates/nexus-agent-host` and `crates/nexus-acp-host` are deleted with every manifest/workspace/lockfile/CI/graph-pin/test edge; no direct `agent-client-protocol`, `claude-codes`, `codex-codes` or `deepseek-harness-sdk` dependency remains in Nexus manifests; `Cargo.lock` follows `agents-hub 0.6.2` and `deepseek-harness-sdk 0.2.6`.
- Existing host/provider contract tests and provider readiness tests are migrated and pass; wire schemas and daemon routes are unchanged; Windows dsh launch under `deepseek-harness-sdk 0.2.6` is assessed and recorded.
- The replacement ADR and updated `docs/specs/agents/agent-host.md` describe the new topology, retained contracts, removed crates and lossy mapping; `python3 tooling/check-docs-specs.py` exits 0.

### Residual risks and containment

| Risk | Concrete breakage | Containment |
| --- | --- | --- |
| Windows dsh launch regression | `deepseek-harness-sdk 0.2.6` rejects npm `.cmd`/`.ps1` shims via `validate_launch_program`; Windows dsh and hermetic stubs fail at launch. | Assessed before deletion (`residual-risk`, see the Windows dsh launch assessment): `agents-hub 0.6.2` launches through its own supervisor and never calls the SDK runtime gate; the cross-platform fixture test covers the `.cmd` path and the Windows CI leg (`windows_dsh_launch`) is required to keep it proven. `.ps1`-only installs remain unsupported. |
| Driver behavior differences | `PermissionMode` defaults, approval handling, MCP `env_keys`, refusal taxonomy and timeout semantics may differ from the old adapters. | Preserve fail-closed `DenyAll` and approval behavior in wiring; add mapping/ownership/readiness tests using isolated fixtures and mocks, never live providers. |
| Lossy event mapping | Tool input/status, status level and usage disappear from wire events; unrecognized frames are dropped. | Document losses in this ADR, spec and `wire.rs`; map unknown stop reasons to `OpFailed`, never fabricated success; retain terminal invariants in tests. |
| Capability overclaim | Translating `Capabilities`/`CapabilitySupport` to the retained descriptor could advertise unproven features. | Translate only proven support; keep the truthfulness invariant and readiness/capability contract tests. |
