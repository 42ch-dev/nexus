# nexus-provider-conformance — Provider Stream Conformance Runner

Neutral conformance gate for retained wire `ProviderHostEvent` streams. A PR
that drifts the wire provider stream lifecycle fails in CI without credentials.

## Purpose

This crate consumes the retained wire contract type
`nexus_contracts::generated::core::ProviderHostEvent` and asserts stream-level
invariants over one operation stream, producing a typed `ConformanceReport` of
`ConformanceFinding`s. It stays provider-neutral: drivers live in `agents-hub`
and the host mapping lives in `nexus-core`.

## Key Rules

- **Wire contract only**: the runner asserts invariants over retained
  `ProviderHostEvent` streams. It never parses vendor frames or spawns provider
  processes.
- **Neutral**: no provider-specific logic. The runner is a pure function of the
  wire stream plus the `ConformanceConfig` bounds.
- **No new external dependencies**: path dep on `nexus-contracts` only; reuse
  workspace-managed `futures-util` / `tokio`. Zero registry additions.
- **Typed findings**: every violation is a `ConformanceFinding` carrying an
  `InvariantId` and event-index evidence.
- **Drift gate**: closed-set checks (`error_category` token set, finish reason,
  session stop reason, status level) fail on any value outside the contract
  set — a new vendor token or enum variant must trip conformance, never pass
  silently.
- **Not wired into product binaries**: this crate is a CI/test-only gate.

## Dependencies

- `nexus-contracts` — retained wire `ProviderHostEvent` contract type

## Module Layout

- `lib` — `run_conformance` entry point and `ProviderHostEventStream`
- `model` — `ConformanceReport`, `ConformanceFinding`, `InvariantId`, `ConformanceConfig`
- `invariants` — per-invariant checks: `started`, `bounds`, `ordering`, `terminal`, `stop_reason`, `values`

## Design Reference

See `docs/specs/agents/agent-host.md` §3.4.
