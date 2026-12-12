# Nexus Architecture

## Scope

Directional map of the nexus open-source monorepo: product surfaces, hard boundaries, and where authority lives.

## Current state

Directional map of the **nexus** open-source monorepo: how product surfaces relate, which boundaries are hard, and where authority lives.

This document is for **orientation and decision-making**. It does not inventory crates, routes, CLI flags, or on-disk paths — those change often and are discoverable from code and normative specs.

| Need | Where to look |
|------|----------------|
| Product vision & tech rationale | [`STRATEGY.md`](../../../STRATEGY.md) |
| Domain vocabulary | [`CONCEPTS.md`](../../../CONCEPTS.md) |
| Day-to-day commands | [`README.md`](../../../README.md) → Development; [`CONTRIBUTING.md`](../../CONTRIBUTING.md) |
| Entity ownership & naming | [`docs/specs/architecture/entity-scope-model.md`](entity-scope-model.md) |
| Local vs cloud crate rules | [`docs/specs/architecture/rust-core-service-boundary.md`](rust-core-service-boundary.md) §4.2 (dependency cohorts + forbidden edges); historical origin: archived [`local-cloud-crate-architecture.md`](../../../.agents/adr/archived/architecture/2026-09-21-local-cloud-crate-architecture.md) |
| Local trust / API classes | [`docs/specs/architecture/local-runtime-boundary.md`](local-runtime-boundary.md), [`docs/specs/architecture/rust-core-service-boundary.md`](rust-core-service-boundary.md) |
| Per-directory invariants | Root [`AGENTS.md`](../../../AGENTS.md) and each subtree’s `AGENTS.md` |

---

### What this repo is

Nexus OSS is a **local-first creative writing runtime** plus the clients that talk to it: the Rust CLI and headless Connect runtime, open-source UIs, and shared wire contracts published as `@42ch/nexus-contracts`.

Three product surfaces, one producer:

| Surface | Role | Rule of thumb |
|---------|------|----------------|
| **`nexus42`** | **Producer** — direct-core authoring/operator CLI (`cli` cohort) | Owns local persistence through the Rust core; one-shot, no service lifecycle |
| **`apps/web`** | **Consumer** — Control Room + canvas SPA | Talks only through contracts + client interface |
| **`apps/desktop-electron`** | **Consumer** — Electron host around `web` | Native extras only; no second SPA or DTO set |

The headless **`nexus-runtime`** binary (Connect-only, `--no-default-features --features connect-host`) and the Electron-owned TS service are the two long-running hosts; neither is launched or statused by the CLI.

Placement rule: runnable product surfaces → `apps/`; reusable Rust libraries → `crates/`; publishable npm libraries → `packages/`. App-owned nested Rust stays with the surface until it becomes a shared building block.

---

### Two product lines

| Line | Purpose | Surface |
|------|---------|---------|
| **Local** | Rust core authority, orchestration, agent host, Creator / memory, narrative, World KB, moment assembly, web/desktop UI | `nexus42` CLI direct calls + `nexus-runtime` Connect; the Electron/TS service serves `/v1/daemon/*` for browser/desktop |
| **Cloud enhancement** | Platform HTTP, sync, registration, optional cloud context stage | CLI / `nexus-cloud-sync` — **never** through the local service HTTP |

**Hard isolation:** the local service host must not depend on cloud sync or cloud-domain logic, and must not expose cloud HTTP or sync proxies. Local UI is part of the local line: it talks only to the local API and must not assume cloud-only product surfaces.

Operational actor for agents and orchestration is **`Creator`**. `User` / `Pairing` are platform-owned wire concepts; this repo keeps only schemas and generated types.

---

### Contracts are truth

Cross-language wire shapes start in **`schemas/`** (JSON Schema). Codegen produces Rust (`crates/nexus-contracts`) and TypeScript (`@42ch/nexus-contracts`). Platform and OSS clients must consume those types — **no parallel handwritten DTO sets**.

- Types observed by platform or sync bundles live in schemas → generated contracts.
- Local-only daemon/orchestration shapes may live under `nexus-contracts` local modules when platform does not observe them; they still must not be redefined in app crates.
- After schema edits: validate → codegen → commit schemas and generated output together.

Schema layout and external-consumer boundary: [`docs/specs/architecture/schemas-directory-layout.md`](schemas-directory-layout.md), [`docs/specs/architecture/schemas-external-consumer-boundary.md`](schemas-external-consumer-boundary.md).

---

### Entity scope (ownership map)

Canonical hierarchy (normative detail in the entity-scope model):

```text
Global
└── User
    └── Creator
        └── World
            ├── Timeline → Event → Moment
            └── KB graph / narrative knowledge assets
```

The former `User knowledge index` child of `User` is retired (V1.231, [ADR K1](../../../.agents/adr/implemented/architecture/2026-11-10-retire-user-scope-and-references.md)) together with the User KnowledgeStore and the reference registry; World KB is the only knowledge family ([Knowledge IR](../../../.agents/adr/implemented/architecture/2026-11-10-knowledge-ir.md)).

Guiding rules:

1. Every scoped entity has **exactly one** owning scope and primary owner crate.
2. **World history is immutable** — change via Fork, not in-place rewrite.
3. **`nexus-knowledge`** owns World-scoped KnowledgeEntries / SourceAnchors — the only knowledge family since V1.231 ([ADR K1](../../../.agents/adr/implemented/architecture/2026-11-10-retire-user-scope-and-references.md)) retired the User knowledge store, the reference registry and the `creator kb` work file index.
4. **`nexus-narrative`** coordinates World / Timeline / Event state; forks are platform-oriented where the entity model says so.
5. **`nexus-moment-context-assembly`** owns session-start context assembly (`assemble_moment` is the assembly SSOT).
6. A local `workspace_slug` is a **storage partition** under Creator, not a new entity scope.

When naming or placing a feature, ask: *which scope owns this, and which crate may mutate it?* Prefer the entity-scope model over copying older plan wording.

---

### Layering & dependency direction

```text
schemas/  →  contracts (Rust + npm)
                ↑
        domain / runtime crates
                ↑
     apps/nexus42 (composition root)
                ↑
     apps/web  ←──  apps/desktop-electron (wraps web)
```

- **Foundation:** contracts, home layout, local DB mechanics — no product HTTP.
- **Domain crates:** Creator, memory, narrative, KB, knowledge, orchestration, agent host — own invariants for their scopes.
- **Local service host:** the Electron-owned TS service composes the native/TS authority and serves browser/desktop HTTP. `nexus-runtime` is the Connect-only headless cohort.
- **CLI binary:** direct-call composition root for authoring/operator leaves, ACP client paths and cloud CLI features (feature-gated; the Connect-only `nexus-runtime` bin is the separate headless product).
- **UI:** depends on contracts and a transport-agnostic client interface; screens must not call `fetch` / Electron IPC directly.

**Cargo edge ≠ product integration.** Linking a crate does not mean every HTTP route or CLI command uses it. Prefer domain APIs over legacy file/SQLite shortcuts when extending behavior; do not invent a second ownership path for the same entity.

---

### Client & transport boundaries

| Boundary | Decision |
|----------|----------|
| **Local API** | HTTP under `/v1/daemon/*`, served by the Electron/TS service (never the CLI). Default bind is loopback. Remote bind is opt-in and must stay fail-closed (API key + remote flag + TLS for non-loopback). |
| **NexusClient** | UI depends on the interface; browser vs Electron implementations swap at the edge. |
| **Desktop** | Same SPA as web; the Electron host adds service lifecycle and OS affordances (open / reveal / path guard). Path checks are authoritative in Rust against the active workspace root. |
| **ACP** | Nexus is an **ACP client**, not an agent/server. Agent host adapts to the user’s local agents; do not ship a competing agent runtime or public ACP server surface on the local service host. |

Forbidden on the local service host: sync proxies, platform registration passthrough, treating the host as an ACP Agent/Server.

---

### Design & UI ownership

- **DESIGN.md / DESIGN.dark.md** at repo root are the brand/token SSOT. Surfaces consume shared projection (`@nexus/design-tokens`); they do not invent parallel tokens.
- **`@42ch/nexus-ui`** holds publishable brand and promoted presentational primitives. Product screens, routing, and local-service wiring stay in `apps/web`.
- **Design Studio** (`apps/design-studio`) is a contributor gallery — not shipped to authors and not coupled to the local service host.

Studio-first and promotion rules live under design-studio / UI specs and guardrail scripts; follow those when moving primitives across packages.

---

### Pre-1.0 persistence stance

Breaking changes to API shapes, CLI flags, config, and on-disk layout are **allowed without a deprecation period**. Local data may be wiped rather than migrated.

Guidance for contributors:

- Treat `~/.nexus42/` and workspace-local state as **working copies**, not a stable public storage API.
- Domain semantics belong in owner crates (`nexus-local-db`, `nexus-creator-memory`, `nexus-knowledge`, …). File caches in the CLI composition root are conveniences, not long-term SSOT.
- Prefer structured deltas/bundles for sync — not full manuscript upload by default.
- Document intentional wipe/reset UX when a change invalidates local DBs (authors should not need to reverse-engineer migrations).

Exact path layouts: `nexus-home-layout` and local-db specs — do not duplicate them here.

---

### Standing constraints

These are architectural invariants, not style preferences:

1. **Local-first** — cloud is optional enhancement.
2. **Wire contracts single-sourced** — schemas → codegen; no app-local wire DTOs.
3. **Local service host ≠ ACP server** — client/host only.
4. **No local-service↔cloud Cargo or HTTP coupling.**
5. **World history immutable** — Fork, not rewrite.
6. **One scope owner per entity** — resolve naming (`kb` vs `knowledge` vs work index) via the entity-scope model.
7. **Consumers stay thin** — web/desktop do not re-own domain logic or invent second contracts.
8. **Simplicity** — do not abstract before proven need (see Strategy).

---

### Normative reading order

When designing or reviewing a change:

1. Root [`AGENTS.md`](../../../AGENTS.md) — repo invariants
2. This file — orientation
3. [`entity-scope-model.md`](entity-scope-model.md) — ownership
4. [`rust-core-service-boundary.md`](rust-core-service-boundary.md) §4.2 — dependency cohorts, local/cloud line split & forbidden accidental edges (historical origin: archived [`local-cloud-crate-architecture.md`](../../../.agents/adr/archived/architecture/2026-09-21-local-cloud-crate-architecture.md))
5. Domain Master for the subsystem (local-runtime-boundary, rust-core-service-boundary, orchestration, CLI, web-ui, desktop-shell, …) under [`docs/specs/`](..)

Iteration plans and audit compasses record delivery history; they are not architecture SSOT. Prefer Master specs over dated gap tables when deciding what “should” be true.

## Invariants

The normative constraints for this surface are stated in §Current state; a change must not break them.

## Where it lives

- `apps/web`
- `apps/desktop-electron`
- `crates/nexus-contracts`
- `apps/design-studio`

## Change obligations

Any change that alters the behavior, paths, contracts, or commands described in §Current state updates this page in the same PR.
