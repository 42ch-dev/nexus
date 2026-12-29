# Storage Access Ownership

## Scope

Who owns the local `state.db` store, which crate may hold SQL against it, where
transaction boundaries live, and how the rest of the product reaches the store through
typed ports. This page states the present ownership contract for production Rust source
under `crates/*/src` and `apps/*/src`; it does not describe the schema itself (see
[Local DB Schema](../runtime/local-db-schema.md)) or the outbox writer contract (see
[Outbox Consolidation](../runtime/outbox-consolidation.md)).

## Current state

> **Status:** Active ownership contract. The former memory/knowledge/cognition and
> storage-writer freeze ended on 2026-12-29 with the MindCore/agents-hub replacement, so
> all product crates are in scope for ownership enforcement.
> **Document class:** Master
> **Scope:** Production Rust source under `crates/*/src` and `apps/*/src`.
> **Related:** [Local DB Schema](../runtime/local-db-schema.md),
> [Outbox Consolidation](../runtime/outbox-consolidation.md),
> [Memory Retirement](memory-retirement.md),
> [Rust Core Service Boundary](rust-core-service-boundary.md).

`crates/nexus-local-db` is the sole store owner. It owns the `state.db` schema, the
migrations, row mapping, SQL, and per-aggregate transactions; in the target state only
`crates/nexus-local-db` may hold SQL against `state.db`.

Other crates use typed `nexus-local-db` functions or ports. A caller may pass
`&mut sqlx::Transaction<'_, Sqlite>` only through an explicit `_in_tx` store function;
the exemplar is `crates/nexus-local-db/src/creators.rs::ensure_creator_row_in_tx`.
Transaction boundaries live inside `nexus-local-db` per aggregate operation, and ports
expose them as typed functions or traits — `nexus_local_db::works` and
`nexus_local_db::runtime_lock` are the exemplars.

**In scope:** production Rust source under `crates/*/src` and `apps/*/src`, covering all
product crates including memory, knowledge and cognition sites.

**Out of scope:** test code and `#[cfg(test)]` items — including `#[cfg(test)]` functions
and out-of-line `#[cfg(test)] mod` files — along with `crates/*/tests/`, DDL under
`crates/nexus-local-db/migrations/`, generated contracts, and upstream dependencies.

Sites outside the owner crate that still contain `sqlx::query*` today are snapshotted in
`tooling/sqlx-query-allowlist.tsv`; the snapshot covers the consumer crates
`nexus-capability`, `nexus-cloud-sync`, `nexus-core`, `nexus-core-node`,
`nexus-creator-memory`, `nexus-execution`, `nexus-orchestration`,
`nexus-session-storage`, `nexus-spoke-adapter` and `apps/nexus42`. Test-support sources
that live under `src/` without a `#[cfg(test)]` gate — such as
`crates/nexus-core-node/src/wire_fixture.rs` — count as production SQL under the
path-based scope and are snapshotted rather than migrated in a later batch; out-of-line
`#[cfg(test)] mod` files such as `apps/nexus42/src/commands/connect/interop.rs` are
excluded by the guard. The guard
`bash tooling/check-sqlx-ownership.sh` prints the current per-crate counts; a number the
command does not print is stale.

## Invariants

- **One store owner.** `crates/nexus-local-db` owns the `state.db` schema, migrations, row
  mapping, SQL and per-aggregate transactions. No other crate adds SQL against the store.
- **New SQL stays in the owner.** A new `sqlx::query`, `sqlx::query_as`, `sqlx::query_scalar`
  or `sqlx::query!` in production Rust outside `crates/nexus-local-db` fails the ownership
  guard. `crates/nexus-local-db/**` is allowed without an allowlist row.
- **Allowlist only shrinks.** Existing out-of-owner sites are snapshotted in
  `tooling/sqlx-query-allowlist.tsv` and are removed from it as they migrate to typed
  `nexus-local-db` functions; rows are deleted, never added, and a stale row, duplicate row
  or count mismatch fails the guard.
- **Transaction boundaries belong to `nexus-local-db`.** Per-aggregate transactions open
  and commit inside the store crate; other crates reach them through typed functions or
  traits, or pass `&mut Transaction` only to an explicit `_in_tx` store function.
- **Ports are typed.** Cross-crate access goes through `nexus-local-db` functions or
  port traits such as `nexus_local_db::works` and `nexus_local_db::runtime_lock`; callers
  do not assemble SQL or sniff store state directly.

## Where it lives

- `crates/nexus-local-db/` — the store owner; `src/creators.rs` —
  `ensure_creator_row_in_tx`; `src/works.rs` and `src/runtime_lock.rs` — port exemplars;
  `migrations/` — the only DDL writer (out of scope for the guard).
- `tooling/check-sqlx-ownership.sh` — the ownership guard; `tooling/sqlx-query-allowlist.tsv`
  — the out-of-owner snapshot.
- `tooling/check-docs-specs.py` — the spec corpus guard.
- Consumer crates holding snapshotted sites: `crates/nexus-capability`, `crates/nexus-cloud-sync`,
  `crates/nexus-core`, `crates/nexus-core-node`, `crates/nexus-creator-memory`,
  `crates/nexus-execution`, `crates/nexus-orchestration`, `crates/nexus-session-storage`,
  `crates/nexus-spoke-adapter` and `apps/nexus42`.

## Change obligations

- **Before merging.** Run `bash tooling/check-sqlx-ownership.sh`; a new out-of-owner SQL
  site is fixed by moving the query into `crates/nexus-local-db` behind a typed function or
  port, not by adding an allowlist row.
- **Migrating a snapshotted site.** Delete its row from `tooling/sqlx-query-allowlist.tsv`
  in the same change that moves the query into `crates/nexus-local-db`.
- **Ownership changes.** Update this page when the store owner, port exposure, scope or
  guard contract changes.
