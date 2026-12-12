# Nexus Agent Host Architecture

## Scope

Host boundaries, provider model, capability contract, security/supervision invariants

## Current state

### 0. Document position

| Attribute | Value |
| --- | --- |
| **Status** | Normative — shipped: Host-mediated orchestration, configured ACP/native registration, dsh SDK runtime/streaming, and verified provider readiness |
| **Document class** | Master |
| **Normative scope** | Host boundaries, provider model, capability contract, security/supervision invariants |
| **Related** | [local-runtime-boundary.md](../architecture/local-runtime-boundary.md), [acp-client-tech-spec.md](acp-client-tech-spec.md) |

---

### 1. Purpose

Define **`nexus-agent-host`**: the orchestration/facade above ACP and native CLI adapters, hosted by the core/service composition (`nexus-core` + `nexus-core-node`, served by `apps/nexus-service`) under **Managed-only** supervision.

---

### 2. Frozen decisions

1. **Managed-only** — every session and provider process is host-owned, observable and cleanup-supervised; cancellation is advertised only when the provider supports it. No unmanaged attach.
2. **Hybrid providers** — ACP-backed adapters **and** selected native CLI adapters under a narrower capability contract.
3. **ACP-first preferred** — native CLI is supplementary, not a second control plane.
4. **Host is not an ACP Server** — hosting agents does not make the local host an ACP Agent advertised on Registry.
5. **Tool execution is mediated** — external clients never speak raw provider protocol; normalized host operations only.

---

### 3. Topology

```text
OSS CLI (cli-spec)
  └─ apps/nexus-service (TS host — serves /v1/daemon/agent-host/* over core)
       ├─ /v1/daemon/agent-host/*  (Daemon API wire family — retained surface)
       └─ crates/nexus-core (`provider-host` feature) / crates/nexus-core-node
            └─ Arc<dyn HostFacade>
                 └─ nexus-agent-host
                      ├─ core: sessions, operations, lifecycle
                      ├─ capability: negotiation
                      ├─ discovery: config, PATH, ACP registry
                      ├─ policy: admission
                      ├─ providers/acp → nexus-acp-host
                      └─ providers/native_cli → managed processes
```

Multica / OpenDesign are **reference architectures only**, not runtime dependencies.

---

### 4. Provider model

| Kind | Role | Notes |
| --- | --- | --- |
| ACP adapter | Official SDK path via `nexus-acp-host` | Preferred for Registry-listed agents |
| Native CLI adapter | Managed subprocess (e.g. Claude CLI wave 1) | Narrower capability surface; same HostOperation contract |


**Current runtime wiring:** service boot loads validated provider
configuration once and constructs supported native and generic ACP launch
recipes through one factory. A configured or discovered recipe is a candidate,
not evidence of availability. `HostManager::ProviderEntry` owns the selected
metadata, optional adapter and live health; catalog and admission use that same
health. Missing verified Creator/workspace context leaves candidates unavailable.

**Orchestration path:** orchestration uses
the in-process `PromptExecutor` → `HostFacade` plane
specified in [orchestration-engine.md](../orchestration/orchestration-engine.md) §15. All graph
and capability prompt consumers migrate off worker echo-success together;
standalone Character execution stays on the same Host without new Actor IR.

Configured generic ACP entries (`ProviderConfig` protocol/command/args/env)
register **launch recipes**, not connected clients, at boot. Catalog reads
report actual configured command/args and sanitized env keys, never secret
values or a successful launch that did not occur. Disabled/missing providers
refuse; registry discovery alone is not runtime availability. omp is one ACP
agent (`omp acp`), not a native RPC protocol.

Each lazy Host session owns its own SDK client, ACP session and managed child
process. Verified typed owner metadata binds Creator, canonical workspace cwd
and optional orchestration run ID. Same run+role may reuse a session serially;
different runs/Creators MUST NOT share a subprocess. Launch uses the admitted
Creator workspace, never daemon cwd or a newly selected Creator's workspace.
A boot-global shared ACP child is forbidden. Public Host/Character admission
must populate this owner from existing verified scope, not request assertions.

Use existing `HostFacade::exec(session_id, HostOperation::Prompt { op_id,
content })`, `cancel(op_id)` and `shutdown_session(session_id)`. Collect only
MessageDelta output and require OpFinished/EndTurn; OpFailed, refusal, limits
and unexpected EOF are typed failures. Cancellation requests the provider's
supported primitive, then waits boundedly for owned cleanup. Dropping a future
or deleting a session-map entry is not teardown. Unconfirmed cleanup remains
visibly interrupted; direct-child exit does not establish a process-tree or
restart no-leak guarantee. Host owns transport handles and process identity;
the daemon must not implement a second SDK client.
Existing permission requests are denied by design: the ACP client has no trusted,
independent grant surface. Admission and workspace bounds constrain ACP sessions;
no native CLI provider enforces an explicit `PromptPermissionScope` today
(`claude`/`codex` reject it; `dsh` accepts only the all-false scope), and ACP
ignores it. None of them authorizes a protocol request, and the peer's tool
description is not authorization input. Every request answers `Deny`: the Rust
host selects `RejectOnce`, then `RejectAlways` when only that rejection is
offered, otherwise cancels; the TS provider selects `reject_once`, otherwise
cancels. Nothing is persisted.

Nexus remains ACP Client and the host is not an ACP Server. CLI-only
`nexus42 acp run` remains separate from workflow execution and recovery.

**Runtime rule**: the serving host (`apps/nexus-service` over `nexus-core` / `nexus-core-node`) depends only on **`HostFacade` traits**, never on provider-specific crates.

---

### 5. Capability & streaming

1. Execution flows through normalized **`HostOperation`** / **`HostEvent`** (wire shapes in knowledge SSOT and future contracts).
2. **Provider-native streaming, unified relay**: providers may use internal transports; the host exposes a **single host event stream** to HTTP clients (e.g. SSE over the Daemon API wire family).
3. Cancel and health are **control-plane** actions on `HostFacade`, not execution operations.
4. **dsh message-level real time.** Complete root assistant messages become ordered nonempty `MessageDelta` events during the SDK run, after one `OpStarted`. If any root text was emitted, ignore `final_response` entirely; otherwise emit its nonempty text once. Malformed recognized content, empty-only/non-success results, premature exit and overflow produce one terminal failure, including after partial text. No text follows the terminal. This is not token streaming; dsh advertises streaming true and cancellation false.
5. **Bounds and causality.** Nexus delivery bounds are 64 queued messages, 256 KiB serialized event, 1 MiB pending payload and 4 MiB text per operation. The SDK may accumulate unbounded internal events/frames; no end-to-end RSS bound is claimed. Its observer precedes the private prompt-receipt filter, so root-session callback output is not proof of causal submitted-message identity.

---

### 6. Discovery

Host discovers providers via:

- Explicit configuration
- PATH / known command scan
- ACP Registry client (see [registry-integration](registry-integration.md))

Admission policy limits sessions, concurrent ops, and risky tool classes (detail in implementation SSOT).

**Readiness contract:**

- Preserve config → PATH → registry precedence and disabled suppression. Reject malformed enabled recipes, unsupported native IDs/args/protocols and unusable structural config rather than silently serving defaults.
- The native factory supports `dsh-native`, `codex-native`, `claude-native`; generic ACP uses `AcpProvider::from_config`. Registry discovery is not an installer or availability proof.
- Probes receive canonical cwd and verified `SessionOwner` from the same admission provenance. They perform bounded executable/initialize handshakes without a model prompt. dsh probes both ordinary and sealed deny-all recipes.
- Publish ready only after the successful handshake and confirmed temporary direct-child close, and only against the unchanged candidate identity. Failed/unconfirmed cleanup remains unavailable with retained evidence. No verified owner means no ready transition.
- Later launch/initialize/session failure invalidates that same health; a prompt-content timeout after initialization does not. Public setup followed by daemon/Host restart is the existing re-probe path, not a new retry daemon.
- Public health diagnostics contain static safe categories, never raw SDK/subprocess/config/env text. `GET /v1/daemon/agent-host/providers` keeps its existing wire fields.

---

### 7. Acceptance criteria (architecture level)

1. Daemon can start/stop host subsystem with drain semantics.
2. At least one ACP-backed session and one native adapter path under Managed-only rules.
3. No code path advertises daemon or host as ACP Registry agent.
4. Daemon API consumers use host-mediated operations only.

Crate file tree, trait signatures, route list, and test matrix: **Appendix** below.

---

### 8. dsh SDK runtime

The workspace dependency pin is authoritative for the SDK version. The
runtime contract is the SDK 0.2 line: configured command, then nonblank
`DSH_RUNTIME_BIN`, then PATH `dsh`; a bad explicit override fails without
fallback. Ordinary argv is `--profile sdk`; the pre-0.2 helper and SDK 0.1
compatibility fields are not supported.

The all-false permission scope uses an exclusively owned `DSH_HOME` and a
closed SDK-profile patch with the tool-producing services omitted, no user
profile/plugin/MCP overlays, native tools, no subagents and zero provider
retries. Before the first deny-all prompt, close the ordinary initialized
harness and initialize this sealed recipe. Retain the recipe and reject later
policy changes. Runtime proof covers zero advertised tools and unsolicited
shell/editor/run-code rejection without file/process side effects, including
a poisoned ordinary profile. This is model-tool denial, not an OS/network
sandbox; runtime persistence and model networking remain possible.

One cleanup owner retains the session and sealed-home lease through SDK close.
A caller's wait deadline neither aborts that owner nor proves the child stopped.
Confirmed direct-child exit permits completion; otherwise retain actionable
`Interrupted`/`cleanup_unconfirmed`. Restart without birth-verified identity
must not blindly kill a PID or claim process-tree cleanup.


### Appendix — Implementation detail (consolidated)

### 2. Crate Architecture

#### 2.1 Crate structure

```text
crates/nexus-agent-host/
├── AGENTS.md
├── Cargo.toml
└── src/
    ├── lib.rs                    # facade/provider traits and public re-exports
    ├── error.rs                  # HostError and HostResult
    ├── ids.rs                    # ProviderId, HostSessionId, HostOperationId
    ├── config.rs                 # AgentHostConfig, ProviderConfig, TimeoutConfig
    ├── core/
    │   ├── mod.rs
    │   ├── manager.rs            # HostManager + operation admission/lifecycle
    │   └── session.rs            # SessionRegistry + state transitions
    ├── capability/
    │   ├── mod.rs
    │   ├── model.rs              # HostOperation, HostEvent, descriptors
    │   └── negotiation.rs        # provider capability mapping
    ├── discovery/
    │   ├── mod.rs
    │   ├── catalog.rs            # ProviderCatalog
    │   ├── config.rs             # explicitly configured providers
    │   ├── path_scan.rs          # known native command lookup
    │   └── acp_registry.rs       # RegistryClient adapter
    ├── policy/
    │   ├── mod.rs
    │   └── admission.rs          # provider/capability/session gates
    ├── providers/
    │   ├── mod.rs
    │   ├── acp.rs                # AcpProvider via nexus-acp-host
    │   └── native_cli/
    │       ├── mod.rs
    │       ├── claude.rs
    │       ├── codex.rs
    │       ├── dsh.rs
    │       └── map_{claude,codex,dsh}.rs
    └── telemetry/
        ├── mod.rs
        └── events.rs
```

#### 2.2 Workspace dependencies

- Root `Cargo.toml`: `crates/nexus-agent-host` is a workspace member.
- `nexus-agent-host/Cargo.toml`: depends on the ACP boundary
  (`nexus-acp-host`), Nexus contracts/home layout, Tokio/streaming and serde
  support, discovery helpers, and the three native-provider SDK crates
  (`claude-codes`, `codex-codes`, `deepseek-harness-sdk`).
- `nexus-core/Cargo.toml`: depends on `nexus-agent-host` as the
  facade implementation behind the optional `provider-host` feature
  (`nexus-core-node` depends on `nexus-agent-host` directly for the napi
  projection); provider-specific Rust modules do not cross the
  `HostFacade` call boundary.
- `nexus42/Cargo.toml`: `nexus-agent-host` is an optional dependency enabled by the `cli` cohort feature set; the CLI still holds no direct provider-crate dependency.

#### 2.3 DTO sourcing

Use owned request/response DTOs in `nexus-agent-host`. Prefer generated `nexus-contracts` DTOs for API wire types once schemas exist; do not duplicate generated contracts in runtime API handlers after codegen.

---

### 3. Core Abstractions

#### 3.1 IDs and error types

```rust
pub type HostResult<T> = Result<T, HostError>;
pub type HostEventStream = Pin<Box<dyn Stream<Item = HostResult<HostEvent>> + Send + 'static>>;

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ProviderId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct HostSessionId(pub uuid::Uuid);

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct HostOperationId(pub uuid::Uuid);
```

#### 3.2 Core traits

```rust
#[async_trait]
pub trait ProviderAdapter: Send + Sync {
    fn descriptor(&self) -> ProviderDescriptor;
    async fn probe(&self, request: ProbeRequest) -> HostResult<ProviderHealth>;
    async fn launch(&self, spec: LaunchSpec) -> HostResult<ManagedSessionHandle>;
    async fn execute(
        &self,
        session: &ManagedSessionHandle,
        op: HostOperation,
    ) -> HostResult<HostEventStream>;
    async fn cancel(
        &self,
        session: &ManagedSessionHandle,
        op_id: HostOperationId,
    ) -> HostResult<()>;
    async fn shutdown(&self, session: ManagedSessionHandle) -> HostResult<()>;
    fn capabilities(&self) -> CapabilityDescriptor;
}

#[async_trait]
pub trait HostFacade: Send + Sync {
    async fn start(&self, config: HostStartConfig) -> HostResult<()>;
    async fn create_session(&self, request: CreateSessionRequest) -> HostResult<HostSession>;
    async fn exec(&self, session_id: HostSessionId, op: HostOperation) -> HostResult<HostEventStream>;
    async fn cancel(&self, op_id: HostOperationId) -> HostResult<()>;
    async fn health(&self) -> HostResult<HostHealth>;
    async fn shutdown(&self) -> HostResult<()>;
}
```

**Design note (R-002)**: Cancel and Health are control-plane actions, not execution operations. `HostOperation` contains only execution-scoped variants (`Prompt`, `SetModel`, `SetMode`). Cancel flows through `HostFacade::cancel()` / `ProviderAdapter::cancel()`. Health is a separate `HostFacade::health()` query.

#### 3.3 Request/response DTOs

```rust
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct HostStartConfig {
    pub config_path: PathBuf,
    pub workspace_root: PathBuf,
    pub max_sessions: usize,
    pub max_ops_per_session: usize,
    pub timeouts: TimeoutConfig,
    pub host_config: Option<AgentHostConfig>,
    pub probe_owner: Option<SessionOwner>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CreateSessionRequest {
    pub provider_id: ProviderId,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub mcp_servers: Vec<McpServerConfig>,
    pub metadata: serde_json::Value,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum HostOperation {
    Prompt {
        op_id: HostOperationId,
        content: Vec<HostContentBlock>,
    },
    SetModel {
        model: String,
    },
    SetMode {
        mode: String,
    },
}
```

#### 3.4 HostEvent enum

```rust
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum HostEvent {
    SessionCreated(SessionCreatedEvent),
    OpStarted(OperationStartedEvent),
    ThoughtDelta(TextDeltaEvent),
    MessageDelta(TextDeltaEvent),
    ToolCall(ToolCallEvent),
    ToolCallUpdate(ToolCallUpdateEvent),
    PlanUpdate(PlanUpdateEvent),
    Status(StatusEvent),
    OpFinished(OperationFinishedEvent),
    OpFailed(OperationFailedEvent),
    SessionStopped(SessionStoppedEvent),
}
```

#### 3.5 Capability descriptor

```rust
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CapabilityDescriptor {
    pub text_prompt: bool,
    pub streaming: bool,
    pub cancellation: bool,
    pub session_restore: bool,
    pub structured_tool_calls: bool,
    pub mcp_http: bool,
    pub mcp_sse: bool,
    pub mcp_stdio: bool,
    pub images: bool,
    pub audio: bool,
    pub embedded_context: bool,
    pub set_model: bool,
    pub set_mode: bool,
    pub diagnostics: bool,
}
```

Negotiation happens at session creation:
1. Merge static provider descriptor with ACP initialize response or native descriptor.
2. Apply host policy deny/allow toggles.
3. Validate requested `CreateSessionRequest` features.
4. Store negotiated descriptor on `HostSession`; later descriptor-gated ops check it before provider dispatch. `SetModel` is the documented exception: it is dispatched to the provider, which discovers a Model config option per operation (§13.3).

**Truthfulness invariant (D-003)**: The descriptor must never claim capabilities that the adapter cannot deliver. If `AcpProvider` cannot implement `SetModel`/`SetMode`, the static descriptor must not claim them. See §4.1.4 for graceful fallback.

#### 3.6 Provider catalog entry

```rust
pub struct ProviderCatalogEntry {
    pub provider_id: ProviderId,
    pub display_name: String,
    pub protocol_kind: ProtocolKind, // Acp | NativeCli
    pub launch: LaunchStrategy,
    pub source: DiscoverySource,     // Config | PathScan | AcpRegistry
    pub trust: TrustLevel,           // Explicit | Registry | LocalPath
    pub capabilities: CapabilityDescriptor,
    pub health: ProviderHealth,
}
```

---

### 4. Provider Implementations

#### 4.1 ACP provider

The ACP provider uses the official Rust SDK through `nexus-acp-host`; it does
not implement a second JSON-RPC stack.

##### 4.1.1 Lifecycle

1. A caller resolves and spawns the provider process and constructs
   `nexus_acp_host::AcpSdkAdapter::with_connection(...)` from its stdio.
2. `AcpProvider::new(...)` installs the unconditional ACP deny callback and owns
   the connected adapter plus its session map.
3. `probe()` performs a bounded `initialize` handshake.
4. `launch()` creates an ACP session and stores the ACP session id and returned
   configuration options.
5. `execute()` maps normalized prompt/model/mode operations to ACP. Prompt
   execution calls `NexusAcpClient::stream_prompt()` and yields a
   `HostEventStream` with exactly one terminal event.
6. Permission requests are denied by the installed stateless callback and
   surfaced as permission-result stream updates.
7. `cancel()` calls `NexusAcpClient::cancel()` for the session; `shutdown()`
   removes that session from provider tracking.

##### 4.1.2 Streaming transport

`AcpSdkAdapter::stream_prompt()` drives the SDK `ActiveSession::read_update()`
loop on `LocalSetBridge` and exposes Nexus-owned `AcpStreamUpdate` values over a
Tokio channel. `AcpProvider` maps those DTOs to `HostEvent` variants; SDK schema
types do not cross the `nexus-acp-host` boundary.

**ACP event → HostEvent mapping (D-006)**:

| ACP `session/update` content | HostEvent variant |
|---|---|
| `thinking` | `ThoughtDelta` |
| `text` | `MessageDelta` |
| `tool_use` | `ToolCall` |
| `tool_result` | `ToolCallUpdate` |
| `plan` / `reasoning` | `PlanUpdate` |

Handle partial line buffering for JSON-RPC newline-delimited messages. Each prompt produces exactly one terminal `OpFinished` or `OpFailed`.

##### 4.1.3 Permission handling (D-002)

ACP providers can request permissions (`session/request_permission`) with allow/reject options. Every request is denied by design: no trusted, independent grant surface exists for an ACP request.

1. The handler answers `Deny` for every request and never returns `Approve`; admission and workspace bounds constrain execution. An explicit `PromptPermissionScope` is ignored by the ACP provider and rejected by `claude`/`codex` native providers (`dsh` accepts only the all-false deny-all scope), so it never grants a protocol request.
2. The peer's tool title/kind is never authorization input.
3. Denial maps to the protocol as `RejectOnce` (falling back to `RejectAlways` only when no once-rejection option is offered, otherwise cancelling). `build_permission_response` still constructs `AllowOnce` for a caller that holds a real decision, but the runtime handler has none.
4. Emit a `ToolCallUpdate` host event so the caller knows a permission decision was made.

The TS provider (`packages/nexus-provider-acp`) follows the same policy: it denies (`RejectOnce`, or cancel when absent) and grants nothing.

**Boundary note**: Nexus host-tool `permissions.toml` (`crates/nexus-core/src/owner/capabilities.rs`) is independent of ACP: it governs Nexus-owned host tools at Gate 4 admission and is never read for ACP `request_permission`. See [the stateless ACP permission boundary ADR](../../../.agents/adr/implemented/architecture/2026-12-10-acp-stateless-permission-boundary.md).

##### 4.1.4 SetModel/SetMode graceful fallback (D-003)

When a provider does not support model/mode changes at the SDK level:
- **Option A (implement with fallback)**: use ACP SDK config-option APIs. If the provider rejects with protocol error (-32603 or -32602), apply graceful fallback — emit `Status` warning and continue with default (only when `allow_model_fallback = true`). Borrowed from OpenDesign `acp.ts` model switching pattern.
- **Option B (remove claim)**: keep `set_model = false` and `set_mode = false` in the static descriptor when the adapter cannot deliver them. A later upgrade needs its own implementation and test; it must not be inferred from initialize alone.

**Key constraint**: the descriptor must never claim what the adapter cannot deliver.

#### 4.2 Native CLI provider (Wave 1: Claude Code)

##### 4.2.1 Multi-turn session support (D-001)

`ClaudeCliProvider` supports two operating modes for session continuity:

**Per-invocation mode** (`persistent = false`, default):
- Each `execute()` spawns a new child process with `--print`.
- Multi-turn continuity is best-effort via `--session-id` (first call) and `--resume` (subsequent calls).
- Stdin is closed after writing the prompt; the child exits after responding.
- Suitable for stateless single-turn use cases.

**Persistent mode** (`persistent = true`, via `new_persistent()`):
- First `execute()` spawns a child process and stores `PersistentHandles { child, stdin, stdout, pid }` in `NativeSession`.
- Stdin and stdout are wrapped in `Arc<Mutex<>>` for shared access between the session state and the event stream.
- Subsequent `execute()` calls write the prompt to the existing stdin and read the response from stdout until an empty-line delimiter (`\n\n`).
- `shutdown()` kills the child process with a `shutdown_ms` timeout, preventing zombies.
- `cancel()` is a no-op in persistent mode (the child stays alive between operations).
- Same PID is observable across executes within a session (tested: NT1.1).
- Shutdown kills the child and the process is confirmed dead (tested: NT1.2).

Lifecycle:
1. `launch()` creates a `NativeSession` with `claude_session_id` (UUID) and empty `persistent_handles`.
2. First `execute()` in persistent mode: spawns child, takes stdin/stdout, stores `PersistentHandles`, writes prompt to stdin, reads delimited response from stdout.
3. Subsequent `execute()` in persistent mode: checks `is_alive()`, if alive reuses stdin/stdout; if dead, clears stale handles and spawns a new child.
4. `shutdown()`: removes session, kills alive persistent child with timeout.

**Resolved question**: Claude CLI `--print` mode is single-turn; persistent mode uses a delimiter protocol (empty line marks end-of-response) to enable multi-turn with a long-lived child process. Per-invocation mode uses `--resume`/`--session-id` for best-effort continuity when a persistent child is not available.

##### 4.2.2 Streaming normalization

- Normalize stdout lines/chunks to `MessageDelta`.
- Stderr lines become `Status` warnings unless the process exits non-zero.
- Tool-call visibility: native CLI output is unstructured in Wave 1; report `structured_tool_calls = false` in `CapabilityDescriptor`.
- Cancellation: send child kill/termination sequence; map to `OperationCancelled` when host-initiated.

Each native adapter should follow the per-provider stream adapter pattern (borrowed from OpenDesign's `claude-stream.ts`, `copilot-stream.ts`, `qoder-stream.ts`): spawn → attach → stream events → handle error/timeout → cleanup.

##### 4.2.3 Wave 1 constraints

- Default command lookup: `claude` on PATH, overridable in config.
- Default mode: non-interactive single-turn prompt through configured args (verified: `--print`).
- Wave 1 capability reporting is intentionally narrower than ACP: managed subprocess ownership, prompt execution, cancellation by process termination, stdout/stderr event normalization, health/probe, and configured model/args/env.
- Future native providers (Codex, Gemini, OpenCode, etc.) follow the same per-provider adapter pattern with their own normalization modules. **Durable roadmap:** DR-14.

---

### 5. Discovery

#### 5.1 Three-source discovery

Discovery is deterministic and ordered:

1. **Static config** from `{NEXUS_HOME}/agent-host/config.toml`: explicit provider IDs, protocol kind, command template, args/env, allow/deny state, timeout/concurrency overrides.
2. **PATH scan** for known native commands: Wave 1: `claude` only. Later waves: `codex`, `gemini`, `opencode`, `cursor`, `kimi`, etc. (DR-14). Use cross-platform probe (DF-26: `which::which()` crate for PATH resolution, with manual fallback scan). **Windows note**: the `which` crate handles `PATHEXT` extensions (`.exe`, `.cmd`, etc.) automatically. Edge cases with custom shell integrations or non-standard PATH separators fall back to a manual directory scan.
3. **ACP registry** via `nexus_acp_host::RegistryClient`: include registry entries with runnable distributions for current platform, annotate as `protocol_kind = acp`, preserve registry metadata and trust source.

#### 5.2 Deduplication rules

- Explicit config wins over PATH, PATH wins over registry aliases.
- Disabled config entries suppress matching auto-discovered entries.
- **ACP-vs-native coexistence (R-004, R-008)**: dedupe applies per `provider_id`, not per agent identity. ACP registry and PATH scan produce different provider IDs (e.g., `claude` from registry vs `claude-native` from PATH), so both can coexist. When the same agent has both ACP and native entries and no explicit config, ACP registry entry takes priority (protocol-rich). Explicit config can suppress either or both.

#### 5.3 Per-agent config

Each provider can have: model, custom args/env, MCP config, and concurrency limits. This pattern is validated by Multica's per-agent configuration model (see §11).

---

### 6. Session and Operation Lifecycle

#### 6.1 Session state machine

```text
Created
  -> Starting
  -> Ready
  -> Busy(op_id)
  -> Ready
  -> Stopping
  -> Stopped

Busy(op_id) -> Cancelling(op_id) -> Ready | Stopped
Starting | Busy | Cancelling | Stopping -> ErrorRecoverable | ErrorTerminal
ErrorRecoverable -> Starting     # only when restart policy permits
ErrorTerminal -> Stopped         # new explicit session required
```

Rules:
- One active op per session in Wave 1.
- `exec(Prompt)` requires `Ready` and transitions to `Busy`.
- `cancel(op_id)` requires `Busy(op_id)` and transitions to `Cancelling`.
- Provider process exit during `Busy` is `ErrorRecoverable` only if no host state is corrupted and retry caps allow; otherwise `ErrorTerminal`.
- Every path out of `Busy` emits one terminal host event.
- `shutdown()` transitions all sessions through `Stopping` and drains with configured grace timeout.

#### 6.2 Error handling taxonomy

| Host error | ACP mapping | Native mapping |
|---|---|---|
| `ProviderUnavailable` | registry entry unavailable, missing command, health probe failed | command absent on PATH |
| `LaunchFailed` | spawn/stdio/SDK connection setup failed | process spawn failed |
| `CapabilityUnsupported` | initialize capabilities or config options lack required feature | native descriptor lacks operation |
| `PolicyDenied` | permission outcome denied by host policy | command/provider/capability denied |
| `OperationTimeout` | stage timeout around initialize/session/prompt/shutdown | process timeout |
| `OperationCancelled` | ACP cancel acknowledged or host cancelled stream | host killed/cancelled process |
| `ProviderProtocolError` | invalid ACP response, SDK protocol error, unexpected stop | malformed native output |
| `InternalHostError` | registry/session/op invariant violation | same |

`HostError` carries `provider_id`, optional `session_id`, optional `op_id`, `category`, `message`, and optional `source` string safe for local logs.

#### 6.3 HostManager shutdown (D-007)

`HostManager::shutdown()` must call `ProviderAdapter::shutdown()` for all active sessions before clearing state:

1. Iterate all active sessions.
2. For each session, call the corresponding `ProviderAdapter::shutdown()`.
3. Wait up to `shutdown_ms` per session (from `TimeoutConfig`).
4. Force-kill any surviving processes.
5. Only then clear session registry and provider mappings.

#### 6.4 AdmissionPolicy enforcement (D-008)

`AdmissionPolicy` methods must be called in `create_session()` and `exec()`:

**In `create_session()`**:
- `admission.check_provider(&request.provider_id)` — verify provider is allowed.
- `admission.check_session_limit(session_count)` — enforce `max_sessions`.

**In `exec()`**:
- `admission.check_ops_per_session(active_ops)` — enforce `max_ops_per_session`.
- `admission.check_before_exec(&session, &op)` — verify capability and policy.

On denial, return `HostError::PolicyDenied` with descriptive message. Default policy is permissive (`unknown_provider = "allow"`); enforcement only activates when explicitly configured.

---

#### 6.5 Actor admission and lifecycle leases

Stored Actor admission and per-Character fencing are owned by `nexus-core`
(`CoreService`), not by the transport. Current facts:

- **Admitted identity.** `AdmittedActor` (`Creator` / `Character`) is opaque:
  no `Serialize`/`Deserialize`, so a serialized context can never be replayed
  as authority. `classify_pair` accepts only the both-present or both-absent
  `actor_ref`/`viewpoint` pair; a partial pair is a stable input rejection.
  `CoreActorAdmission` (and `CoreService::admit_actor`) admit against stored
  ownership only — active owned Character, active owned World, active binding
  in the World — and load the bounded admitted `KnowledgeView`. The trusted
  owner recorded on the context is the verified caller, never a payload claim.
- **Non-blocking fences.** The per-Character fence (`ActorFenceTable`) is two
  layers — an in-process `RwLock` and an OS shared/exclusive file lock. Both
  layers are acquired with `try_*` only: an outstanding activity refuses a
  transition and an outstanding transition refuses an activity with the same
  observable `character_busy` refusal. Nothing waits on a provider or another
  core; contention is observable, never parked.
- **Leases.** `CoreService::acquire_actor_activity` owner-checks before
  allocating a fence, takes the shared lease non-blockingly, and re-reads the
  Character status/`lifecycle_epoch` under the fence, so the pair is exact for
  the lease lifetime (inactive → `character_inactive`). The caller holds an
  `ActorActivityLease` through every DB/file/provider/terminal-capture effect;
  drop releases both layers. `acquire_character_transition` takes the
  exclusive lease for archive/restore and re-reads the pre-transition epoch
  under the fence; the committed epoch is written back onto the lease so
  hosts retire old-epoch sessions only after a **material** transition.
- **Stale sessions.** An indexed session whose stored `lifecycle_epoch` no
  longer matches the epoch re-read under a fresh activity lease is
  `actor_session_stale` and is denied before any provider effect.
- **Fail-closed storage binding.** `CoreService::open_with_expected_binding`
  refuses an open whose resolved workspace database is not the one the caller
  already bound (`auth_required` before any pool is initialized or joined) —
  a moved active selection can never be served out of a second database.
  Every subsequent operation re-verifies the on-disk selection
  (`verify_selected_context` is the only staleness enforcement; an open-scoped
  generation alone never proves freshness).

#### 6.6 Core Host authority and provider multiplex

- **Provider selection.** `compose_provider_port` selects the owning
  provider port once per session from the Rust-admitted catalog entry
  (protocol/launch agreement is checked before any provider call) and retains
  that owner: later calls never reselect by payload and never probe or fall
  back to a second adapter after an effect. Claude/Codex/DSH run on the
  maintained Rust native adapters in both TS-service and Rust consumers;
  ACP sessions use the stable-v1 TS SDK callback (or the retained Rust ACP
  adapter). DSH reports cancellation as not-supported and performs no cancel
  RPC.
- **Single Host owner.** `CoreService::open_host` composes the one
  Host authority per open service: a started `HostManager`, the composed
  provider port, and the process-lifetime Actor session registry
  (`HostHandle`). An established-owner slot admits exactly one authority —
  a second `open_host` is a typed `owner_busy` rejection, a failed start
  releases the slot, a confirmed close frees it, and an unconfirmed close
  keeps it held.
- **Authority admission.** Every `HostHandle` method verifies the principal
  first (`verify_principal`: open/closing state, principal identity, and the
  on-disk active creator/workspace selection), so the authority is
  single-owner per open: legacy sessions (never indexed) are owned by the
  verified open identity by design. Indexed and retired Actor sessions carry
  their own stored owner gate — list, get-session, and get-operation are
  owner-scoped and foreign rows are invisible; a stale-epoch prompt is
  denied before any provider effect; `set_model`/`set_mode` are rejected on
  Actor-indexed sessions and routed into the real Host for legacy sessions.
  Character prompts hold the P2 activity lease through the server-owned
  drain and terminal settle.
- **Private journal identity.** The durable JS-provider journal is owned by
  `CoreService` (`journal_provider_write_internal`, `provider_operation_row_internal`,
  `forget_provider_session_internal`, `settle_provider_orphans`); no pool
  handle leaves the service. Journal rows are write-once attributed: the
  identity columns (`session_id`, `provider_id`) are set at the first insert
  and a later status update never re-attributes the operation. An
  already-terminal status is never downgraded. On open, orphaned
  non-terminal operations settle to `interrupted` before the host accepts new
  work, so a restart never re-dispatches a journaled operation and the prior
  active op stays queryable without re-executing provider work. A terminal
  consumed from the provider during a journal failure is retained and
  re-delivered exactly once after the journal retry succeeds.

### 7. Policy and Security

#### 7.1 Admission policy

Host-level admission gates run before provider launch and before operation dispatch:
- Provider allow/deny
- Capability allow/deny
- Workspace root check
- Concurrency limits (max sessions, max ops per session)

Admission is one of four structural execution boundaries: service/loopback/desktop **authentication** (product access), canonical **workspace bounds** (§7.3), host **admission** above, and per-prompt **`PromptPermissionScope`** (§4.1.3). The first three bound ACP sessions; an explicit `PromptPermissionScope` is ignored by the ACP provider and rejected by `claude`/`codex` native providers (`dsh` accepts only the all-false deny-all scope), so it grants nothing. Nexus host-tool `permissions.toml` admission (`crates/nexus-core/src/owner/capabilities.rs`) is separate from ACP provider permission handling. Live sessions are managed through `/v1/daemon/agent-host/sessions` via `NexusClient` (`createAgentHostSession`, `listAgentHostSessions`, `getAgentHostSession`, `shutdownAgentHostSession`), surfaced in Settings → Agent → Live Sessions with an explicit refresh control and shutdown confirmation; there is no CLI session cache or Web permission editor.

#### 7.2 Tool risk classification (D-005) — retired 2026-12-10

The former `ToolRisk` / `AutoToolRiskClassifier` regex heuristic (borrowed from OpenDesign `classifyConnectorToolSafety()`) has no runtime consumer: ACP denies every permission request, and native CLI providers reject explicit permission scopes (`dsh` excepts only the all-false deny-all scope) rather than classifying tool risk. `capability/risk.rs`, the `HostPermissionResolver`, and `PermissionOutcome` were removed. The unused `policy.unknown_tool_risk` configuration field was also removed; admission policy contains only `unknown_provider` and `allow_model_fallback`. This is an intentional pre-1.0 wire break: clients must omit `unknown_tool_risk` from `PUT /v1/daemon/agent-host/config`, which now rejects it as an unknown policy key. Native TOML remains tolerant and drops the retired key on the next save.

#### 7.3 Path traversal protection (D-011)

Config paths are validated against directory traversal attacks:

1. `workspace_root` in `CreateSessionRequest`: must be absolute, must not escape above a configured trust boundary (default: current user's home directory or the workspace root passed to `HostManager::start()`).
2. `config_path` in `HostStartConfig`: must be under `{NEXUS_HOME}/agent-host/` or an explicitly allowed path.
3. Use `std::path::canonicalize()` for resolution and prefix checking.
4. Return `HostError::PolicyDenied` for traversal attempts.

#### 7.4 API input validation (D-010)

Parse session ID path parameters as `uuid::Uuid` at the handler boundary. Return 400 for invalid IDs, 404 for valid UUIDs that don't match any session.

---

### 8. Streaming and Event Transport

#### 8.1 Design

The daemon exposes a single `HostEvent`-based SSE endpoint (`GET /v1/daemon/agent-host/sessions/{id}/events`) that relays provider-side events to HTTP clients. The transport between provider and daemon is provider-specific:

- **ACP provider**: JSON-RPC 2.0 over newline-delimited stdio via `ActiveSession::read_update()`. The `AcpProvider` adapter manages this internally. The daemon relay consumes `HostEventStream` and publishes as SSE.
- **Non-ACP provider (e.g., native CLI)**: provider-adapter-specific transport (subprocess stdio, named pipes, etc.). Each native adapter normalizes its output into `HostEvent` variants per the per-provider stream adapter pattern (§4.2.2).

Both paths converge on the same `HostEventStream` type, so the SSE relay is provider-agnostic.

#### 8.2 Streaming adaptation status

The streaming path is shipped: `NexusAcpClient::stream_prompt()` exposes
Nexus-owned updates, `AcpProvider::stream_update_to_event()` maps text,
thought, tool-call, tool-update, plan, permission-result, and stopped updates,
and `HostManager` relays the normalized events to SSE subscribers.

#### 8.3 Timeout enforcement (D-004)

All provider operations are bounded by `TimeoutConfig` values via `tokio::time::timeout()`:

| Operation | Timeout config key |
|---|---|
| `probe()` | `launch_ms` |
| `launch()` | `launch_ms` + `initialize_ms` (two-stage) |
| `execute()` | `prompt_ms` |
| `shutdown()` | `shutdown_ms` (drain timeout with force-kill fallback) |

On timeout: cancel the operation and emit `OpFailed` with `error_category = "timeout"`.

---

### 9. Configuration

#### 9.1 Config location

```text
{NEXUS_HOME}/agent-host/config.toml
{NEXUS_HOME}/agent-host/events/             # optional JSONL event traces by run/session
```

Use `nexus-home-layout` helpers for path resolution. Do not hardcode paths.

#### 9.2 Config contract

```toml
max_sessions = 4
max_ops_per_session = 1

[timeouts]
launch_ms = 15000
initialize_ms = 15000
session_ms = 30000
prompt_ms = 180000
shutdown_ms = 5000

[policy]
unknown_provider = "deny"        # deny | allow
allow_model_fallback = true

[[providers]]
id = "claude-native"
protocol = "native_cli"
command = "claude"
args = ["--print"]
enabled = true
```

Stage-level timeout defaults (15s init, 180s prompt) are validated production defaults borrowed from OpenDesign `acp.ts`.

#### 9.3 Session persistence

`HostManager` owns live sessions in memory. ACP and native sessions have no host-level persistence; shutting down the host releases them. Users inspect and shut down live sessions through `/v1/daemon/agent-host/sessions`.

---

### 10. Host API routes

The serving host reaches the agent host through `HostFacade` only. `apps/nexus-service` (`routes.ts` + `provider.ts`/`discovery.ts`) serves this route family over `nexus-core` (`provider-host` feature) / `nexus-core-node`:

#### 10.1 API routes

| Method | Route | Purpose |
|---|---|---|
| `GET` | `/v1/daemon/agent-host/health` | report agent-host health |
| `GET` | `/v1/daemon/agent-host/providers` | list the route-facing provider catalog |
| `POST` | `/v1/daemon/agent-host/scan` | scan registry-known and native providers on local `PATH` |
| `POST` | `/v1/daemon/agent-host/sessions` | create managed session |
| `GET` | `/v1/daemon/agent-host/sessions` | list managed sessions and health |
| `GET` | `/v1/daemon/agent-host/sessions/{id}` | get one managed session |
| `POST` | `/v1/daemon/agent-host/sessions/{id}/operations` | execute prompt or config op |
| `POST` | `/v1/daemon/agent-host/operations/{operation_id}` | cancel active operation; the final path segment is the bare operation id |
| `GET` | `/v1/daemon/agent-host/sessions/{id}/events` | SSE event stream |
| `DELETE` | `/v1/daemon/agent-host/sessions/{id}` | shut down one session (must not shut down entire host) |

The cancel route carries the bare operation id as its final path segment.
`apps/nexus-service/src/routes.ts:432` registers
`POST /v1/daemon/agent-host/operations/:operation_id` and passes the captured
segment straight to `cancelProviderOperation`, which validates it with
`parseUuid(operationId, 'operation_id')` (`apps/nexus-service/src/provider.ts:551`):
a segment that is not a UUID — including a `:cancel`-suffixed id — is rejected
with `400 invalid_input`. Clients therefore send
`/v1/daemon/agent-host/operations/{operation_id}`; the bare-id call and its
`{ operation_id, status: 'cancelled' }` reply are asserted by
`apps/nexus-service/tests/actor-http.test.mjs:983`.

---

### 11. Reference: Multica

Multica is a reference architecture only. Its daemon role maps to `apps/nexus-service` over `nexus-core` / `nexus-core-node`, with `nexus-agent-host` below the `HostFacade` boundary.

**Source**: <https://github.com/multica-ai/multica> (Go server + local daemon)

Multica is an open-source AI-native team collaboration platform that wraps multiple coding agents (Claude Code, Codex, Gemini CLI, etc.) with a Linear-style Kanban UI.

#### 11.1 Daemon architecture

- Local daemon scans `PATH` for known agent CLI commands on startup.
- Registers the machine as a "Runtime" (compute environment) with the cloud server.
- **Dual transport**: WebSocket (real-time priority) + HTTP polling (reliable fallback). This informs Nexus's SSE + polling approach.
- Receives task assignments from server → claims tasks → executes via local agent CLIs → streams progress → reports completion/failure.

#### 11.2 Task lifecycle

- `POST /api/daemon/runtimes/{id}/tasks/claim` — atomically claim next queued task.
- `POST /api/daemon/tasks/{id}/start` — mark task as running.
- `POST /api/daemon/tasks/{id}/progress` — report execution progress (streaming updates).
- `POST /api/daemon/tasks/{id}/messages` — batch report agent execution messages.
- `POST /api/daemon/tasks/{id}/complete` — mark done with output, branch, session info.
- `POST /api/daemon/tasks/{id}/fail` — mark failed with error and failure reason.
- `POST /api/daemon/tasks/{id}/session` — persist session_id + work_dir mid-execution (crash recovery).
- `GET /api/daemon/tasks/{id}/status` — check if task was cancelled during execution.
- `POST /api/daemon/runtimes/{id}/recover-orphans` — mark previously-running tasks as failed (daemon restart recovery).

#### 11.3 Patterns borrowed

| Pattern | Nexus mapping |
|---|---|
| Local daemon as session orchestrator | `apps/nexus-service` + `nexus-core` orchestration over `nexus-agent-host` `HostManager` |
| PATH scan discovery for known CLI commands | `discovery/path_scan.rs` |
| Provider catalog with trust metadata | `ProviderCatalogEntry` |
| Managed task/session state with deterministic terminal events | Session state machine (§6.1) |
| Per-agent config (model, env, args, MCP, concurrency) | `[[providers]]` TOML config |
| Orphan recovery (daemon restart) | `HostManager::shutdown()` drain (§6.3) |
| Task lease + atomic claim | Future multi-session concurrent execution — DR-16 |
| Skills injection (Markdown instructions) | Future "pre-session context injection" — DR-16 |

#### 11.4 Architecture mapping

```
Multica Runtime          ≈ apps/nexus-service + nexus-core  (Daemon API wire family + lifecycle)
Multica Agent Protocol   ≈ ProviderAdapter        (ACP SDK / native CLI)
Multica event model     ≈ HostEvent + SSE relay  (unified event stream)
Multica task lifecycle   ≈ HostSession state machine (managed-only)
```

#### 11.5 Known supported CLI agents

Claude Code (`claude`), Codex CLI, GitHub Copilot CLI, Gemini CLI, Kimi CLI, Kiro CLI.

---

### 12. Reference: OpenDesign

**Source**: <https://github.com/nexu-io/open-design/tree/main/apps/daemon/src>

OpenDesign is a TypeScript daemon implementing multi-agent ACP communication with a rich connector/tool ecosystem.

#### 12.1 ACP adapter (`acp.ts`)

- `detectAcpModels()`: spawns agent → initialize → session/new → reads `models` from response → returns model list.
- `attachAcpSession()`: full session lifecycle manager — initialize → session/new → optional set_model → session/prompt → stream updates → result.
- `createJsonLineStream()`: newline-delimited JSON-RPC parser that feeds chunks and handles partial lines.
- `buildAcpSessionNewParams()`: constructs `session/new` params with resolved `cwd` and normalized MCP server configs.
- **Stage-level timeouts**: `DEFAULT_TIMEOUT_MS = 15_000` (initialization), `DEFAULT_STAGE_TIMEOUT_MS = 180_000` (prompt/execution). Each RPC stage gets its own timer.
- **Model switching graceful fallback**: if `session/set_model` fails with -32603 or -32602, falls back to default model and proceeds with prompt. This is the pattern adopted for Nexus D-003.
- **Permission outcome selection**: OpenDesign's `choosePermissionOutcome()` (`approve_for_session > allow_always > allow_once`) was evaluated during design; Nexus deliberately does **not** adopt persistent session/always grants. No runtime ACP path approves; `build_permission_response` still constructs `AllowOnce` when a real decision exists (§4.1.3).

#### 12.2 Multi-provider stream adapters

- `claude-stream.ts`, `copilot-stream.ts`, `qoder-stream.ts`: per-provider stream normalization.
- All adapters follow the same contract: spawn → attach → stream events → handle error/timeout → cleanup.
- This is the pattern adopted for Nexus native CLI provider normalization (§4.2.2).

#### 12.3 Connector system (`connectors/`)

- `catalog.ts`: connector catalog with tool safety classification.
  - `ConnectorToolSafety { sideEffect, approval, reason }` — three axes: `read`/`write`/`destructive` × `auto`/`confirm`/`disabled`.
  - `classifyConnectorToolSafety()`: regex-based auto-classification. Checks tool name/description for destructive hints → disabled; write hints → confirm; read hints → auto. Default is write/confirm for unknown tools.
  - `isRefreshEligibleConnectorToolSafety()`: only `read + auto` tools can be auto-refreshed.
- `service.ts`: connector service managing lifecycle and state.
- `routes.ts`: API routes for connector CRUD.

This classification was evaluated for Nexus tool risk (D-005) but retired: no runtime consumer remained (§7.2).

#### 12.4 Provider-agent architecture (`agents.ts`)

- Agent definitions with provider identity, capabilities, and configuration.
- Multi-agent concurrent execution support.

#### 12.5 Patterns borrowed

| Pattern | Nexus mapping |
|---|---|
| Stage-level timeouts (15s init, 180s prompt) | `TimeoutConfig` defaults (§9.2) |
| Graceful model fallback | D-003 SetModel/SetMode (§4.1.4) |
| Auto tool-risk classification | Not adopted; retired, no runtime consumer (§7.2) |
| Deny-by-design ACP permission responses | No trusted grant surface; admission constrains execution and explicit scopes grant nothing (§4.1.3) |
| Per-provider stream normalization | Native CLI adapter pattern (§4.2.2) |
| Tool execution via host mediation | core tool execution (`crates/nexus-core/src/owner/capabilities.rs`) |
| One process per managed provider session | `ManagedSessionHandle` + session state machine |

---

### 13. ACP Protocol Findings

#### 13.1 Transport

ACP is JSON-RPC 2.0 over newline-delimited stdio in current mainstream deployments. This repo must use the official Rust SDK via `nexus-acp-host`, not a hand-rolled parser.

#### 13.2 Lifecycle

Real lifecycle: `initialize → session/new | session/load → session/prompt → session/update* → stop reason`.

#### 13.3 Initialize negotiation

Negotiates: `protocolVersion`, `clientCapabilities`, `clientInfo`, `agentCapabilities`, `agentInfo`, and `authMethods`.

Runtime-relevant ACP capabilities:
- Session loading (`loadSession`)
- Prompt content modalities
- MCP transport capabilities
- Session config options for mode/model
- Cancellation
- Permission requests

`nexus-agent-host` merges its static descriptor with the initialize
`agentCapabilities` it actually receives: `loadSession` controls
`session_restore`, prompt modalities control `images` / `audio` /
`embedded_context`, and MCP transports control `mcp_http` / `mcp_sse`.
Protocol-baseline fields (text prompts, streaming, cancellation, structured
tool calls, `set_mode`, diagnostics) remain static. `set_model` remains
`false` in the descriptor as a session-creation advertisement only. A
per-operation `SetModel` is dispatched to the provider without a descriptor
gate; it succeeds when the connected agent exposes a Model config option and
otherwise fails `CapabilityUnsupported`. Apart from that per-operation
dispatch, an unadvertised runtime capability is negotiated to `false`, never
silently upgraded.

#### 13.4 Permission requests

ACP providers can request permissions (`session/request_permission`) with allow/reject options. Host policy must choose deterministic outcomes in managed-only mode. See §4.1.3 for the full handling flow.

#### 13.5 ACP registry

- Many mainstream agents are listed: Claude Agent, Codex CLI, Gemini CLI, Cursor, Cline, OpenCode, Kimi CLI, Qwen Code, Kiro CLI, OpenHands, Docker cagent, etc.
- `nexus-acp-host::registry::RegistryClient` fetches and caches `https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json`.
- `nexus-agent-host` consumes the registry via discovery, not by duplicating registry models.

---

### 14. Design Review Decisions

These decisions remain authoritative.

#### R-001: ACP streaming bridge [MEDIUM — RESOLVED]

`NexusAcpClient::stream_prompt()` now wraps the SDK
`ActiveSession::read_update()` path behind Nexus-owned `AcpStreamUpdate` DTOs
and `LocalSetBridge`; `AcpProvider` maps that stream to `HostEvent`.

#### R-002: Cancel and Health are not operations [MEDIUM — RESOLVED]

Removed `HostOperation::Cancel` and `HostOperation::Health` from the enum. Cancel flows through `HostFacade::cancel()`. Health is `HostFacade::health()`.

#### R-003: Permission delegation to existing policy [MEDIUM — SUPERSEDED 2026-12-10]

The original `PermissionPolicy` delegation was never wired into production. ACP permission requests are now denied by design: admission and workspace bounds constrain execution without granting them, and ACP ignores `PromptPermissionScope`. `nexus-acp-host::PermissionPolicy` plus the `acp policy|permission` CLI groups are deleted. See §4.1.3, §7.1, and the 2026-12-10 stateless ACP permission boundary ADR.

#### R-004: Claude CLI command name ambiguity [LOW — RESOLVED]

ACP registry lists "Claude Agent" (ACP wrapper), native CLI is "Claude Code" (`claude` binary). Different `provider_id` values prevent collision: `claude` (registry) vs `claude-native` (PATH). See §5.2.

#### R-005: Claude CLI args placeholder [LOW — RESOLVED]

Verified: `--print` is the correct non-interactive flag. `ClaudeCliProvider::default_config()` uses `vec!["--print".to_string()]`.

#### R-006: Tool risk auto-classification extension [LOW — RETIRED 2026-12-10]

No runtime path consumed `ToolRisk` / `AutoToolRiskClassifier` after ACP became deny-only, so the classifier was removed. See §7.2.

#### R-007: Session persistence reserved [LOW — RESOLVED]

Wave 1 in-memory only under `HostManager`. The retired ACP session cache was deleted on 2026-12-10; live sessions are listed and shut down via `/v1/daemon/agent-host/sessions`. See §9.3.

#### R-008: ACP-vs-native coexistence [LOW — RESOLVED]

Dedupe per `provider_id`, not per agent identity. Both can coexist with distinct IDs. See §5.2.

---

*Authoritative SSOT for `nexus-agent-host` subsystem design.*

## Invariants

The normative constraints for this surface are stated in §Current state; a change must not break them.

## Where it lives

- `apps/nexus-service`
- `crates/nexus-agent-host`
- `apps/nexus-service/src/routes.ts`
- `apps/nexus-service/src/provider.ts`
- `apps/nexus-service/tests/actor-http.test.mjs`
- `crates/nexus-core/src/owner/capabilities.rs`

## Change obligations

Any change that alters the behavior, paths, contracts, or commands described in §Current state updates this page in the same PR.
