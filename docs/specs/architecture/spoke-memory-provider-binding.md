# Spoke Memory Provider Binding

## Scope

How a `CoreService` open binds its single local MindCore-backed `MemoryPort`, the retired remote memory-provider binding surface, and the Connect/SPOKE dependency boundary for memory.

## Current state

> **Status:** Active architecture contract (revised after memory retirement).
> **Document class:** Master
> **Scope:** Local MindCore-backed memory binding, retired remote-selection and provider-binding surfaces, and the Connect/SPOKE feature and dependency boundary.
> **Related:** [Spoke Adapter Architecture](spoke-adapter-architecture.md), [Memory Retirement](memory-retirement.md), [ADR: Memory retirement before MindCore](../../../.agents/adr/implemented/architecture/2026-12-14-memory-retirement-before-mindcore.md).

### 1. Local open-scoped binding

`CoreService::open` (`crates/nexus-core/src/service.rs`) pins one `Arc<MindcoreMemoryPort>` (`crates/nexus-creator-memory/src/mindcore.rs`) for the lifetime of the open. `CoreOpenOptions` carries only `{ user_home, access }` — it has no provider-selection field, and no live open reads or switches memory providers.

`MindcoreMemoryPort` implements `spoke_operations::MemoryPort` over `mindcore_runtime::spoke::MemoryAdapter` (`mindcore-base`, `mindcore-spi`, `mindcore-sqlite`, `mindcore-runtime` at `0.6.2`, declared solely in `crates/nexus-creator-memory/Cargo.toml`). It:

- borrows the caller's guarded workspace `SqlitePool` (`state.db` with the ten kept MindCore shared `memory_*` tables; see [Memory Retirement](memory-retirement.md) §4);
- never opens an independent `MindStore::open` pool and never writes DDL (`crates/nexus-local-db/migrations/` remains the sole DDL authority);
- stages file effects under the workspace `memory-store/` directory through `StagedFilePublisher` (`crates/nexus-creator-memory/src/journal.rs`).

`crates/nexus-core/src/memory.rs` (`MemoryAdapter` holding `Arc<MindcoreMemoryPort>`) serves Creator and Character memory, SOUL, and ToM operations in the single local space `LOCAL_SPACE_ID` (`"spc_local_default"`, `LOCAL_AUTHORITY_HOST_ID = "nexus-local"`). `CoreAccess::ReadOnly` skips subject ensure and refuses writes before any port mutation.

### 2. Retired provider-binding and remote-client surface

Following the memory retirement recorded in [Memory Retirement](memory-retirement.md) and [ADR: Memory retirement before MindCore](../../../.agents/adr/implemented/architecture/2026-12-14-memory-retirement-before-mindcore.md), the following types, modules, crates, and Cargo feature were retired and removed from the workspace:

- `LocalMemoryProvider`, `MemoryProviderBinding`, and `MemoryProviderSelection`;
- `crates/nexus-core/src/memory_binding.rs` and `crates/nexus-core/src/memory_remote.rs`;
- `nexus-memory-provider` and `nexus-memory-conformance`;
- the `memory-remote` Cargo feature on `nexus-core` and `apps/nexus42`.

`crates/nexus-home-layout/src/active_context.rs` retains `MemoryProviderConfig` and `read_memory_provider_config` only as a low-level `[memory_provider]` TOML parser and round-trip shape; `CoreService::open` does not consult it.

### 7. Feature and dependency boundary

Default `nexus-core` has no Connect edge. Nexus exposes neither a Connect `spoke-memory*` responder nor a remote memory client; the retired `memory-remote` feature no longer exists.

The current published SPOKE lockstep is `0.20.2` on the `0.20` minor line with `libp2p =0.57.1`; workspace manifests own the `0.20` pin line and lockfiles resolve the patch. Consumers use the published interfaces and do not substitute sibling checkouts, unpublished packages, vendored forks, or invented public APIs.

## Invariants

- Each `CoreService::open` pins one `Arc<MindcoreMemoryPort>` for its open lifetime; `CoreOpenOptions` exposes `{ user_home, access }` only.
- `crates/nexus-creator-memory/Cargo.toml` is the sole workspace manifest declaring `mindcore-*` dependencies; product crates depend on `nexus-creator-memory` and never name a MindCore crate directly.
- `MindcoreMemoryPort` borrows the caller's guarded workspace `SqlitePool` (`state.db`); `crates/nexus-local-db/migrations/` stays the sole DDL authority, and no independent `MindStore::open` pool is opened.
- `CoreAccess::ReadOnly` refuses writes before any port mutation.
- Default `nexus-core` has no Connect edge, and Nexus exposes neither a Connect `spoke-memory*` responder nor a remote memory client.
- SPOKE workspace manifests stay pinned to the `0.20` minor line with `libp2p =0.57.1`; lockfiles resolve the lockstep patch (`0.20.2`).

## Where it lives

- `crates/nexus-core/src/service.rs` — `CoreOpenOptions` and `CoreService::open` pinning `Arc<MindcoreMemoryPort>`
- `crates/nexus-core/src/memory.rs` — `MemoryAdapter` over `Arc<MindcoreMemoryPort>`
- `crates/nexus-creator-memory/Cargo.toml` — sole workspace manifest declaring `mindcore-*`
- `crates/nexus-creator-memory/src/mindcore.rs` — `MindcoreMemoryPort`, `LOCAL_SPACE_ID`, `LOCAL_AUTHORITY_HOST_ID`
- `crates/nexus-creator-memory/src/journal.rs` — `StagedFilePublisher` under workspace `memory-store/`
- `crates/nexus-home-layout/src/active_context.rs` — retained low-level `MemoryProviderConfig` / `read_memory_provider_config` TOML helper (unused by `CoreService::open`)
- `crates/nexus-local-db/migrations/` — sole `state.db` DDL authority for the ten kept MindCore shared `memory_*` tables

## Change obligations

Any change that alters the behavior, paths, contracts, or commands described in §Current state updates this page in the same PR.
