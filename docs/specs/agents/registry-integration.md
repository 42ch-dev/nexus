# Nexus ACP Registry Integration

## Scope

This document specifies **ACP agent discovery and selection**, registry caching and agent transport. It does **not** govern `nexus.*` host-tool dispatch or the `nexus.registry.refresh` tool: those belong to [capability-registry.md](capability-registry.md) and the retained core execution surface.

## Current state

**Status**: Normative for the shipped behavior identified below
**Document class**: Master  

### 0. Document position

This document specifies **ACP agent discovery and selection**, registry caching and agent transport. It does **not** govern `nexus.*` host-tool dispatch or the `nexus.registry.refresh` tool: those belong to [capability-registry.md](capability-registry.md) and the retained core execution surface.

Related docs: nexus-platform `v1-spec/architecture.md` §6.4–6.5, [`cli-spec.md`](../cli/cli-spec.md) §6.8、§11。

**Current owners:** [`crates/nexus-core/src/host/discovery.rs`](../../../crates/nexus-core/src/host/discovery.rs) owns the Rust ACP Registry retrieval/cache and config → PATH → registry catalog merge (including `harness_entry_hint` description hints and 26-harness `agents-hub` summaries); [`crates/nexus-core/src/host/agents_hub.rs`](../../../crates/nexus-core/src/host/agents_hub.rs) owns provider/session admission through `agents-hub`; [`apps/nexus42/src/commands/acp/mod.rs`](../../../apps/nexus42/src/commands/acp/mod.rs) owns the CLI registry client/cache and delegates `acp doctor`, `acp probe --agent`, `acp run`, and the `agent list` local harness summary table to `agents-hub` (`register_acp_agent` + trust checks + `ReclaimProof`); [`packages/nexus-provider-acp`](../../../packages/nexus-provider-acp/src/acp.ts) owns the TS service's ACP callback implementation and its agent subprocesses. [`apps/nexus-service/src/index.ts`](../../../apps/nexus-service/src/index.ts) supplies those callbacks to the native core except in domain-only mode. Electron owns the local service lifecycle, not the ACP Registry.

#### 0.1 Upstream registry (canonical source)

The **Agent Client Protocol registry** is maintained upstream as open data and tooling: agent listings, distribution metadata, and JSON schemas live in the community project **`agentclientprotocol/registry`**, with a published **HTTPS index** for clients to fetch. Nexus does not host that authority.

- **Shipped canonical endpoint:** `ACP_REGISTRY_URL` in [`discovery.rs`](../../../crates/nexus-core/src/host/discovery.rs) and `REGISTRY_URL` in [`apps/nexus42/src/commands/acp/mod.rs`](../../../apps/nexus42/src/commands/acp/mod.rs) are `https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json`. The clients parse the response as `RegistryManifest`; they do not currently negotiate upstream schema revisions.
- **Not implemented:** workspace overrides / enterprise mirrors, pinned index versions or ETags, and explicit upstream `FORMAT.md` / schema-revision compatibility are not current fetch guarantees.

Authentication expectations for agents are negotiated on the ACP connection; registry metadata is not proof of provider readiness or permission to execute.

---

### 1. Goals

- Treat Registry as the ecosystem layer for compatible agents.
- Make agent resolution deterministic, auditable, and offline-tolerant where possible.
- Keep **stdio** as the default for local agents; position remote transports as optional/future.

---

### 2. Roles and non-roles

#### 2.1 Current runtime responsibilities

- `nexus-core` host discovery (`crates/nexus-core/src/host/discovery.rs`) retrieves the canonical index through the local cache and a bounded, non-fatal fetch, and maps registry agents into `AcpRegistry` catalog candidates; discovery failure yields no registry rows.
- The CLI resolves registry references and persists a workspace default agent; selection is the exact/prefix/substring match described in §5.
- `HubRuntime` owns admitted provider recipes, session routing and readiness policy. Its boot catalog is built from explicit configuration, PATH discovery and ACP Registry candidates (config → PATH → registry precedence, disabled suppression, never auto-ready). The registry-to-catalog mapper is not evidence of availability.
- Rust Host sessions launch ACP agents through the `agents-hub` ACP driver; the TS ACP provider owns its callback subprocesses. See [acp-client-tech-spec.md](acp-client-tech-spec.md) for that current composition.


#### 2.2 Explicit non-responsibilities

- Publishing Nexus hosting infrastructure as an agent discoverable by third-party ACP clients.
- Acting as Registry hosting authority.

---

### 3. Manifest sources and fetch rules

#### 3.1 Shipped source behavior

`crates/nexus-core/src/host/discovery.rs` (`discover_registry_entries`) serves a fresh local cache (<24h) without network; a stale cache is served immediately and triggers a bounded background refresh; with no usable cache it performs a bounded GET against the fixed canonical HTTPS endpoint. A failed fetch is non-fatal for discovery (no registry rows). The CLI `RegistryClient::get_registry()` prefers a usable local cache and otherwise fetches the fixed canonical endpoint; neither implements workspace override or mirror precedence.

#### 3.2 Shipped fetch behavior

Discovery `fetch_registry` performs a GET with a 5-second request/read budget, requires a successful HTTP status and parses JSON; cache writes are best-effort and failure does not fail the candidate list. The CLI client keeps a 30-second request timeout; the background helper bounds the send with 60 seconds. Conditional ETag/If-Modified-Since requests and manifest signature/checksum verification are **not implemented**.

#### 3.3 Shipped offline behavior

A stale cache is returned immediately even when background refresh fails; 24 hours is a freshness threshold, not an offline-use expiry. Discovery with no usable cache and a failed fetch yields no registry rows (non-fatal); the CLI with no usable cache plus a failed fetch returns an error. A usable cache without readable metadata is treated as stale. This is the `get_registry` / `discover_registry_entries` implementation, not the original TTL-constrained fallback below.

### 4. Cache policy

**Shipped cache contract:** [`discovery.rs`](../../../crates/nexus-core/src/host/discovery.rs) and the CLI [`apps/nexus42/src/commands/acp/mod.rs`](../../../apps/nexus42/src/commands/acp/mod.rs) store `cache.json` (full registry response) and `cache_meta.json` (`fetched_at`, `registry_version`) under **`$HOME/.nexus42/registry/`**. Fresh cache (<24h) skips the network; stale cache (≥24h) or a cache with missing/unreadable metadata is served immediately and both discovery and the CLI trigger a bounded background refresh. `RegistryClient::refresh()` in the CLI bypasses freshness; CLI registry probing calls it. There is no separate icon/package/version-list cache or config/doctor invalidation mechanism.

### 5. Selection and filtering rules

**Shipped selection:** `RegistryClient::find_agent` is case-insensitive and tiered: exact ID or name matches rank first, then ID/name prefix matches, then ID/name substring matches. Registry order decides the winner within each tier. It does not implement hard-filter/soft-scoring ranking. [`apps/nexus42/src/commands/acp/mod.rs`](../../../apps/nexus42/src/commands/acp/mod.rs) implements `agent use` as a validated reference persisted to `$HOME/.nexus42/creators/<creator_id>/workspaces/<slug>/acp-default-agent.toml`; it does not fetch or compatibility-check the agent at pin time. `registry inspect` displays the matched entry, not filter pass/fail reasoning.

### 6. Transports: stdio vs remote

**Current local transport/ownership:** the CLI resolves NPX first, otherwise a binary recipe for the current platform, and errors if neither is usable (`resolve_launch_command`). The `agents-hub` ACP driver spawns the stdio agent and owns its process teardown; [`crates/nexus-core/src/host/agents_hub.rs`](../../../crates/nexus-core/src/host/agents_hub.rs) binds an owned session to each Rust Host session. For the TS service path, [`process-owner.ts`](../../../packages/nexus-provider-acp/src/process-owner.ts) spawns the admitted recipe and connects `ClientSideConnection` over the child's pipes.

#### 6.1 Default: JSON-RPC over stdio

- Nexus client spawns agent subprocess and speaks JSON-RPC over stdin/stdout.
- Logs should go to stderr with a structured policy, not stdout framing.

#### 6.2 HTTP / WebSocket (not shipped)

- Supported only when explicitly enabled by user policy.
- Require TLS and policy gating.

#### 6.3 Transport selection algorithm (not shipped)

1. If pinned agent specifies transport, honor it if allowed.
2. Else prefer `stdio` local launch when manifest provides launch spec.
3. Else use remote endpoint if permitted.
4. Else fail with explicit configuration error.

---

### 7. CLI commands

The current CLI `RegistryCommand` has `list` and `inspect`; `nexus42 acp probe --registry` invokes `RegistryClient::refresh()`. `nexus42 acp doctor` (`--json`, `--agent`, `--probe`, `--login-shell`) runs sanitized `agents-hub` diagnosis over all 26 built-in harness entries (`display_name`, `homepage`, `install_hint`, `login_hint`, `runtime: null` in JSON, optional prompt-free handshake probe). `nexus42 acp agent list` keeps its `--format json` registry payload unchanged and appends a sanitized local 26-harness summary table (via `AgentsHub::discover_summary`) in table mode only. `nexus42 acp probe --agent` and `nexus42 acp run` register the resolved launch command through `AgentsHub::register_acp_agent` (pure-Rust `PATH` resolution, executable/shebang trust checks, fail-closed `DenyAll` approval handler, and confirmed `ReclaimProof` on close).

`nexus42 acp probe` should be reusable by creator registration flows to capture declared capabilities and transport metadata before the platform issues creator credentials.

---

### 8. Security considerations

- **Supply chain**: prefer signed manifests when available.
- **Typosquatting**: show publisher identity prominently.
- **Remote agents**: higher risk; default-off or strict allowlist.
- **Privacy**: Registry fetch leaks coarse usage timing; provide optional offline mode.

---

### 9. Open items

> **Durable roadmap:** the open items below (pin upstream schema compat, enterprise mirror, binary distribution) are DR-55.

- Pin field-level compatibility to upstream **`registry.schema.json` / `agent.schema.json`** revisions as they ship in the **`agentclientprotocol/registry`** project (repo URL and default index in §0.1 below).
- Enterprise mirror documentation and trust roots.
- Binary agent distribution vs path-only local agents.

## Invariants

The normative constraints for this surface are stated in §Current state; a change must not break them.

## Where it lives

- `crates/nexus-core/src/host/discovery.rs`
- `crates/nexus-core/src/host/agents_hub.rs`
- `packages/nexus-provider-acp`
- `apps/nexus-service/src/index.ts`
- `apps/nexus42/src/commands/acp/mod.rs`

## Change obligations

Any change that alters the behavior, paths, contracts, or commands described in §Current state updates this page in the same PR.
