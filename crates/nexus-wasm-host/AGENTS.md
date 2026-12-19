# nexus-wasm-host — Sandboxed WASM Compute Host

Hosts **WASM compute modules** in a sandboxed [wasmtime](https://wasmtime.dev/)
runtime (V1.61 "Programmable Narrative Progression"). Compute modules are
stateless pure functions: they receive a `ComputeInput` envelope, run inside a
per-invocation sandboxed instance, and return a `ComputeOutput` 4-part envelope
(`state_delta`, `timeline_events`, `new_key_blocks`, `battle_report`).

This crate is the **runtime** that P3 (`narrative.compute` capability) calls
into. It does **not** wire itself into the daemon — that is P-last.

## Architecture (compass grill decisions)

| Decision | Resolution |
| --- | --- |
| Q1 Runtime | `wasmtime` (Bytecode Alliance) |
| Q6 Sandbox | **Per-invocation sandbox.** Stateless pure function. Fresh instance per `compute()` call. |
| Q6 Limits | **Fuel** (default 10M instructions) + **memory cap** (default 64 MiB via wasmtime `StoreLimits` — `StoreLimitsBuilder::memory_size(sandbox.max_memory_bytes)` in `compute.rs`, default from `nexus-compute-policy`'s `DEFAULT_MEMORY_MIB`) + **wall-time** (default 30s via epoch-interruption watchdog). |
| Q8 Output | Standard 4-part envelope from `schemas/daemon-api/compute/`. |

## Module ABI (V1 envelope)

A compute module targets `wasm32-unknown-unknown` (no WASI required) and exports:

| Export | Signature | Purpose |
| --- | --- | --- |
| `alloc` | `(len: u32) -> u32` | Allocate `len` bytes in linear memory; return pointer. Lets the host place input JSON and reserve output space inside the module. |
| `init` | `() -> ()` | Optional one-shot setup (called once after instantiation if present). |
| `compute` | `(in_ptr: u32, in_len: u32, out_ptr: u32, out_cap: u32) -> i64` | Read `ComputeInput` JSON from `[in_ptr, in_ptr+in_len)`, compute, write `ComputeOutput` JSON to `[out_ptr, out_ptr+written)`, return `written`. Return `< 0` on error (`-1` = generic error, `-2` = output buffer too small). |

The host whitelists two imported host functions (module namespace `nexus`):

| Import | Signature | Behavior |
| --- | --- | --- |
| `nexus::kb_read` | `(id_ptr, id_len, out_ptr, out_cap) -> i64` | Look up a KnowledgeEntry by ID in the invocation's `key_blocks` snapshot; write its JSON to `out`. Returns bytes written, `-1` if not found, `-2` if `out_cap` too small. |
| `nexus::narrative_query` | `(q_ptr, q_len, out_ptr, out_cap) -> i64` | Return narrative context JSON (V1: passes through `narrative_state` from the envelope; full query engine is a later iteration). Same return convention. |

## Key Rules

- **Contracts-first**: `ComputeInput` / `ComputeOutput` / `NexusTimelineEvent`
  come from `nexus-contracts` (generated); `key_blocks` entries stay opaque JSON
  carrying the serialized spoke record. Do not hand-write duplicate DTOs.
- **No cross-call state**: each `compute()` builds a fresh `Store` + `Instance`.
  Never cache instance state across calls.
- **Embedded modules are compiled from source at build time**: the `.wasm`
  blobs under `embedded-modules/` are **generated** (gitignored) by `build.rs`,
  which compiles each module from repo-root `modules/<id>/` via
  `cargo build --release --target wasm32-unknown-unknown` when the embedded copy
  is missing or stale. `build.rs` also injects the manifest's `wasm_sha256`
  field, computed from the compiled `.wasm` bytes, so the embedded manifest↔wasm
  pair is always content-consistent (the loader's pairing check — Greptile P1 —
  can never reject an embedded module). The `wasm32-unknown-unknown` target is
  therefore **required** to build this crate: `rustup target add wasm32-unknown-unknown`.
  CI installs it in the Rust jobs that build this crate (`.github/workflows/ci.yml`).
  Module authoring: see repo-root `modules/README.md`.
- **Sandbox limits are non-negotiable**: a module that exhausts fuel, exceeds the
  memory cap, or runs past the wall-time deadline traps and is reported as a
  `ComputeError`, never crashing the host.
- **Manifest-driven validation** (V1.62): When `manifest.schemas` is declared,
  the host validates `ComputeInput.key_blocks` (per
  `key_block_attributes[block_type]` and `key_block_state[block_type]`),
  `ComputeInput.invocation`, and `ComputeOutput.battle_report` against the
  declared JSON-Schema fragments. Validation failure →
  `ComputeError::ManifestValidationFailed { path, detail }`. Omitted schemas
  fields → no validation for that aspect (backward-compatible with V1.61).

## Dependencies

- `nexus-contracts` (generated wire types)
- `wasmtime` (runtime), `serde`/`serde_json`, `thiserror`, `include_dir`
