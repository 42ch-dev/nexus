# ACP Client Integration — Technical Specification

## Scope

The shipped Rust ACP client adapter: the `agent-client-protocol` pin, the Nexus-owned DTO boundary, host/service composition, provider callbacks, and the retired daemon topology that no longer applies.

## Current state

**Status:** Shipped. ACP transport and owned-process lifecycle are owned by `agents-hub 0.6.2` (resolving `agent-client-protocol 5.10.0` with `default-features = false`; stable-v1 API; no unstable v2 features, no `agent-client-protocol-rmcp`), reached through the `nexus-core` Host runtime wiring in `crates/nexus-core/src/host/`. `apps/nexus-service` also composes `packages/nexus-provider-acp` callbacks for the JS provider lane; no route-facing daemon manager or per-creator `acp-worker` children exist.
**Document class**: Master  

**Source Plan**: `2025-04-05-acp-client`
**Date**: 2026-04-06
**Last reconciled**: 2026-12-10 — updated for the stateless permission boundary (retired `policy.rs` and the `acp policy|permission|session` CLI groups).

The shipped boundary is:

- `agents-hub 0.6.2` owns the ACP driver and its `agent-client-protocol 5.10.0`
  dependency (stable-v1 messages from `agent_client_protocol::v1::schema`,
  `ProtocolVersion::V1` pinned explicitly, `default-features = false`); Nexus
  has no direct manifest edge. The resolved feature set is empty (`feats=[]`).
- Official SDK types are confined to `agents-hub`'s ACP driver
  (`src/acp/shared/mod.rs` in `agents-hub 0.6.2`); Nexus consumes only the
  normalized turn surface and retained wire DTOs (`ProviderHostEvent`,
  `ProviderCall`, `ProviderReply`, `ProviderEventBatch`).
- [`crates/nexus-core/src/host/agents_hub.rs`](../../../crates/nexus-core/src/host/agents_hub.rs) (`HubRuntime`) opens agents-hub sessions, runs turns and maps frames/outcomes to retained wire events through [`wire.rs`](../../../crates/nexus-core/src/host/wire.rs). [`discovery.rs`](../../../crates/nexus-core/src/host/discovery.rs) builds the admitted provider catalog from configured providers, PATH scan and ACP Registry metadata through agents-hub discovery and bounded probes.
- [`nexus-core-node` boot](../../../crates/nexus-core-node/src/lifecycle.rs) validates host admission, starts the Host runtime, composes the provider port and attaches the runtime to the core host authority. [`apps/nexus-service/src/index.ts`](../../../apps/nexus-service/src/index.ts) supplies `createAcpProvider()` except in domain-only mode; [`lifecycle.ts`](../../../apps/nexus-service/src/lifecycle.ts) passes it to `openCore`.
- The TS callback implementation in [`packages/nexus-provider-acp`](../../../packages/nexus-provider-acp/src/acp.ts) owns its ACP sessions and subprocesses through [`process-owner.ts`](../../../packages/nexus-provider-acp/src/process-owner.ts). The `apps/nexus42` CLI (`apps/nexus42/src/commands/acp/mod.rs`) also routes `acp probe --agent`, `acp run`, and `acp doctor` through `agents-hub` (`register_acp_agent` with pure-Rust `PATH` resolution and executable/shebang trust checks, fail-closed `DenyAll` approvals, and `ReclaimProof` confirmation on session close), while keeping its local registry cache. Neither path requires the deleted daemon host.

---

### Table of Contents

1. [SDK Selection Decision](#1-sdk-selection-decision)
2. [Transport, Boundary, and Capabilities](#2-transport-boundary-and-capabilities)

---

### 1. SDK Selection Decision

#### 1.1 Current dependency and boundary

The shipped ACP SDK is **`agent-client-protocol` 5.10.0**, resolved
transitively through `agents-hub 0.6.2` (which depends on it with
`default-features = false`); Nexus has no direct manifest edge. ACP crate
major 5 does not put the wire on protocol v2 — the driver stays on stable v1
and does not pull `rmcp` (the ordinary-CLI ACP graph is rmcp-free; see
`tooling/check-graph-pins.sh`). The v5 SDK declares `default = []`, so its
native transports (`process`, `stdio`) and JSON-Schema generation (`schemars`)
stay out of the graph; `agents-hub` owns child-process lifecycle and Nexus
owns its wire schemas. The SDK row therefore resolves to exactly one version
whose resolved feature set is empty (`feats=[]`), with `rmcp`,
`async-process` and `blocking` absent, enforced by
`assert_exactly_one nexus42 "" agent-client-protocol`,
`assert_features nexus42 "" agent-client-protocol ""`,
`assert_empty nexus42 "" async-process` and `assert_empty nexus42 "" blocking`
in `tooling/check-graph-pins.sh`. `agents-hub 0.6.2` confines
`agent_client_protocol::v1::schema` types to its ACP driver
(`src/acp/shared/mod.rs`); Nexus consumes the normalized turn surface through
[`wire.rs`](../../../crates/nexus-core/src/host/wire.rs) and its retained
contract DTOs.

v5 migration (2026-11-09, replacing the pins-only approach): the stable v1 SDK
surface moved under `v1::` — messages import from `v1::schema`, the client
builder is `Client.v1()` (the role-level `builder()` is gone), connection
handles are `v1::ConnectionTo<Agent>`, and `start_session()` returns
`v1::SessionSetup { session, response, .. }` (`ActiveSession::response()` was
removed; the setup response is read from `SessionSetup.response`). Session
stream items are `SessionMessage::Message(v1::Dispatch)` (converted with
`into_raw()` before `MatchDispatch`) and
`SessionMessage::PromptResponse(Result<PromptResponse, Error>)`: a
`session/prompt` error now arrives on the session stream instead of closing
the connection (upstream #474), and Nexus maps `Err` onto its existing
`Failed` / error path — never silently. The `anyhow` dependency added by the
crate is the only new lock package.

`agents-hub 0.6.2`'s ACP driver adapts that client boundary to the normalized
session/turn lifecycle (initialize, session creation, prompt/stream, cancel,
shutdown). [`HubRuntime`](../../../crates/nexus-core/src/host/agents_hub.rs)
consumes that surface and maps it to the retained Nexus wire events; the
integrated daemon is retired and current service/provider ownership is
described above. No fixed client-method count is normative: the trait
definition and its adapter implementation are the source authority as protocol
support evolves.

#### 1.2 Capability disposition (recorded at v3.2.0, re-affirmed at v5.3.0)

Recorded 2026-10-13 for the `=3.2.0` adoption (plan
`2026-10-12-v1.215-acp-sdk-3.2.0-adoption`), re-affirmed 2026-11-09 at v5.0.0,
and re-verified 2026-11-24 against `agent-client-protocol 5.3.0`: no row below
changes disposition at v5. Every row cites the fetched 5.3.0 crate sources as
`agent-client-protocol-5.3.0/<path>:<line>` under
`$CARGO_HOME/registry/src/index.crates.io-*/`, or the repo file:line cited; a
claim that failed verification is rewritten to what the sources show, not
softened.

##### Adopted

| Capability | Why | Verified against |
|---|---|---|
| v3–v5 opt-in feature contract: the SDK declares `default = []`; its native transports (`process`, `stdio`) and JSON-Schema generation (`schemars`) are opt-in Cargo features, and the pin enables none of them | Nexus owns child-process lifecycle (Tokio `Command` + `ByteStreams`) and its own wire schemas, so the featureless pin is the desired end state; moving the adapters behind features removes `async-process`, `blocking`, `async-channel`, `async-lock`, `async-signal`, `async-task` and `piper` from the workspace lock outright | `agent-client-protocol-5.3.0/Cargo.toml.orig:41` (`default = []`), `:44` (`schemars`), `:47-48` (`process` / `stdio` dep lists); the 2.2.0 baseline carried the same crates unconditionally (`agent-client-protocol-2.2.0/Cargo.toml.orig:65,73-82`); repo `Cargo.lock` delta `f99b21459`→`e5887127a` (all seven 1→0). Enforced by `tooling/check-graph-pins.sh:814` `assert_exactly_one nexus42 "" agent-client-protocol`, `:818` `assert_features nexus42 "" agent-client-protocol ""`, `:821` `assert_empty nexus42 "" async-process`, `:822` `assert_empty nexus42 "" blocking` |

##### Inherited without callsite change

| Capability | Why | Verified against |
|---|---|---|
| Graceful drain / connection lifetimes (#385); protocol-neutral raw JSON-RPC error preservation (#384) | Both are breaking SDK-internal changes that pass underneath Nexus: the repo holds no raw JSON-RPC relay and no `ConnectTo::into_channel_and_future` callsite (grep of `crates/` + `apps/`: 0 hits), and its error path stays typed | `agent-client-protocol-5.3.0/CHANGELOG.md:156-157`; typed error conversion in `agents-hub 0.6.2` `src/acp/shared/mod.rs` |
| Ordered prompt publication (`send_ordered_request_to` + `on_receiving_result`); the 3.1.0 `prepare_request` ordering API leaves eager sends unchanged | Already consumed, no change: `ActiveSession::send_prompt` published ordered in 2.2.0 and still does in 5.3.0, and Nexus sends prompts only through it | `agent-client-protocol-5.3.0/src/session.rs:1152-1178` (`send_prompt` → `send_ordered_request_to` + `on_receiving_result`); same shape in `agent-client-protocol-2.2.0/src/session.rs:1035-1050`; `agents-hub 0.6.2` ACP prompt path `src/acp/shared/mod.rs`; `agent-client-protocol-5.3.0/CHANGELOG.md:132` (3.1.0 #407) |
| Sensitive-log + URL-credential redaction (#401) — **rewritten on failed verification**: not inherited, because it is outside the consumed crate | The URL-credential fix landed in `agent-client-protocol-http` and `agent-client-protocol-conductor`, neither of which is in Nexus's dependency graph; the consumed core redacts error text to its numeric code, a different protection from transport URL-credential redaction, so there is nothing to adopt or regression-test here | The consumed 5.3.0 core logs errors through `crate::util::redacted_error` (`src/util.rs:16-26`; used at `src/jsonrpc.rs:2793`), which reduces an error to its numeric code; URL-credential transport redaction (#401) still lives in `agent-client-protocol-http` / `agent-client-protocol-conductor`, outside Nexus's graph, so there is nothing to adopt or regression-test here |

##### Declined

| Capability | Why | Verified against |
|---|---|---|
| Retained `RequestCancellationHandle` (`cancellation_handle()`, #409) | Unreachable without rewriting the session layer: `ActiveSession::send_prompt` returns `Result<(), Error>` and exposes no request handle. Automatic drop-cancel already existed in 2.2.0 and remains in 5.3.0, so Nexus's `tokio::select!` + drop pattern already issues `$/cancel_request`; ACP `session/cancel` stays the user-facing cancel | `agent-client-protocol-5.3.0/src/session.rs:1152`; `RequestCancellationHandle` at `agent-client-protocol-5.3.0/src/jsonrpc.rs:6249`, `cancellation_handle()` at `:5992`, drop-cancel at `:6331`; 2.2.0 baseline `agent-client-protocol-2.2.0/src/jsonrpc.rs:5535` (`impl Drop for SentRequestCancellation`); `$/cancel_request` wire name `agent-client-protocol-schema-1.18.0/src/v1/protocol_level.rs:73`; `agents-hub 0.6.2` ACP driver `src/acp/shared/mod.rs` sends `session/cancel` and drops the SDK prompt future |
| `AcpAgent` / `AcpAgentConfig` (`process` feature), native `Stdio` (`stdio` feature) | Nexus spawns and reaps its own children with `tokio::process` and owns termination semantics; adopting either adds a second lifecycle owner | Feature-gated exports: `agent-client-protocol-5.3.0/src/lib.rs:262` (`AcpAgent`, `AcpAgentConfig`), `:279` (`Stdio`); `agents-hub 0.6.2` owns process lifecycle in `src/supervise/` |
| `schemars` JSON-Schema generation, typed MCP tool builders | Nexus owns its wire contracts as JSON Schema in `schemas/` (generated into TS + Rust); SDK schema generation would be a second, unowned truth source | Opt-in since v3: `agent-client-protocol-5.3.0/Cargo.toml.orig:44,97` (unconditional in the 2.2.0 baseline at `:65`); `agent-client-protocol-5.3.0/CHANGELOG.md:150` (3.0.0 #373); repo `schemas/` |
| Native MCP services, request-scoped MCP binding, `unstable_mcp_over_acp` | Nexus is an ACP **client** that forwards generic `newSession.mcp_servers` descriptors; native MCP services belong to agents, and `rmcp` stays out of the shipped graph | `agent-client-protocol-5.3.0/Cargo.toml.orig:72`; `agent-client-protocol-5.3.0/CHANGELOG.md:149` (3.0.0 #388 request-scoped binding, native MCP services); descriptor forwarding in `agents-hub 0.6.2` `src/acp/shared/mod.rs`; `rmcp` absence enforced by `tooling/check-graph-pins.sh:799` `assert_empty nexus42 "" rmcp` |
| `unstable_protocol_v2`, `unstable_subagents`, `unstable_session_archive` / `unstable_session_fork`, `unstable_llm_providers`, `unstable_end_turn_token_usage`, `unstable_agent_skills`, `unstable_prompt_suggestions`, `unstable_speed_config_category` | The adapter pins `ProtocolVersion::V1` and enables no unstable feature, so the schema 1.16–1.18 additions (agent skills, prompt suggestions, speed category) are not compiled in; the v5.0.0 `v1`/`v2` module split still leaves `v2` behind `unstable_protocol_v2` | Pin: `agents-hub 0.6.2` ACP driver `src/acp/shared/mod.rs` uses stable v1; its manifest `agents-hub-0.6.2/Cargo.toml` enables no `unstable_*` feature. Unstable feature list and entries: `agent-client-protocol-5.3.0/Cargo.toml.orig:53-82`; historical module split `agent-client-protocol-5.0.0/src/lib.rs:205-211` |

---

### 2. Transport, Boundary, and Capabilities

nexus42 hosts ACP agents directly over stdio: the adapter spawns the agent
subprocess and speaks JSON-RPC on its stdin/stdout. No service mediates the
wire.

Agents do not receive raw local-service access merely by participating in ACP,
and no ACP-specific local-service API endpoints exist. Agent → client requests
(`request_permission`, `fs/*`, `terminal/*`) would need a registered handler;
only `request_permission` is handled today, and it is denied by design
(`crates/nexus-core/src/host/agents_hub.rs` configures `PermissionMode::DenyAll`
with a fail-closed approval handler for the `agents-hub` ACP driver;
`packages/nexus-provider-acp/src/process-owner.ts` for the TS provider). No
trusted, independent grant surface exists: admission and workspace bounds
constrain ACP sessions, and `crates/nexus-core/src/host/agents_hub.rs`
actively validates `PromptPermissionScope` fail-closed before admitting a turn
(ACP ignores an explicit scope because it enforces `DenyAll` internally,
`claude`/`codex` native providers reject it, and `dsh` accepts only the
all-false deny-all scope). None of them authorizes an ACP request. The
peer's tool description is not authorization input. Every request answers
`Deny`: the `agents-hub` ACP driver denies every permission request and the
Nexus host adds no allow path; the TS provider selects `reject_once`,
otherwise cancels. Nothing is persisted. No `fs/*` or
`terminal/*` handler is registered, so those requests are refused by the
protocol layer.

The frozen V1.0 capability IDs are `file_system.read`, `file_system.write`,
`terminal.create`, `terminal.output`, and `terminal.release`. They are
reference-only: the client sends the SDK's empty capability defaults at
`initialize`, because advertising a capability the host cannot serve would
invite unsupported agent requests.

Agent registry/catalog behavior is owned by
[registry-integration.md](registry-integration.md); the unified Host/Provider
model and creator-facing lifecycle are owned by [agent-host.md](agent-host.md).

---

### Appendix A: ACP Protocol Lifecycle Reference

For implementer reference, the ACP protocol lifecycle:

1. **initialize**: Client sends `initialize` with capabilities. Agent responds with its capabilities.
2. **authenticate** (optional): If agent requires authentication.
3. **session/new** or **session/load**: Create or resume a session.
4. **session/prompt**: Send user message → agent streams response (markdown).
5. **cancel**: Cancel in-progress prompt.

**Agent → Client requests** (nexus42 must handle as client):
- `request_permission`: Agent asks permission to use a tool. Denied by design: no trusted independent grant surface exists, so admission and workspace bounds constrain execution without authorizing the request. The handler answers `Deny` (`RejectOnce` → `RejectAlways` → cancel in Rust; `reject_once` → cancel in TS); nothing is persisted.
- `fs/write_text_file`, `fs/read_text_file`: Agent reads/writes files. No handler is registered, so these requests are refused.
- `terminal/create`, `terminal/output`, `terminal/release`, `terminal/wait_for_exit`, `terminal/kill`: Terminal management. No handler is registered, so these requests are refused. Capability status is described in §2.

## Invariants

The normative constraints for this surface are stated in §Current state; a change must not break them.

## Where it lives

- `packages/nexus-provider-acp`
- `crates/nexus-core/src/host/agents_hub.rs`
- `crates/nexus-core/src/host/discovery.rs`
- `crates/nexus-core/src/host/wire.rs`
- `crates/nexus-core/src/host/provider_port.rs`
- `apps/nexus-service/src/index.ts`
- `tooling/check-graph-pins.sh`
- `packages/nexus-provider-acp/src/process-owner.ts`
- `apps/nexus42/src/commands/acp/mod.rs`

## Change obligations

Any change that alters the behavior, paths, contracts, or commands described in §Current state updates this page in the same PR.
