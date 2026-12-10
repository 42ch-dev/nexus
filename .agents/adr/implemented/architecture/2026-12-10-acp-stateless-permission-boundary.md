# ADR: Stateless ACP permission boundary over structural execution limits

Status: implemented — ACP permission requests are unconditionally denied; no configuration or prompt scope enables ACP approval, and no persistent ACP ACL remains.
Date: 2026-12-10
Scope: crates/nexus-acp-host, crates/nexus-agent-host, packages/nexus-provider-acp, apps/nexus42, apps/web Settings

## Problem

Nexus previously carried an ACP-specific persistent permission plane: `PermissionPolicy` with per-agent TOML rules (`.nexus42/permissions.toml`), the CLI groups `nexus42 acp policy|permission|session`, and a `SessionManager` cache whose writer had already been removed. None of the production ACP paths loaded that policy, so the CLI wrote rules nothing read and every ACP `session/request_permission` request in production was denied anyway. The surface also mixed two separate concerns — who may call the local service (authentication) versus what tools an agent may run (execution policy) — promised an interactive `Ask` state with no UI behind it, and made one TOML file appear to govern both ACP providers and Nexus host-tool admission. Live host sessions already had HTTP CRUD routes, but the orphaned CLI cache obscured where real session state lives.

## Decision

ACP authorization is a stateless protocol decision over three existing structural boundaries; no rule file, per-agent ACL, prompt scope, or session grant is consulted or written.

1. **Authentication** remains the product access boundary: loopback, desktop-host, and service API-key checks decide who may reach `/v1/daemon/*`, unchanged by agent execution.
2. **Workspace bounds** constrain where a session runs: launch and file paths validate against the admitted Creator workspace root, never the daemon's cwd or a request-asserted path.
3. **Admission** gates whether a provider, capability, session, or concurrent operation may start (`crates/nexus-agent-host/src/policy/admission.rs`). Nexus host-tool `permissions.toml` (`crates/nexus-core/src/owner/capabilities.rs`, Gate 4) stays an independent host-tool admission mechanism; it is never read for ACP protocol requests.
4. **Operation scope** (`PromptPermissionScope`) narrows the tool ceiling for the active prompt (`allow_read`, `allow_write`, `allow_destructive`) in the shared/native execution path (`crates/nexus-execution`, native CLI providers). ACP ignores its scope input by design — every permission request is denied, so the scope is documented as ignored rather than refused — and consults no scope lock, so `PromptPermissionScope` can never authorize an ACP request.

Within those boundaries, each `session/request_permission` is denied by design: the ACP client has no trusted, independent grant surface. Authentication, workspace bounds, and admission constrain ACP session launch but never authorize a protocol request, and the requesting agent's tool description is not authorization input. The Rust host answers `Deny` by selecting `RejectOnce`, falling back to `RejectAlways` when it is the only rejection option, or cancelling otherwise; the TS provider selects `reject_once` or cancels when absent. Nothing is persisted. `AllowOnce` construction remains available for a future caller that holds a real decision, but no runtime ACP path returns `Approve`.

The dead `nexus42 acp policy|permission|session` commands, `PermissionPolicy`, and `SessionManager` are removed. Users inspect and shut down live sessions from Settings → Agent → Live Sessions over the existing `NexusClient` session methods (`POST`/`GET`/`DELETE /v1/daemon/agent-host/sessions`).

## Alternatives considered

- **Keep `PermissionPolicy` and the per-agent TOML rules**: nothing in production loaded the policy, so keeping it preserved an inert control plane and a misleading Ask promise.
- **Expose the TOML over HTTP and add a Web ACL editor**: relocating the same file behind a UI would preserve the non-functional ACL rather than remove it, and duplicate the structural boundaries.
- **Interactive Ask dialog for write tools**: managed background runs have no synchronous user prompt surface; inventing one would expand the trust boundary instead of keeping default-deny.
- **Daemon-mediated ACP transport or a rebuilt session cache**: direct stdio under `HostManager` is already the single process and session owner; a second cache or transport would drift from live state.

## Consequences

Observable ACP behavior stays deny-by-default: every ACP permission request is denied because no trusted, independent grant surface exists. Authentication, workspace bounds, and admission constrain ACP session launch, while `PromptPermissionScope` constrains native execution; none of them authorizes a protocol request. Nothing persists across prompts or sessions, so revoking execution means narrowing native prompt scope, workspace, or admission, or shutting down the live session. Operators editing `.nexus42/permissions.toml` affect Nexus host-tool admission only, never ACP provider requests. The trade-off is coarser per-request control: there are no per-agent tool allowlists or "always allow" grants, which is deliberate — any future standing grant requires a new decision record rather than reviving the unread TOML engine.
