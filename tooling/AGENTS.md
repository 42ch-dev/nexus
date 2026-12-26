# Tooling — Codegen Pipeline & CI

## Pre-merge / PR Checklist

Before merging, run the same checks as CI (`.github/workflows/ci.yml`):

1. `pnpm run validate-schemas`, then `pnpm --filter nexus-schema-validator test` — validate JSON Schema files and run the actor contract fixtures.
2. Ensure the `wasm32-unknown-unknown` target is installed (CI's verify-codegen job sets it; `nexus-wasm-host`'s build.rs compiles embedded modules from source), then `pnpm run codegen`, `pnpm --filter nexus-codegen test`, then `git diff --exit-code packages/nexus-contracts/src/generated/` — the published TypeScript wire types must be committed fresh; this is a published-surface freshness check, not a version/hash gate. Then `pnpm --filter @42ch/nexus-native run build`, `pnpm --filter @42ch/nexus-provider-acp run build`, `pnpm --filter @42ch/nexus-service run build`, `pnpm --dir apps/desktop-electron run build`, and `pnpm run typecheck` (`pnpm -r run typecheck` in the root package) — the four builds cover the consumers that expose only `build` (desktop consumes service's emitted declarations) and `pnpm run typecheck` covers the rest. Confirm both generated trees exist: `test -d packages/nexus-contracts/src/generated && test -f packages/nexus-contracts/src/generated/index.ts`, `test -d crates/nexus-contracts/src/generated && test -f crates/nexus-contracts/src/generated/mod.rs`.
3. `./tooling/check-wire-drift.sh` — wire schema drift detection (runs `cargo test -p nexus-contracts --test schema_drift_detection`)
4. `bash tooling/check-codegen-callsite-coverage.sh` — compile every generated-contract callsite
5. `cargo +"$FMT_NIGHTLY" fmt --all -- --check` — pinned nightly rustfmt required (matches CI `FMT_NIGHTLY`; see root `AGENTS.md` for the pin)
6. `SQLX_OFFLINE=true cargo clippy --all --all-targets -- -D warnings`, then `cargo clippy -p nexus-config-metadata -p nexus-preset --target x86_64-pc-windows-msvc --no-deps --all-targets --features nexus-preset/windows-cross-lint -- -D warnings` — lint warnings fail CI; the second command covers the opted-in Windows-gated crates

## Wire Schema Drift Detection

`./tooling/check-wire-drift.sh` validates that every registered JSON Schema matches its generated Rust struct. Add new schemas to `build_schema_map()` in `crates/nexus-contracts/tests/schema_drift_detection.rs`. Use `CheckMode::Strict` for wire types, `CheckMode::Subset` for local-only superset types.

## Rust Formatting

- Use `cargo +"$FMT_NIGHTLY" fmt --all` before commit. Stable `cargo fmt` cannot apply `.rustfmt.toml`'s `ignore` field and would incorrectly reformat generated code under `crates/nexus-contracts/src/generated/`.
- CI runs `cargo test` in the `rust-tests` matrix (one row per crate group), `preset-content-checks`, `rust-connect-host`, `rust-memory-remote`, `rust-core-feature-cohorts`, `rust-core-domain-owners`, `rust-core-host-execution`, and `rust-core-host-state` jobs. Run `cargo test --all` locally before a PR to cover crates those rows do not select.
