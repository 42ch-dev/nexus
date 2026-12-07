# Tooling — Codegen Pipeline & CI

## Pre-merge / PR Checklist

Before merging, run the same checks as CI (`.github/workflows/ci.yml`):

1. `pnpm run validate-schemas` — validate JSON Schema files
2. `pnpm run codegen`, then `git diff --exit-code packages/nexus-contracts/src/generated/` — the published TypeScript wire types must be committed fresh; this is a published-surface freshness check, not a version/hash gate. Then `pnpm --filter @42ch/nexus-native run build`, `pnpm --filter @42ch/nexus-provider-acp run build`, `pnpm --filter @42ch/nexus-service run build`, `pnpm --dir apps/desktop-electron run build`, and `pnpm run typecheck` — the four builds cover the consumers that expose only `build` (desktop consumes service's emitted declarations) and `pnpm run typecheck` covers the rest.
3. `./tooling/check-wire-drift.sh` — wire schema drift detection (runs `cargo test --test schema_drift_detection`)
4. `bash tooling/check-codegen-callsite-coverage.sh` — compile every generated-contract callsite
5. `cargo +nightly fmt --all -- --check` — nightly rustfmt required
6. `SQLX_OFFLINE=true cargo clippy --all --all-targets -- -D warnings` — lint warnings fail CI
7. `pnpm run typecheck` — TypeScript contract package

## Wire Schema Drift Detection

`./tooling/check-wire-drift.sh` validates that every registered JSON Schema matches its generated Rust struct. Add new schemas to `build_schema_map()` in `crates/nexus-contracts/tests/schema_drift_detection.rs`. Use `CheckMode::Strict` for wire types, `CheckMode::Subset` for local-only superset types.

## Rust Formatting

- Use `cargo +nightly fmt --all` before commit. Stable `cargo fmt` cannot apply `.rustfmt.toml`'s `ignore` field and would incorrectly reformat generated code under `crates/nexus-contracts/src/generated/`.
- CI runs `cargo test` in the `rust-tests` matrix (one row per crate group) plus the feature-cohort, connect-host, and memory-remote jobs. Run `cargo test --all` locally before a PR to cover crates those rows do not select.
