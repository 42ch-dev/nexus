# `schemas/` — External-Consumer JSON Schema Tree

**Authority:** [`docs/specs/architecture/schemas-directory-layout.md`](../docs/specs/architecture/schemas-directory-layout.md) (folder layout) + [`docs/specs/architecture/schemas-external-consumer-boundary.md`](../docs/specs/architecture/schemas-external-consumer-boundary.md) (external-consumer vs local-only rule).

**Local-only types** live in `crates/nexus-contracts/src/local/` — not under `schemas/`.

## Layout

| Directory | Files | Purpose |
| --- | --- | --- |
| [common/](common) | 3 | Shared IDs, enums, `SourceAnchor`, `VersionRef` |
| [core/](core) | 54 | Core slice contracts (dual-language codegen; 84 files including subfolders; `core-service-operations` → `CoreSliceClient.ts`) |
| [core/findings/](core/findings) | 1 | Findings prune response |
| [core/narrative/](core/narrative) | 3 | Narrative world list/state/response DTOs |
| [core/orchestration-presets/](core/orchestration-presets) | 11 | Preset profile + orchestration preset list DTOs |
| [core/works/](core/works) | 15 | Work pool/inspiration + reconcile DTOs |
| [domain/](domain) | 13 | Wire entities (Creator, World, Character, ActorRef, …) |
| [platform/http-bff/](platform/http-bff) | 34 | Platform HTTP request/response bodies |
| [platform/sync/](platform/sync) | 7 | CLI ↔ platform sync protocol (bundle, delta, pull, conflict) |
| [daemon-api/common/](daemon-api/common) | 1 | Shared Daemon API envelopes — `ErrorResponse` (F-E1, V1.64) |
| [daemon-api/compute/](daemon-api/compute) | 16 | Compute module ABI (ComputeInput / ComputeOutput), module discovery, and run/review contracts (V1.61 origin, V1.62 moved) |
| [daemon-api/works/](daemon-api/works) | 10 | Works CRUD request/response schemas (V1.63) |
| [daemon-api/works/chapters/](daemon-api/works/chapters) | 10 | Chapter content/outline/patch/list schemas |
| [daemon-api/kb/](daemon-api/kb) | 5 | Work-scope KB entry CRUD schemas + shared `PaginationInfo` (V1.63) |
| [daemon-api/findings/](daemon-api/findings) | 9 | Quality findings CRUD schemas + cursor list response (V1.63; list-response F-P2 V1.64) |
| [daemon-api/schedule/](daemon-api/schedule) | 15 | Schedule + core-context CRUD schemas (V1.63) |
| [daemon-api/workspace/](daemon-api/workspace) | 8 | Workspace management CRUD schemas (V1.63) |
| [daemon-api/creators/](daemon-api/creators) | 8 | Creator management CRUD schemas (V1.63) |
| [daemon-api/characters/](daemon-api/characters) | 13 | Character identity + ActorWorldBinding DTOs (v1.184 P0) |
| [daemon-api/characters/memory/](daemon-api/characters/memory) | 15 | Character memory fragment and pending-review schemas |
| [daemon-api/characters/soul/](daemon-api/characters/soul) | 2 | Character soul narrative schemas |
| [daemon-api/characters/tom/](daemon-api/characters/tom) | 5 | Character TOM schemas |
| [daemon-api/actor-knowledge/](daemon-api/actor-knowledge) | 10 | Actor/character knowledge entry schemas |
| [daemon-api/agent-host/](daemon-api/agent-host) | 17 | Agent Host scan/session/operation contracts + optional Actor/Viewpoint pair (v1.184 P2) |
| [daemon-api/orchestration/](daemon-api/orchestration) | 12 | Orchestration strategy and workflow document schemas |
| [daemon-api/orchestration/sessions/](daemon-api/orchestration/sessions) | 5 | Orchestration engine session READ schemas (V1.63 P3) |
| [daemon-api/orchestration/capabilities/](daemon-api/orchestration/capabilities) | 3 | Capability registry READ schemas (V1.63 P3) |
| [daemon-api/patterns/](daemon-api/patterns) | 5 | Pattern package manifest + registry listing schemas (v1.239 P3) |
| [daemon-api/preset-management/](daemon-api/preset-management) | 10 | Preset management full-surface schemas (V1.63 P3) |
| [daemon-api/canvas/outline/](daemon-api/canvas/outline) | 8 | Canvas outline patch/validation and work outline schemas |
| [daemon-api/canvas/strategy/](daemon-api/canvas/strategy) | 5 | Canvas strategy patch schemas |
| [daemon-api/canvas/world-kb/](daemon-api/canvas/world-kb) | 19 | World KB graph/candidate/promotion schemas |
| [daemon-api/check/](daemon-api/check) | 2 | Check request/response schemas |
| [daemon-api/inspector/](daemon-api/inspector) | 4 | Inspector moment inspect/directive schemas |
| [daemon-api/memory/](daemon-api/memory) | 16 | Memory fragment, pending-review, and soul narrative schemas |
| [daemon-api/reading/](daemon-api/reading) | 8 | Reading progress and annotation schemas |
| [daemon-api/runtime/](daemon-api/runtime) | 1 | Runtime cert-fingerprint response schema |
| [daemon-api/timeline/](daemon-api/timeline) | 3 | Timeline overview/event list schemas |
| [daemon-api/tools/](daemon-api/tools) | 2 | Tool catalog response/entry schemas |
| [daemon-api/worlds/](daemon-api/worlds) | 9 | World, fork, rules, and world-findings schemas |

Counts are direct `*.json` files per directory, verified on disk with:

```bash
for d in $(find schemas -type d | sort); do
  n=$(find "$d" -maxdepth 1 -name '*.json' | wc -l)
  [ "$n" -gt 0 ] && printf '%3d  %s\n' "$n" "$d"
done
```

**Removed paths (do not recreate):**

- `schemas/acp-runtime/` — → `crates/nexus-contracts/src/local/acp_runtime/`
- `schemas/meta/` — meta-schema → `crates/nexus-contracts/src/local/meta.rs`
- `schemas/cli-sync/` — renamed **`cloud-sync/`** (2026-05-20); `cloud-sync/` folded into **`platform/sync/`** (2026-06-23, V1.62 P0)
- `schemas/cloud-sync/` — → **`platform/sync/`** (2026-06-23, V1.62 P0)
- `schemas/compute/` — compute envelopes → **`daemon-api/compute/`**; entity-attributes/entity-state **deleted** (per-module shapes → `modules/<id>/manifest.json`) (2026-06-23, V1.62 P0)

## Commands

```bash
pnpm run validate-schemas
pnpm run codegen
./tooling/check-wire-drift.sh
```

After any edit under `schemas/`, run **codegen** and commit `crates/nexus-contracts/src/generated/` and `packages/nexus-contracts/src/generated/`.

## Product lines

| Line | Uses `schemas/`? |
| --- | --- |
| **Cloud** (CLI `sync` / `platform`, `nexus-cloud-sync`) | **Yes** — `platform/{http-bff,sync}/`, `domain/`, `common/` |
| **Daemon API** (external WASM modules; future WebApp/Web-UI) | **Yes** — `daemon-api/compute/` (V1.62), `daemon-api/common/` (F-E1 V1.64), `daemon-api/{works,kb,findings,schedule,workspace,creators}/` (V1.63 P1), `daemon-api/{orchestration,preset-management}/` (V1.63 P3), `daemon-api/agent-host/` (v1.184 P2) |
| **Local** (daemon `/v1/daemon/*`, orchestration, ACP) | **No** — `nexus-contracts/src/local/` |

Line split and cohort boundaries are owned by [`rust-core-service-boundary.md`](../docs/specs/architecture/rust-core-service-boundary.md) §4.2; historical split record: [local-cloud-crate-architecture.md](../.agents/adr/archived/architecture/2026-09-21-local-cloud-crate-architecture.md).
