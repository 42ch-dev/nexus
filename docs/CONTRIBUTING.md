# Contributing to Nexus

Thank you for helping improve Nexus. This document is the contributor guide: setup, day-to-day workflows, and the pre-PR checklist that mirrors CI.

- **Command cheat sheet** (dev servers, builds, tests): root [`README.md`](../README.md) → **Development**
- **Repository layout, naming, agent rules**: root [`AGENTS.md`](../AGENTS.md)
- **Codegen details**: [`docs/CODEGEN.md`](CODEGEN.md)

## Code of conduct

This project follows the [Contributor Covenant Code of Conduct v2.1](../.github/CODE_OF_CONDUCT.md), which defines expected behavior, the enforcement ladder, and how to report unacceptable behavior privately.

## Prerequisites

- **Node.js** 22 or newer (`engines.node` in root `package.json`)
- **pnpm** 11 or newer (CI uses pnpm 11)
- **Rust** stable with `clippy` (and `rustfmt` component on stable is not sufficient — see below)
- **Pinned nightly `rustfmt`** — required so local formatting matches CI. Current pin: **`nightly-2026-06-26`** (see `FMT_NIGHTLY` in [`.github/workflows/ci.yml`](../.github/workflows/ci.yml)).

  ```bash
  rustup toolchain install nightly-2026-06-26 --component rustfmt
  ```

  Stable `cargo fmt` ignores workspace `.rustfmt.toml` `ignore` rules and can incorrectly reformat generated code under `crates/nexus-contracts/src/generated/`.

- **Optional — desktop shell:** macOS when working on `apps/desktop-electron` (Electron host; unsigned arm64/x64 packaging)
- **Optional — WASM host crate:** `rustup target add wasm32-unknown-unknown` when touching `nexus-wasm-host`

## Getting started

```bash
git clone --filter=blob:none --recurse-submodules https://github.com/42ch-dev/nexus.git
cd nexus
pnpm install --frozen-lockfile
```

`--recurse-submodules` initializes [`.agents/skills/`](../.agents/skills) (ACP skill root). After a plain clone or pull, if skill dirs are empty:

```bash
git submodule update --init --recursive
```

### Scoped Rust build cache (recommended)

To keep `target/` out of the checkout and give each checkout its own cache, use [direnv](https://direnv.net/) with the repo-root [`.envrc`](../.envrc):

```bash
direnv allow
tooling/check-target-dir.sh   # fails when this shell's CARGO_TARGET_DIR is not this checkout's
```

Without direnv, export the dir this checkout owns — the canonical `${XDG_CACHE_HOME:-$HOME/.cache}/nexus-target` for the main checkout, `${XDG_CACHE_HOME:-$HOME/.cache}/nexus-target-<name>` for a worktree — and confirm it with `tooling/check-target-dir.sh`. No two checkouts share one target dir: cargo reuses a fresh-looking `rmeta` from whatever checkout wrote it into that dir.

Do **not** set `target-dir` in `~/.cargo/config.toml` — that applies to every Rust project on the machine.

### Worktrees

Feature work must live in a linked worktree under `.worktrees/<name>/`. The integration checkout is `.worktrees/iteration-<id>/` (on an `iteration/<id>` branch) and is reserved for merges and final integration verification — it is not a feature development slot.

After every `git worktree add`, initialize that checkout's submodules with the checked-in initializer rather than copying `.git` metadata:

```bash
git worktree add .worktrees/<name> -b feat/<name>
node scripts/init-worktree-submodules.mjs --worktree "$PWD/.worktrees/<name>"
```

The initializer runs native `git submodule update --init --recursive` for the submodules that are missing and validates the ones that are already initialized, so a repeated call is a validated no-op: each submodule keeps its own administrative directory, index, config and HEAD, and an intentional pin difference is reported rather than reset. It writes exactly one JSON object to stdout and exits `0` (checkout valid, submodules validated or initialized), `1` (Git, safety or operational refusal — the reason is on stderr, and the refusal object's `code` says what the failure left behind: `init.refuse.preflight` left the checkout exactly as it was — either this run attempted no mutation at all (`initialized_paths: null`) or it ran the native update and completed no submodule (`initialized_paths: []`); `init.refuse.partial` means at least one submodule is initialized, initialization is not transactional, nothing is rolled back, and `initialized_paths` lists those paths (≥ 1, re-observed read-only); `initialized_paths` is also `null` when the checkout could not be re-read (an unknown state, never an empty one); re-run to validate the initialized subset and finish the rest) or `2` (invalid invocation). Anything that is not a linked checkout directly under `<main>/.worktrees/<name>` — the main checkout, a plain directory, a copied `.git` pointer, a symlink escape — is refused, never repaired.

Then activate the checkout's [`.envrc`](../.envrc) (`direnv allow`) and confirm the scoped cache:

```bash
cargo metadata --no-deps --format-version 1 | jq -r .target_directory
```

Only the main checkout uses the canonical `${XDG_CACHE_HOME:-$HOME/.cache}/nexus-target`; every worktree — feature and integration alike — gets its own `${XDG_CACHE_HOME:-$HOME/.cache}/nexus-target-<name>`. See [Worktree lifecycle and reclamation](#worktree-lifecycle-and-reclamation) for the concurrency budget and the exit checklist.

## Day-to-day development

Root [`package.json`](../package.json) exposes shortcuts for common tasks. Run from the repository root.

| Task | Command |
|------|---------|
| CLI + web dev (one command) | `pnpm run dev` → validates the prepared `nexus42` artifact, starts or attaches the standalone TS service on 127.0.0.1:8420 (detached when it is not already running), then runs the Vite dev server in the foreground (`scripts/dev-cli-web.sh`). It never runs Cargo |
| Desktop dev | `pnpm run dev:desktop` (Electron host over the built web dist) · `pnpm run dev:desktop:web` (Vite HMR + host) |
| TS workspaces build | `pnpm run build` (all TS workspaces; desktop packaging is a separate command) |
| Web / Studio build | `pnpm run build:web`, `pnpm run build:design-studio` |
| Desktop bundle | `pnpm run build:desktop -- --arch <arch>` (unsigned Electron packaging; see below) |
| CLI build | `pnpm run build:cli` or `pnpm run build:cli:release` |
| TS tests | `pnpm run test`, or `pnpm run test:web` / `pnpm run test:design-studio` |
| TS typecheck | `pnpm run typecheck` |
| Schema validate + codegen | `pnpm run validate-schemas`, `pnpm run codegen` |

Build individual npm packages when needed:

```bash
pnpm -F @42ch/nexus-contracts build
pnpm -F @42ch/nexus-ui build
```

The dev shortcut runs the **standalone TypeScript service** (`node apps/nexus-service/dist/main.js --home <home> --host 127.0.0.1 --port <port>`, started detached by `scripts/dev-cli-web.sh` when the endpoint is idle). It requires an already-built native addon plus a compatible `nexus42` artifact and manifest, and it never runs Cargo: a missing or incompatible artifact fails fast with `pnpm dev:backend:refresh`. The retired `nexus42 daemon` composition is gone, so no CLI command starts, stops, statuses or proxies the service. `pnpm run dev:backend:refresh` is the only ordinary DX path that runs Cargo or codegen, and only after Rust or contract edits; frontend-only and TS route/provider edits with an unchanged native/schema contract run zero Cargo. To exercise the whole public path against a real `dsh` runtime — Creator/workspace setup, one admitted workflow, the authorized workspace effect, cancel and restart — use the root [README Quick Start](../README.md#quick-start).

### Iteration vs pre-PR scope

During daily work, prefer **scoped** commands for the crate or app you are editing:

```bash
cargo check -p <crate>
cargo test -p <crate>
cargo clippy -p <crate> -- -D warnings
```

Before opening a PR, run the gates in [Local checks (mirror CI)](#local-checks-mirror-ci) below for the jobs your change can trigger.

See [`AGENTS.md`](../AGENTS.md) for `target/` disk hygiene and when to run `cargo clean`.

### Desktop packaging (Electron)

The desktop host lives in [`apps/desktop-electron`](../apps/desktop-electron). It produces **unsigned** macOS `.app` / `.dmg` for arm64 and x64 — no signing, notarization, or auto-update lane.

```bash
pnpm run dev:desktop                     # Electron host over the built web dist
pnpm run dev:desktop:web                 # Vite HMR + Electron host
pnpm run build:desktop -- --arch arm64   # native arch is the default
```

`nexus42 desktop bundle --arch <arch>` delegates to the same driver. Dev requires a prepared native payload; the package driver fails closed when compiled prerequisites (web dist, service build, native payload) are missing. See [`apps/desktop-electron/AGENTS.md`](../apps/desktop-electron/AGENTS.md).

## Worktree lifecycle and reclamation

A feature track is opened, measured and reclaimed inside the slice that owns it: a feature's cache and worktree are never parked until the end of an iteration. Reclamation is immediate and scoped, and it is never a reason to serialize independent work — each slice reclaims its own footprint as soon as it is done with it.

### Sizing concurrency (resource budget)

```
K = min(ready independent tasks, floor(disk budget / per-track target estimate), max(1, cores / 2))
```

Round the available tracks down; zero ready tasks means zero development tracks. The measured 2026-09-25 example — 10 cores, 32 GiB RAM, a ~120 GiB disk budget and 20 GiB per track — gave `K=2` with two ready plans and `K=4` once four independent tasks were ready, so the number follows ready work and its dependencies, not a standing worktree limit.

Two watermarks gate every new track:

| Watermark | Threshold |
|-----------|-----------|
| Root filesystem free space | ≥ 90 GiB |
| Sum of all feature target directories | ≤ 120 GiB |

If either fails, reclaim first and re-measure before scheduling. A failing watermark is never a reason to refuse concurrency.

### Ownership receipt (the inventory)

The sweeper is driven by a version-1 inventory: a non-authoritative ownership receipt for one scheduling checkpoint. It is read-only input — the workflow snapshot and real Git facts stay the authority for what is claimed and protected, and the receipt never authorizes a deletion.

```json
{
  "version": 1,
  "workflow_id": "<iteration-id>",
  "active_plan_ids": ["<plan-id>"],
  "scheduling": {
    "ready_independent_tasks": 2,
    "disk_budget_bytes": 128849018880,
    "per_track_target_estimate_bytes": 21474836480
  },
  "tracks": [{
    "track_id": "<track-id>",
    "plan_id": "<plan-id>",
    "worktree": "<absolute-repo>/.worktrees/<name>",
    "branch": "feat/<name>",
    "target": "<absolute-cache-root>/nexus-target-<name>",
    "temporary_paths": ["<absolute-temporary-build-path>"],
    "producer_stopped": true,
    "state": "completed"
  }]
}
```

`active_plan_ids` must name every claimed non-Done plan (and every leased plan) from the snapshot; a track's `worktree` must be the canonical `<repo>/.worktrees/<name>` linked checkout of this repository on its declared branch; `target` must be exactly the `.envrc`-derived directory for that checkout — `nexus-target-<name>` — and the canonical `nexus-target` is never a track's target; `temporary_paths` are exact absolute receipt paths, never globs; `state` is `active` or `completed`, and `producer_stopped` is a required boolean.

### Checklist

1. **Create and record.** Add the worktree under `.worktrees/<name>/` and initialize it (see [Worktrees](#worktrees)). Record the track's ownership receipt: owner/track id, the exact feature worktree path, the exact target to reclaim, and every temporary build path the task will create.
2. **Stop the producer.** No build, codegen step or agent may still be writing into the target or the temporary paths when reclamation starts; the receipt's `producer_stopped` must be true.
3. **Remove the owned feature target before the merge**, together with its temporary build products, in the same task/track slice — only that track's `nexus-target-<name>`, never the canonical cache or a peer's.
4. **Merge under review, then release ownership.** The merge and the ownership release are proven separately, and the worktree is reclaimed only after both.
5. **Sweep first — dry run.** The sweeper proposes; without `--apply` it deletes nothing. Run it from the repository's **main** checkout (`--repo` must be the main worktree, exit `2` otherwise), and pass `--harness`, the control directory that holds `workflows/<id>/snapshot.json` for the workflow being swept:

   ```bash
   node scripts/worktree-sweep.mjs \
     --repo "$PWD" \
     --harness <absolute-control-harness-dir> \
     --workflow <iteration-id> \
     --inventory <absolute-inventory.json>
   ```

6. **Apply only for a completed, merged, released, producer-stopped track:**

   ```bash
   node scripts/worktree-sweep.mjs \
     --repo "$PWD" \
     --harness <absolute-control-harness-dir> \
     --workflow <iteration-id> \
     --inventory <absolute-inventory.json> \
     --apply
   ```

   `--apply` re-verifies every fact immediately before each mutating step, removes the exact scoped target/temporary paths itself, and hands each worktree and branch to the installed harness cleanup. Deletion is **engine-first**: that cleanup is the authority that decides whether a worktree or branch is removable, and the sweeper never deletes either itself — when the cleanup declines the branch after the fallback in step 7, the workflow-level cleanup checkpoint owns that release. The one bounded exception is the two measured engine refusals documented in step 7: only there does the checklist take the documented exact-path non-force route, and never as a general permission. The sweeper never forces, never uses a wildcard, and never runs `git submodule deinit`.
7. **The two measured non-forced obstacles.** A non-forced removal may legitimately refuse on this repository; both cases are reported, and both are reclaimed through the same documented exact-path route.
   - **A worktree that carries submodules.** `git worktree remove` refuses with `fatal: working trees containing submodules cannot be moved or removed`, and the refusal survives `git submodule deinit --all` — which unregisters the submodule in the shared superproject config and is therefore never a cleanup step here. The sweeper records the refusal verbatim and then takes the non-force route: `rm -rf <exact worktree path>` followed by `git worktree prune`, then re-observes.
   - **An ignored-only build footprint in a reviewed checkout.** A clean tracked tree can still refuse as dirty because build preparation left ignored outputs behind (measured example from one worktree: `node_modules/` 119 M, `packages/nexus-contracts/dist/` 3.4 M, `apps/nexus-service/dist/` 472 K — 718 M), so the harness cleanup answers `cleanup.refuse.dirty-worktree`. Once the owner is merged and released, the sweeper enumerates those exact ignored paths with their measured sizes, reports them, and reclaims through the same non-force route. Genuine tracked or untracked dirt stays a refusal that mutates nothing.

   Either way the route is exact-path only. **No `--force`, no wildcard `rm -rf`, no home-directory-wide deletion, and no `git submodule deinit`.** After the fallback the harness cleanup may also decline the branch candidate, because the worktree record it keyed on is now pruned; the branch is then left as explicit unreclaimed state and released from the workflow-level cleanup checkpoint — the sweeper reports it instead of force-deleting a branch.
8. **Prune — scoped.** A removal leaves the worktree record behind, so the sweeper itself runs `git worktree prune --dry-run` after one and prunes only when that would drop solely that track's own record; a stale entry belonging to something else is retained and reported. Run by hand, follow the same rule.
9. **Prove your own exit.** Verify the track's footprint is gone with raw command output:

   ```bash
   node scripts/worktree-sweep.mjs \
     --repo "$PWD" \
     --harness <absolute-control-harness-dir> \
     --workflow <iteration-id> \
     --inventory <absolute-inventory.json> \
     --check-exit <track-id>
   ```

   `--check-exit` is read-only: it asserts that the named completed track keeps no target or temporary path, no worktree, and no branch, and the track must be declared in the inventory it is given (an undeclared id is exit `2`). A declared branch that still exists is unreclaimed state.

### Checkpoints and exit codes

- **Per-slice exit** (`--check-exit <track-id>`) covers this track only. Other tracks may still be active: a live peer neither blocks your own proof nor gets touched by it.
- **Development convergence** (`--check-convergence`, read-only) requires that, with no feature track left, `git worktree list` contains main + integration only and no unclaimed footprint remains. An active peer blocks convergence — it is reported as protected, never reclaimed — but it never blocks your own exit.
- **Phase 6 close:** after the integrator's authorized integration cleanup, only main remains.

`--check-exit` and `--check-convergence` are mutually exclusive with each other and with `--apply`; combining them is an invalid invocation. Every invocation shares the same exit codes: `0` a valid dry run, a passing check or a fully reclaimed apply; `1` unreadable facts, a failing check, a failed reclamation or a requested completed track that still owns an artifact; `2` an invalid invocation or inventory. Failed reclamation fails the exit/close gate.

Guards are not obstacles: an `active`, `dirty` or `unmerged` refusal protects work, and the answer is to resolve the underlying fact (stop the writer, remove the build output, merge first) — never to force through it.

### Decisions recorded (evaluated, not adopted)

- **sccache — deferred.** It is not installed, and adopting it needs its own measured hit-rate and tooling decision first.
- **Per-track cache quota with `cargo clean -p` — deferred.** Partial cleanup does not establish a zero footprint, and crate graphs vary enough that a fixed quota would be guesswork; exact removal of a completed track's target remains the baseline.
- **Worktree pooling — deferred.** Reusing one worktree across tasks complicates private submodule state and per-track ownership, and buys nothing while two ready tracks fit the budget. Revisit only with setup-time evidence.

These are decisions with evidence gaps, not a backlog promise.

## Schema-first development

JSON Schemas under `schemas/` are the source of truth. TypeScript and Rust contract types are generated; do not hand-edit generated files.

1. Edit or add schemas in `schemas/`.
2. Validate: `pnpm run validate-schemas`
3. Regenerate: `pnpm run codegen` (also rebuilds `@42ch/nexus-contracts`)
4. Implement against generated types in `packages/nexus-contracts/` and `crates/nexus-contracts/`.
5. Add or update tests.
6. **Commit schema changes and all generated output together** so CI’s codegen check passes.

Generated paths checked in CI:

- `packages/nexus-contracts/src/generated/`
- `crates/nexus-contracts/src/generated/`

For wire-type changes, also run `bash tooling/check-wire-drift.sh` before pushing (see checklist below).

## Local checks (mirror CI)

Run these before requesting review. [`.github/workflows/ci.yml`](../.github/workflows/ci.yml) is the authoritative, path-filtered definition: every job below is gated on its own `changes` filter, so run only the jobs your change can trigger. Each `### <job-id>` heading is a CI job id, in workflow order, and lists the local equivalent of every blocking `run:` step. Setup, cache and version-recording steps are not gates and are omitted.

Toolchains these jobs use:

- **Node 22 + pnpm 11** — the default for every `pnpm` and `node --test` step. The `scripts-hermetic` job uses Node 24.18+ with the pinned `@mstar-harness/cli@5.4.1`; the `design-tokens` job runs on Node 24.
- **Rust stable with `clippy`**, plus the **pinned nightly `rustfmt`** installed above — every `cargo` step.
- **`wasm32-unknown-unknown`** — jobs that compile `nexus-wasm-host` or a compute module, whose `build.rs` builds the embedded modules from source: `rustup target add wasm32-unknown-unknown`.
- **`x86_64-pc-windows-msvc`** — `rust-checks` also lints the opted-in crates with Windows-gated code for this target: `rustup target add x86_64-pc-windows-msvc`. The gate is scoped to those crates; it is not a workspace-wide Windows lint.
- **Python 3** — `tooling/check-docs-specs.py` and the inline workspace-version read in the cargo-cache steps.

Rust jobs run under `SQLX_OFFLINE=true`; export it once or prefix each command. Several blocks below contain `exit 1`, so run each fenced block with `bash -e <file>` or after `set -e` — never line by line or whole into an interactive shell. A plain shell keeps going after a command that fails without reaching an `exit 1`, so a paste can hide a failure CI treats as blocking. Stop and fix at the first failure.

### validate-schemas

```bash
pnpm run validate-schemas
```

### verify-codegen

Proves the committed TypeScript generated tree is byte-fresh, that every consumer compiles against regenerated output, and that generated wire types and callsites still line up with the real tree. The Rust tree is not byte-diffed: the presence test, wire drift and compiled callsites verify it semantically. Needs Rust and the wasm32 target, because callsite coverage compiles the workspace.

```bash
pnpm run codegen
pnpm --filter nexus-codegen test
git diff --exit-code packages/nexus-contracts/src/generated/
pnpm --filter @42ch/nexus-native run build
pnpm --filter @42ch/nexus-provider-acp run build
pnpm --filter @42ch/nexus-service run build
pnpm --dir apps/desktop-electron run build
pnpm run typecheck
test -d packages/nexus-contracts/src/generated && test -f packages/nexus-contracts/src/generated/index.ts
test -d crates/nexus-contracts/src/generated && test -f crates/nexus-contracts/src/generated/mod.rs
bash tooling/check-wire-drift.sh
bash tooling/check-codegen-callsite-coverage.sh
```

### rust-checks

Formatting uses the **pinned** nightly rustfmt (`FMT_NIGHTLY` in the workflow):

```bash
cargo +nightly-2026-06-26 fmt --all -- --check
SQLX_OFFLINE=true cargo clippy --all --all-targets -- -D warnings
SQLX_OFFLINE=true cargo clippy -p nexus-config-metadata -p nexus-preset --target x86_64-pc-windows-msvc --no-deps --all-targets --features nexus-preset/windows-cross-lint -- -D warnings
node -e 'for (const { manifest } of require("./tooling/release/version-brackets.json").contract) console.log(manifest)' \
  | while read -r manifest; do cargo fetch --manifest-path "$manifest"; done
node tooling/release/check-contract-packageability.mjs --require-clean
node --test 'tooling/release/*.test.mjs'
```

The second clippy line is the Windows-target gate: the host clippy never compiles `cfg(windows)` code. Its opt-in set is exactly `nexus-config-metadata` and `nexus-preset`; `--no-deps` keeps third-party crates out of the lint set, and `--features nexus-preset/windows-cross-lint` enables that crate's opt-in feature, which builds `nexus-preset`'s `blake3` dependency as pure Rust so the Linux runner needs no MSVC assembler or archiver. `nexus-core` is excluded because its default dependency graph needs an MSVC C toolchain; the native `windows-latest` platform leg already compiles and tests its Windows surface. Do not broaden the crate set into a workspace-wide Windows cross-lint.

To apply formatting locally (instead of check-only):

```bash
cargo +nightly-2026-06-26 fmt --all
```

### verify-sqlx-offline

Proves the committed `.sqlx/` metadata is *sufficient* for every query macro. Freshness is not this gate: `cargo sqlx prepare --check` needs a live database that can describe every query, so it never runs in CI.

```bash
SQLX_OFFLINE=true cargo check --all --all-targets
```

### rust-clippy-connect-host

The opt-in Connect graph is a second, differently feature-unified dependency graph that the default Clippy graph never sees.

```bash
SQLX_OFFLINE=true cargo clippy -p nexus42 --features connect-host --all-targets -- -D warnings
```

### provider-conformance

Spawns the neutral stream-conformance runner against the real native provider adapters; needs `python3` for its scripted speakers.

```bash
SQLX_OFFLINE=true cargo test -p nexus-provider-conformance
```

### typescript-checks

Contracts are built first; the type-aware lint pass resolves workspace imports through each package's built declarations, so native, provider-acp and service are built in dependency order before `lint`.

```bash
pnpm --filter @42ch/nexus-contracts run build
pnpm run typecheck
pnpm --filter @42ch/nexus-native run build
pnpm --filter @42ch/nexus-provider-acp run build
pnpm --filter @42ch/nexus-service run build
pnpm run lint
node --test tooling/check-pre-push-hook.test.mjs
```

### nexus-service-regressions

The boot and bind-gate regressions spawn a real `dist/main.js` that loads the gitignored native addon, so the addon must be staged and the CLI built; a staging step that silently builds nothing must fail here rather than skip the boot. CI asserts its Linux x64 GNU path (`packages/nexus-native-linux-x64-gnu/native/`); other hosts stage under their own `packages/nexus-native-<platform>/native/` directory — assert that pair instead.

```bash
pnpm --filter @42ch/nexus-contracts run build
pnpm --filter @42ch/nexus-native run build
pnpm --filter @42ch/nexus-provider-acp run build
node packages/nexus-native/scripts/build.mjs
test -s packages/nexus-native-linux-x64-gnu/native/nexus_core_node.node
test -s packages/nexus-native-linux-x64-gnu/native/compatibility.json
cargo build --locked -p nexus42 --bin nexus42
pnpm --filter @42ch/nexus-service run test
node apps/nexus-service/tooling/run-service-tests.mjs --self-test
node apps/nexus-service/tooling/check-service-test-discovery.mjs --self-test
node apps/nexus-service/tooling/check-service-test-discovery.mjs
node --test packages/nexus-native/tests/config-publication.test.mjs
```

### web-build

```bash
pnpm run build:web
node --test scripts/workspace-build.test.mjs
pnpm --filter web test
pnpm --filter design-studio test
node --test \
  scripts/public-first-workflow.test.mjs \
  scripts/public-first-workflow-request-guard.test.mjs \
  scripts/dev-backend-manifest.test.mjs \
  scripts/dev-cli-web.test.mjs \
  scripts/proof-rft-dx.test.mjs \
  scripts/rft-inventory.test.mjs
```

### scripts-hermetic

The worktree sweeper and the submodule initializer own destructive or metadata-rewriting paths, so their guard
suites run against disposable fixtures only. Run the default hermetic suites through the same wrapper CI uses:

```bash
pnpm run test:scripts
```

This is `node --test scripts/worktree-sweep.test.mjs scripts/init-worktree-submodules.test.mjs`. Default local
runs need only Node and Git, create no store, and skip the real-engine smoke. CI runs the same wrapper with
`MSTAR_REAL_ENGINE=1` on Node 24.18 after installing the pinned CLI; every fixture remains disposable and no
live harness store is touched.

**Fixture-local engine boundary.** `worktree-sweep.test.mjs` installs a fixture-owned `mstar-harness` on the
fixture `PATH`. It replays only the contract the sweeper consumes — legacy `verdict | kind | ref | reason` rows,
store-era JSON decision envelopes, declared refusal reasons, `--apply` removal/branch behaviour and exit codes —
from rows the fixture declares. Ownership and protection remain the sweeper's: `scripts/worktree-sweep.mjs`
reconciles the fixture facts, owns every protection rule, and decides which operations (if any) to delegate. The
fixture engine only supplies the declared outcomes and performs the fixture operations the sweeper delegates to
it, so the assertions test the sweeper's decisions and delegation, not the engine's judgement. The installed
`mstar-harness` is not required for the default local suites.

**Real-engine smoke (CI-enabled, locally opt-in).** On Node 24.18+, install the pinned CLI and run the full script wrapper:

```bash
# Requires Node 24.18+.
npm install --global @mstar-harness/cli@5.4.1
MSTAR_REAL_ENGINE=1 pnpm run test:scripts
```

The smoke provisions a disposable store inside its fixture repository with `mstar-harness store init
--discard-legacy`, registers a terminal fixture plan through the public CLI, and drives the production sweeper.
It asserts a non-empty proposal, the real submodule refusal, the fallback action, and actual worktree removal.
The sweeper consumes the store-era JSON envelope; this is not a direct CLI-only assertion.

### design-tokens

```bash
node --test tooling/design-tokens/scripts/project-tokens.test.mjs
```

CI runs this suite on Node 24; `scripts-hermetic` uses Node 24.18+.

### nexus-ui

```bash
pnpm --filter @42ch/nexus-ui run build
pnpm --filter @42ch/nexus-ui run typecheck
pnpm --filter @42ch/nexus-ui run test
```

### schema-consistency-check

Schema and wire drift, the knowledge-entry seam scan and its self-test, the graph-pin matrix plus every cohort run against the real workspace, the authoring consumer in both selections, and the work-artifact write guards. The authoring lock diff is conditional on the PR range, matching CI's manifest-only event filter: it runs only when your branch changed `tooling/fixtures/authoring-cohorts/Cargo.toml` against the base (`origin/main` in the block; substitute the target branch your PR merges into). The range needs the merge base, so a shallow clone must fetch full history first (`git fetch --unshallow`); the block fails closed when either the base ref or the merge base is unavailable.

```bash
bash tooling/check-schema-drift.sh
bash tooling/check-wire-drift.sh
bash tooling/check-kb-stub-surface.sh
bash tooling/check-kb-stub-surface.sh --selftest
bash tooling/check-graph-pins.sh
bash tooling/check-graph-pins.sh --cohort domain
bash tooling/check-graph-pins.sh --cohort policy
bash tooling/check-graph-pins.sh --cohort catalog
bash tooling/check-graph-pins.sh --cohort capability
bash tooling/check-graph-pins.sh --cohort connect
cargo fetch --manifest-path tooling/fixtures/authoring-cohorts/Cargo.toml
# A non-manifest dependency bump can legitimately rewrite this lock: inspect the rewrite
# and keep it intentionally. The conditional diff below gates manifest changes only.
# Conditional: this PR changes the fixture's own manifest (CI's `cohort-fixture` filter).
base=origin/main  # replace with the target branch your PR merges into
git rev-parse --verify "${base}^{commit}" >/dev/null || { echo "base ref ${base} not found — set base to your PR target branch" >&2; exit 1; }
# A shallow clone has no merge base; fetch full history first (git fetch --unshallow).
if ! changed=$(git diff --name-only "${base}...HEAD" -- tooling/fixtures/authoring-cohorts/Cargo.toml); then
  echo "cannot diff ${base}...HEAD — fetch full history (git fetch --unshallow) or deepen the clone" >&2
  exit 1
fi
if [ -n "$changed" ]; then
  git diff --exit-code -- tooling/fixtures/authoring-cohorts/Cargo.lock
fi
bash tooling/check-graph-pins.sh --cohort authoring
cargo run --locked --offline --manifest-path tooling/fixtures/authoring-cohorts/Cargo.toml
cargo run --locked --offline --manifest-path tooling/fixtures/authoring-cohorts/Cargo.toml --features authoring
node --test tooling/check-graph-pins.test.mjs
```

Next CI runs the inline negative control (`Work artifact write guard — synthetic direct write must fail`): it writes throwaway fixtures inside the workflow and asserts each is rejected, so there is no standalone local command for it. The live inventory scan and its cfg-classification fixtures follow:

```bash
bash tooling/check-work-artifact-writes.sh
bash tooling/check-work-artifact-writes.test.sh
```

### module-dx

Needs the wasm32 target. Both validators resolve the artifact from `${CARGO_TARGET_DIR:-${PWD}/target}` after entering the module, so they assert the artifact this build just produced rather than a leftover under a module-local `target/` (the recommended `.envrc` redirects `CARGO_TARGET_DIR`). Both also assert the source `manifest.json`, because the conformance test skips (fail-open) when its env pair is unset.

```bash
cargo test --manifest-path modules/nexus-module-sdk/Cargo.toml
cargo test --manifest-path modules/nexus-module-test/Cargo.toml
bash tooling/check-module-sdk-drift.sh
cargo build --release --target wasm32-unknown-unknown --manifest-path modules/basic-combat/Cargo.toml
cd modules/basic-combat
TARGET_DIR="${CARGO_TARGET_DIR:-${PWD}/target}"
WASM="${TARGET_DIR}/wasm32-unknown-unknown/release/basic_combat.wasm"
MANIFEST="${PWD}/manifest.json"
test -f "${WASM}" || { echo "FAIL: ${WASM} missing — real-artifact conformance cannot run"; exit 1; }
test -f "${MANIFEST}" || { echo "FAIL: ${MANIFEST} missing — real-artifact conformance cannot run"; exit 1; }
NEXUS_MODULE_TEST_WASM="${WASM}" NEXUS_MODULE_TEST_MANIFEST="${MANIFEST}" \
  cargo test --manifest-path ../nexus-module-test/Cargo.toml \
    --test fixture_conformance real_basic_combat_artifact_conformance
cd ../..
cargo build --release --target wasm32-unknown-unknown --manifest-path modules/_template/Cargo.toml
cd modules/_template
TARGET_DIR="${CARGO_TARGET_DIR:-${PWD}/target}"
WASM="${TARGET_DIR}/wasm32-unknown-unknown/release/template_dice.wasm"
MANIFEST="${PWD}/manifest.json"
test -f "${WASM}" || { echo "FAIL: ${WASM} missing — template conformance cannot run"; exit 1; }
test -f "${MANIFEST}" || { echo "FAIL: ${MANIFEST} missing — template conformance cannot run"; exit 1; }
NEXUS_MODULE_TEST_WASM="${WASM}" NEXUS_MODULE_TEST_MANIFEST="${MANIFEST}" \
  cargo test --manifest-path ../nexus-module-test/Cargo.toml \
    --test fixture_conformance real_template_artifact_conformance
cd ../..
cargo test -p nexus-wasm-host --test basic_combat
```

### docs-specs

```bash
python3 tooling/check-docs-specs.py
```

### ui-guardrails

The promoted-wrapper forbidden-import and Studio-boundary guard. Run it whenever you touch UI packages or their wrappers:

```bash
bash tooling/check-ui-guardrails.sh
```

### rust-tests

The product test matrix, one row per group, in CI step order: the `cli` and `hosts` rows need the provider-acp test peer built first, and the `orchestration-core` row's named preset suites run before its package command. The `capability` row additionally needs `--features nexus-capability/wasm`, because its wasm-gated half is compiled out under default features.

```bash
# cli and hosts rows — provider-acp test peer
pnpm --filter @42ch/nexus-contracts run build
pnpm --filter @42ch/nexus-provider-acp build

# orchestration-core row — named suites the package set cannot select
cargo test -p nexus-orchestration --test sample_self_check
cargo test -p nexus-preset
cargo test -p nexus-workflow-simulate --lib
cargo test -p nexus-orchestration --lib preset_runtime::tests::parity
cargo test -p nexus-orchestration --test embedded_preset_trajectory --test sample_trajectory

# every row's package set
SQLX_OFFLINE=true cargo test -p nexus-contracts -p nexus-home-layout -p nexus-local-db \
  -p nexus-cloud-domain -p nexus-config-metadata -p nexus-memory-conformance \
  -p nexus-spoke-adapter
SQLX_OFFLINE=true cargo test -p nexus-orchestration -p nexus-creator -p nexus-creator-memory -p nexus-cloud-sync
SQLX_OFFLINE=true cargo test -p nexus-knowledge -p nexus-narrative -p nexus-moment-context-assembly -p nexus-wasm-host
SQLX_OFFLINE=true cargo test -p nexus-capability --features nexus-capability/wasm
SQLX_OFFLINE=true cargo test -p nexus-workflow-ir
SQLX_OFFLINE=true cargo test -p nexus-execution
SQLX_OFFLINE=true cargo test -p nexus42
SQLX_OFFLINE=true cargo test -p nexus-acp-host -p nexus-agent-host
```

### rust-connect-host

The Connect-only runtime bin and its supported verification shape. Needs the wasm32 target: every command below carries `NEXUS42_REQUIRE_WASM_TARGET=1`, so a host without the target fails as a named build error instead of compiling out the retained-compute half (CI sets the same variable job-wide; the assignment is per command, so it never leaks into your shell). An `--exact` filter that matches no test still exits `0`, so each exact check captures one invocation and exits on either a nonzero Cargo status or a missing `test result: ok. 1 passed` line.

```bash
NEXUS42_REQUIRE_WASM_TARGET=1 cargo check -p nexus42 --no-default-features --features connect-host --bin nexus-runtime
NEXUS42_REQUIRE_WASM_TARGET=1 cargo build -p nexus42 --features connect-host --example runtime_smoke_probe
if ! out=$(NEXUS42_REQUIRE_WASM_TARGET=1 cargo test -p nexus42 --features connect-host --test nexus_runtime_smoke \
  headless_runtime_prints_readiness_serves_connect_and_has_no_http_listener -- --exact 2>&1); then
  printf '%s\n' "$out"
  exit 1
fi
if ! printf '%s\n' "$out" | grep -Eq 'test result: ok\. 1 passed'; then
  printf '%s\n' "$out"
  exit 1
fi
NEXUS42_REQUIRE_WASM_TARGET=1 cargo test -p nexus42 --no-default-features --features connect-host --lib commands::connect::
NEXUS42_REQUIRE_WASM_TARGET=1 cargo test -p nexus42 --features connect-host --test connect_token_issue
if ! out=$(NEXUS42_REQUIRE_WASM_TARGET=1 cargo test -p nexus42 --features connect-host --test command_surface_contract \
  v1193_connect_help_describes_served_compute_surface -- --exact 2>&1); then
  printf '%s\n' "$out"
  exit 1
fi
if ! printf '%s\n' "$out" | grep -Eq 'test result: ok\. 1 passed'; then
  printf '%s\n' "$out"
  exit 1
fi
```

### rust-memory-remote

The memory-remote cohorts, each compiled as its own feature graph. `nexus-memory-conformance`'s twelve targets are `required-features = ["dev-graph-memory-remote"]`, so they are skipped by the `rust-tests` core row.

```bash
cargo test -p nexus42 --features memory-remote --test creator_memory_remote
cargo test -p nexus-memory-conformance --features dev-graph-memory-remote
cargo test -p nexus-core --features memory-remote --lib
```

### rust-core-feature-cohorts

Library-only checks, no dev-target unification and no `--all-targets`: `cargo test` would unify dev-dependencies and could hide an uncompilable library cohort.

```bash
cargo check -p nexus-core --lib --no-default-features --locked
cargo check -p nexus-core --lib --no-default-features --features execution --locked
cargo check -p nexus-core --lib --no-default-features --features connect-client --locked
cargo check -p nexus-core --lib --no-default-features --features connect-client,embedded-mcp --locked
cargo check -p nexus-connect --no-default-features --locked
cargo test -p nexus-connect --features connect-client,embedded-mcp --test retained_peer_contracts
cargo test -p nexus-core --features connect-client,embedded-mcp --test peer_control
```

### rust-core-domain-owners

The migrated domain owners, no optional features, non-actor owners at two test threads:

```bash
cargo test -p nexus-core \
  --test world_services --test world_kb_contract --test world_pack_services \
  --test work_services --test home_services --test preset_services \
  --test reading_knowledge_services --test context_services \
  --test content_services --test timeline_services --test memory_services \
  --test memory_review_port \
  --test local_memory_provider --test memory_receipts --test memory_reconcile \
  --test memory_profile_admission --test memory_provider_config \
  --test memory_provider_binding --test readonly_config_open \
  --test legacy_content_migration \
  --test creator_capture \
  --test compose_ops --test strategy_candidate_store \
  -- --test-threads=2
```

### rust-core-host-execution

Each target names the feature set its crate-level `#![cfg]` needs. A matching-nothing `--exact` filter exits `0`, so the three exact checks each capture their single invocation and exit on either a nonzero Cargo status or a missing `test result: ok. 1 passed` line.

```bash
cargo test -p nexus-core --features provider-host,compute \
  --test retained_execution_contracts --test execution_lifecycle \
  --test handle_ops --test approve_route \
  -- --test-threads=2
cargo test -p nexus-core --features execution --test simulation_services
if ! out=$(cargo test -p nexus-core --features execution --test work_artifact_production_shape \
  simulated_scaffold_records_without_touching_work_tree -- --exact 2>&1); then
  printf '%s\n' "$out"
  exit 1
fi
if ! printf '%s\n' "$out" | grep -Eq 'test result: ok\. 1 passed'; then
  printf '%s\n' "$out"
  exit 1
fi
if ! out=$(cargo test -p nexus-core --features execution --test work_artifact_production_shape \
  a_failed_simulated_scaffold_leaves_the_work_tree_alone -- --exact 2>&1); then
  printf '%s\n' "$out"
  exit 1
fi
if ! printf '%s\n' "$out" | grep -Eq 'test result: ok\. 1 passed'; then
  printf '%s\n' "$out"
  exit 1
fi
if ! out=$(cargo test -p nexus-core --features execution --lib \
  owner::capabilities::tests::simulated_fs_write_records_and_preserves_an_existing_chapter -- --exact 2>&1); then
  printf '%s\n' "$out"
  exit 1
fi
if ! printf '%s\n' "$out" | grep -Eq 'test result: ok\. 1 passed'; then
  printf '%s\n' "$out"
  exit 1
fi
```

### rust-core-host-state

```bash
cargo test -p nexus-core --features provider-host,compute \
  --test workspace_commit --test capability_compute --test host_actor_lifecycle \
  -- --test-threads=2
cargo test -p nexus-core --features provider-host,compute \
  --test actor_services \
  -- --test-threads=4
```

## Code style

- **Rust:** `cargo +nightly-2026-06-26 fmt --all`; `SQLX_OFFLINE=true cargo clippy --all --all-targets -- -D warnings`. Fix all clippy warnings. Do not add `#[allow(...)]` without a brief justification comment.
- **TypeScript:** Strict mode in package tsconfigs. Run `pnpm run typecheck` when you touch TS; run scoped app tests when you change `apps/web` or `apps/design-studio`.

## Testing expectations

- **Rust:** unit and integration tests for non-trivial behavior; `cargo test -p <crate>` while iterating, `cargo test --all` before PR.
- **TypeScript:** Vitest in `apps/web`, `apps/design-studio`, and `@42ch/nexus-ui`; `pnpm run test` or scoped `pnpm run test:web` / `pnpm run test:design-studio`.
- Prefer extending existing test patterns over adding trivial assertions.

## Branching and PRs

- Branch from `main`.
- Use clear branch names, for example `feature/<short-name>` or `fix/<short-name>`.
- Keep PRs focused: one feature or fix per PR when practical.
- Update contributor or user docs when workflows or behavior change.
- Ensure CI is green before requesting review.

### Documentation-only changes

`.github/workflows/ci.yml` has no `paths`/`paths-ignore` workflow keys: the `changes` job runs `dorny/paths-filter` with `predicate-quantifier: some-with-excludes`, and every other job is gated on its own `needs.changes.outputs.*` flag — with one transitive exception: `verify-codegen` also `needs: validate-schemas`, so a change that selects `codegen` without `typescript` (for example one confined to `crates/nexus-contracts/src/generated/**`) skips it through needs propagation. The `typescript`, `rust`, `codegen` and `module-dx` filters each end with `!**/*.md`, so a Markdown-only change that matches no filter's positive pattern (for example an edit confined to `docs/CONTRIBUTING.md`) runs only the `changes` job. The exceptions are non-exhaustive: `docs/specs/**` selects `docs-specs`; the root `DESIGN.md`/`DESIGN.dark.md` files and the Markdown-permitting `tooling/design-tokens/**` and `.github/actions/**` globs select `design-tokens`, and `.github/actions/**` also selects `scripts-hermetic`. `workflow_dispatch` runs every job here. Other workflows may use their own workflow-level `paths` (for example `rft-native-proof.yml`). Note in the PR description if reviewers should run the checks locally.

## Security and dependencies

- Prefer minimal, well-maintained dependencies.
- Do not commit secrets or machine-specific credentials.
- **Report vulnerabilities privately** — never open a public issue for a suspected vulnerability; see [`SECURITY.md`](../.github/SECURITY.md) for supported versions and the confidential reporting channel.

## Where to put documentation

- **Stable, clone-ready docs** (install, architecture, codegen, contributing): `docs/` and root `README.md` (**Development** section for maintainer commands; **Quick Start** is the clone-from-source first workflow, since no end-user install flow is published yet).
- **Plan-specific design notes and review artifacts**: `.agents/knowledge/` — see [`AGENTS.md`](../AGENTS.md).

## Questions

Open an issue for bugs or feature discussion, or ask in the project’s preferred chat channel if one is listed in the repository README.
