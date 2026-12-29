# CI Gates and Native Artifacts

## Scope

The pull-request and post-merge GitHub Actions gate structure for the Nexus monorepo, the content-addressed native artifact lane that feeds the fast pull-request jobs, and the ownership of Actions cache storage. It describes which checks run before merge, which run on `main` or on the nightly schedule, and how a prebuilt native binary reaches JavaScript tests. It does not describe product behavior or the release packaging pipeline.

## Current state

### 1. Pull-request gate

The pull-request gate is deliberately split between checks that need no native compilation and proofs that run after merge or on the nightly schedule.

| Workflow / job | Pull request | `main` push | Nightly / dispatch | Role |
| --- | --- | --- | --- | --- |
| `CI` — TypeScript, schema, docs, script, UI and small Rust guards | runs when their path filters match | same | `workflow_dispatch` | Fast correctness gate |
| `CI` — `nexus-service boot & bind-gate regressions` | runs when `service-native` matches; restores the Linux native artifact cache | same | `workflow_dispatch` | Service boot, bind gate and native facade tests without a cold Rust compile on a cache hit |
| `CI` — Rust test and feature cohorts | runs when `rust` matches | same | `workflow_dispatch` | Rust unit, integration and feature checks |
| `Platform Behaviour` — `desktop-clean-home` | runs on `ubuntu-latest` when `desktop` matches; restores the Linux addon | same | `workflow_dispatch` | Platform-neutral desktop host tests; no macOS runner queue in the PR lane |
| `Platform Behaviour` — `platform-subset` | runs on hosted `windows-latest` when `rust` matches | runs on hosted Windows and self-hosted macOS when `rust` matches | `workflow_dispatch` | Platform-specific Rust behavior proof; the macOS arm runs on push and `workflow_dispatch` only |
| `Native Artifacts` — build artifacts | not triggered | runs on native-input paths | nightly schedule and `workflow_dispatch` | Builds and caches the native addon and fixture binaries |
| `Native Artifacts` — macOS desktop proof | not triggered | not triggered | nightly schedule and `workflow_dispatch` | Runs the complete desktop host suite on macOS from the `darwin-arm64` artifact |
| `RFT Native Package Proof` | not triggered | runs on native-proof paths | nightly schedule and `workflow_dispatch` | Four-platform native package, inspection and install proof |

`Platform Behaviour` on a pull request therefore has at most three jobs: `Classify changed files`, the Linux `Desktop clean-home tests` job, and the hosted Windows `Platform subset` job when `rust` matches. The Linux job runs `pnpm --filter nexus-desktop-electron run test` (the explicit file list in `apps/desktop-electron/package.json` is the single source and excludes `verify-launch.test.mjs`, which exercises the macOS-only direct-exec probe through `plutil`), and the nightly macOS desktop proof runs `pnpm --filter nexus-desktop-electron run test:macos` (that same explicit list plus `tests/verify-launch.test.mjs`) after the `darwin-arm64` artifact has been produced; new desktop test files must be manually registered in that package's `test`/`test:macos` scripts rather than being auto-discovered by globs. The Windows platform subset runs on `pull_request` as well as on `main` and dispatch; the self-hosted `macos-arm64` subset stays off pull requests (push and `workflow_dispatch` only) to preserve local runner capacity.

### 2. Native artifact lane

`.github/workflows/native-artifacts.yml` builds two platform artifacts:

- `linux-x64` on `ubuntu-latest`: `packages/nexus-native/native/{nexus_core_node.node,compatibility.json}`, `packages/nexus-native-linux-x64-gnu/native/{nexus_core_node.node,compatibility.json}`, `target/debug/nexus42` and `target/debug/native-wire-fixture-seed`.
- `darwin-arm64` on the self-hosted macOS ARM64 runner (`[self-hosted, macOS, ARM64]`): `packages/nexus-native/native/{nexus_core_node.node,compatibility.json}` and `packages/nexus-native-darwin-arm64/native/{nexus_core_node.node,compatibility.json}`.

`scripts/native-artifact-key.mjs` computes the content identity from `git ls-files -s` blob ids of `Cargo.toml`, `Cargo.lock`, `.cargo/`, the Rust toolchain file when present, `crates/`, `modules/`, `apps/nexus42/`, `packages/nexus-native/scripts/build.mjs` and `packages/nexus-native/package.json`, combined with the active `rustc --version`. The cache key is `nexus-native-v1-<slug>-<hash>`; TypeScript and documentation commits that do not change those inputs keep the same key.

`Native Artifacts` restores the key before building. On a miss it runs `packages/nexus-native/scripts/build.mjs`, and for `linux-x64` also builds the `nexus42` CLI and `native-wire-fixture-seed` binary with `cargo build --locked`, verifies the staged files and saves the cache. On a hit it skips the build. The workflow runs on a nightly schedule, on `main` pushes touching native inputs, and on `workflow_dispatch`.

The pull-request `nexus-service` job restores the `linux-x64` key (addon manifests, `nexus42` and `native-wire-fixture-seed`); on a cache miss it runs `build.mjs` and both `cargo build --locked` commands. The Linux `desktop-clean-home` job restores the same key for the addon paths and on a miss runs only `build.mjs` (it does not use the CLI or seed). The artifact path is a cache, not a condition for running a test: both jobs verify the restored or rebuilt files before running tests.

### 3. Test binary resolution

JavaScript suites that need the fixture seed or the CLI resolve them through `scripts/native-bins.mjs`:

- `NEXUS_NATIVE_SEED_BIN` points at the prebuilt `native-wire-fixture-seed`;
- `NEXUS42_BIN` points at the prebuilt `nexus42` CLI;
- `NEXUS_NATIVE_ADDON_PREBUILT=1` tells the native facade test that the addon is already staged and must not invoke `build.mjs` again.

The service job sets those variables to the restored or rebuilt paths under `target/debug/`. `pnpm --filter @42ch/nexus-service run test:ci` runs `tsc` and the service test runner without the local `test` script's addon build. Local `pnpm test` commands retain the cargo path when the variables are unset.

### 4. Cache ownership

- `RFT Native Package Proof` carries no `Swatinem/rust-cache` steps; its four platform jobs no longer retain multi-gigabyte Rust target caches.
- `nexus-service-regressions` carries no `Swatinem/rust-cache`; it owns only the content-addressed native artifact cache entries.
- Remaining `Swatinem/rust-cache` entries in `ci.yml` save only on `main` (`save-if: github.ref == 'refs/heads/main'`), so pull-request runs restore main caches without writing duplicate entries.
- `Platform Behaviour` platform-subset caches also save only on `main` (`save-if: github.ref == 'refs/heads/main'`); pull-request Windows runs restore without writing branch-specific entries, and the self-hosted macOS leg runs only on push and `workflow_dispatch` (not pull requests).

## Invariants

- **A cache hit never removes a test.** Both the service and desktop jobs verify the native files they need and run their full test lists whether the artifact was restored or rebuilt.
- **A cache miss rebuilds the missing artifact.** The service fallback uses `build.mjs` plus both `cargo build --locked` commands; the desktop fallback uses `build.mjs` for the addon it loads.
- **The artifact key covers every native build input.** A change to the Rust workspace, module tree, CLI crate, loader build script, lockfile or toolchain file changes the key; a change to those inputs without changing the key is a defect.
- **Pull-request checks stay off hosted macOS.** The desktop PR job runs on Linux; macOS desktop coverage runs in the nightly/dispatch proof after the darwin artifact exists.
- **Hosted Windows platform proof runs before merge; macOS arm and package proofs remain post-merge or nightly.** `platform-subset` on `windows-latest` runs on pull requests and `main`; the self-hosted `macos-arm64` subset and `RFT Native Package Proof` stay on `main`, the schedule or dispatch.
- **Green CI remains a merge precondition.** Moving a proof to a post-merge lane does not make a failed pull-request check ignorable.
- **Actions cache usage is bounded by owner.** Proof lanes do not compete with pull-request Rust caches for the repository's 10 GB Actions cache pool.

## Where it lives

- `.github/workflows/native-artifacts.yml` — nightly/main/dispatch native artifact build and macOS desktop proof.
- `.github/workflows/ci.yml` — pull-request CI matrix, service artifact restore and `main`-only Rust cache saves.
- `.github/workflows/platform-behaviour.yml` — Linux desktop clean-home PR job, Windows platform subset on PR, and macOS arm subset on push and `workflow_dispatch` only.
- `.github/workflows/rft-native-proof.yml` — post-merge/nightly four-platform package proof without Rust target caches.
- `scripts/native-artifact-key.mjs` — Git-blob content key for native artifacts.
- `scripts/native-bins.mjs` — prebuilt binary resolution for JavaScript tests.
- `apps/nexus-service/package.json` — `test:ci` script; `apps/nexus-service/tests/helpers/spawn.mjs` — prebuilt resolution in service test helpers.
- `packages/nexus-native/tests/` — native facade suites that consume the prebuilt seed and addon.

## Change obligations

- **Gate move.** Changing which workflow runs on `pull_request`, `push`, the nightly schedule or `workflow_dispatch` updates the table in `## Current state` in the same change.
- **Native build input.** Changing a native build input, build flag, output path or key format updates `scripts/native-artifact-key.mjs` or the key prefix and this page in the same change.
- **Cache policy.** Adding or removing an Actions cache owner, changing `save-if` scope or changing the cache path list updates `### 4. Cache ownership` in the same change.
- **Test binary contract.** Adding another prebuilt binary or changing the environment variables used by test helpers updates `### 3. Test binary resolution` and the helper implementation in the same change.
- **Proof retirement.** If a post-merge proof is replaced by an equivalent pull-request check, remove its row from this page rather than leaving a retired lane described as current.
