# Nexus AGENTS.md

This file provides decision rules, invariants, and indexes for agents working in the **nexus** open-source monorepo.
Domain-specific rules live in subdirectory AGENTS.md files listed below.

## Repository Identity

This is the **public open-source monorepo** containing the `nexus42` CLI and the headless `nexus-runtime` Connect host (both Rust), JSON Schema wire contracts (truth source for TypeScript/Rust codegen), and published package `@42ch/nexus-contracts` (npm). Rust `nexus-contracts` crate is monorepo-internal only.

- `STRATEGY.md` — project vision, guiding principles, technology direction
- `CONCEPTS.md` — core domain vocabulary for Nexus OSS

**Not in this repo:** `nexus-platform` (private TypeScript monorepo for web/API/services) — do not reference its tech stack here.

**Harness coordination:** Harness-layer rules are [`.agents/AGENTS.md`](.agents/AGENTS.md). Shared results are [`.agents/knowledge/`](.agents/knowledge), [`.agents/adr/`](.agents/adr), and [`docs/specs/`](docs/specs). Directory declarations live in the tracked [`.mstarc`](.mstarc). Delivery state is local process (gitignored) — not clone SSOT. Runtime: upstream **[Morning Star (mstar-harness)](https://github.com/btspoony/mstar-harness)** `mstar-*` skills.

## Morning Star harness (layering)

This repo is a **consumer** of Morning Star, not the harness maintenance repo.

| Layer | File | Holds |
|-------|------|-------|
| Project | Root `AGENTS.md` (this file) | Repo identity, tech stack, build/test policy, git hygiene, crate index |
| Harness | [`.agents/AGENTS.md`](.agents/AGENTS.md) | Process vs results; `.agents/knowledge/` / `.agents/adr/` / `docs/specs/` / `docs/` / `schemas/` boundaries |
| Runtime | `mstar-*` skills | State machine, phase gates, dispatch, QC/QA, SDD, iteration |

**Do not** duplicate `mstar-*` runtime rules here. **Do not** put plan progress, residual detail, or QC conclusions in this file — share durable outcomes via `.agents/knowledge/`, `.agents/adr/`, and `docs/specs/`.

## Tech Stack & Protocol Decisions

- **CLI/runtime:** Rust-first (aligns with ACP official SDK availability)
- **Protocol:** ACP-first, skills-second — CLI is an ACP client, not an ACP agent/server
- **Wire format:** JSON Schema as truth source — generates both TypeScript and Rust types

## Key Naming (Frozen)

- Product: **Nexus**
- CLI executable: **nexus42**
- Headless runtime: **`nexus-runtime`** (Connect-only binary of the same crate as the CLI). There is no integrated `nexus42 daemon` group or `nexus-daemon-runtime` composition — no `nexus42d`, no `nexus42 service` alias, no CLI service launcher
- npm scope: **@42ch**
- Contracts package: **@42ch/nexus-contracts**

## Subdirectory Index

See linked AGENTS.md files for per-directory decision rules and invariants:

| Directory | Scope | AGENTS.md |
|-----------|-------|-----------|
| `schemas/` | JSON Schema wire contracts | [`schemas/AGENTS.md`](schemas/AGENTS.md) |
| `tooling/` | Codegen pipeline & CI | [`tooling/AGENTS.md`](tooling/AGENTS.md) |
| `tooling/design-tokens/` | Shared `@nexus/design-tokens` Tailwind preset + tokens.css | [`tooling/design-tokens/AGENTS.md`](tooling/design-tokens/AGENTS.md) |
| `apps/nexus42/` | CLI executable (polyglot product-surfaces dir) | [`apps/nexus42/AGENTS.md`](apps/nexus42/AGENTS.md) |
| `apps/nexus-service/` | Standalone Node HTTP service over `@42ch/nexus-native` | [`apps/nexus-service/AGENTS.md`](apps/nexus-service/AGENTS.md) |
| `apps/web/` | Web SPA — Control Room + canvas (React; served by the Electron/TS host) | [`apps/web/AGENTS.md`](apps/web/AGENTS.md) |
| `apps/desktop-electron/` | Electron desktop host (unsigned macOS arm64 + x64) wrapping `apps/web` | [`apps/desktop-electron/AGENTS.md`](apps/desktop-electron/AGENTS.md) |
| `crates/nexus-acp-host/` | ACP client adapter | [`crates/nexus-acp-host/AGENTS.md`](crates/nexus-acp-host/AGENTS.md) |
| `crates/nexus-agent-host/` | Agent host adapter | [`crates/nexus-agent-host/AGENTS.md`](crates/nexus-agent-host/AGENTS.md) |
| `crates/nexus-connect/` | Peer Connect protocol — WS transport, accept loop, sessions, MCP bridge, peer tool registry | [`crates/nexus-connect/AGENTS.md`](crates/nexus-connect/AGENTS.md) |
| `crates/nexus-contracts/` | Generated Rust wire types | [`crates/nexus-contracts/AGENTS.md`](crates/nexus-contracts/AGENTS.md) |
| `crates/nexus-core/` | Transport-neutral World KB service + stored Actor/holder admission authority | [`crates/nexus-core/AGENTS.md`](crates/nexus-core/AGENTS.md) |
| `crates/nexus-core-node/` | Thin Node-API cdylib composing core + provider ports; audited FFI boundary | [`crates/nexus-core-node/AGENTS.md`](crates/nexus-core-node/AGENTS.md) |
| `crates/nexus-embedding/` | Embedding readiness contract (RN-OGA-3) — provider trait seam, identity tuple, fail-closed derived-index protocol; no OSS execution | [`crates/nexus-embedding/AGENTS.md`](crates/nexus-embedding/AGENTS.md) |
| `crates/nexus-execution/` | Port-driven durable run engine — run driver/coordinator, scheduler ownership, run-event rings, workspace session/commit primitives | [`crates/nexus-execution/AGENTS.md`](crates/nexus-execution/AGENTS.md) |
| `crates/nexus-home-layout/` | `~/.nexus42/` path layout | [`crates/nexus-home-layout/AGENTS.md`](crates/nexus-home-layout/AGENTS.md) |
| `crates/nexus-local-db/` | Local database layer | [`crates/nexus-local-db/AGENTS.md`](crates/nexus-local-db/AGENTS.md) |
| `crates/nexus-orchestration/` | Orchestration engine | [`crates/nexus-orchestration/AGENTS.md`](crates/nexus-orchestration/AGENTS.md) |
| `crates/nexus-preset/` | Pure preset authoring/source-file domain shared by core + orchestration | [`crates/nexus-preset/AGENTS.md`](crates/nexus-preset/AGENTS.md) |
| `crates/nexus-provider-conformance/` | Provider-neutral normalized `HostEvent` stream conformance; CI/test-only | [`crates/nexus-provider-conformance/AGENTS.md`](crates/nexus-provider-conformance/AGENTS.md) |
| `crates/nexus-provider-ports/` | Port-only `ProviderPort` / `ProviderResult` contracts; no provider implementation | [`crates/nexus-provider-ports/AGENTS.md`](crates/nexus-provider-ports/AGENTS.md) |
| `crates/nexus-storage-guard/` | Audited SQLite FFI for connection-local writer-protocol functions | [`crates/nexus-storage-guard/AGENTS.md`](crates/nexus-storage-guard/AGENTS.md) |
| `crates/nexus-spoke-adapter/` | SPOKE boundary — extensions.nexus accessors + spoke-operations delegation | [`crates/nexus-spoke-adapter/AGENTS.md`](crates/nexus-spoke-adapter/AGENTS.md) |
| `crates/nexus-cloud-sync/` | Cloud sync transport | [`crates/nexus-cloud-sync/AGENTS.md`](crates/nexus-cloud-sync/AGENTS.md) |
| `crates/nexus-creator/` | Creator aggregate + local identity | [`crates/nexus-creator/AGENTS.md`](crates/nexus-creator/AGENTS.md) |
| `crates/nexus-creator-memory/` | Memory pipeline, SOUL I/O | [`crates/nexus-creator-memory/AGENTS.md`](crates/nexus-creator-memory/AGENTS.md) |
| `crates/nexus-knowledge/` | Knowledge entries (World KB + User) + reference sources | [`crates/nexus-knowledge/AGENTS.md`](crates/nexus-knowledge/AGENTS.md) |
| `crates/nexus-narrative/` | Worlds, forks, timelines, manuscripts | [`crates/nexus-narrative/AGENTS.md`](crates/nexus-narrative/AGENTS.md) |
| `crates/nexus-moment-context-assembly/` | Per-moment context assembly | [`crates/nexus-moment-context-assembly/AGENTS.md`](crates/nexus-moment-context-assembly/AGENTS.md) |
| `.mstar/` | Harness process directory (gitignored) | — (rules: [`.agents/AGENTS.md`](.agents/AGENTS.md)) |
| `.agents/` | Harness-layer rules + code-agent skills + tracked knowledge and ADR results | [`.agents/AGENTS.md`](.agents/AGENTS.md) |
| `docs/specs/` | Current-state specification corpus | [`docs/specs/README.md`](docs/specs/README.md) |

**`apps/` is the polyglot product-surfaces directory.** Any product surface — regardless of language (Rust CLI, Electron desktop host, web SPA, etc.) — lives under `apps/`. Reusable Rust libraries live under `crates/`. See [`apps/AGENTS.md`](apps/AGENTS.md) for the durable placement rule.

**Directory split:** `{HARNESS_DIR}` = `.mstar/` (process, gitignored; harness-layer rules in [`.agents/AGENTS.md`](.agents/AGENTS.md)). Tracked results resolve through [`.mstarc`](.mstarc): `{KNOWLEDGE_DIR}` = `.agents/knowledge/`, `{ADR_DIR}` = `.agents/adr/`, `{SPECS_DIR}` = `docs/specs/`.

**New crate policy:** when adding a new package or crate to the monorepo, create an `AGENTS.md` in that directory — even if minimal — documenting its purpose, key rules, and dependencies.

## UI Component Policy (Design System and Prototype first)

UI work in this repo follows a **design-system and prototype-first** routing rule. The two review surfaces are the design contract — [`DESIGN.md`](DESIGN.md) / [`DESIGN.dark.md`](DESIGN.dark.md) compiled by `tooling/design-tokens` — and the prototype handoff for interaction journeys and states. Reusable presentational primitives live in `packages/nexus-ui`. Agents must **not** land a new visual system or a token system directly in `apps/web` and call it done — Timeline visuals must not end up with tokens in `@nexus/design-tokens` and implementations in `apps/web` without review against the design contract and an `@42ch/nexus-ui` representation. Visuals are reviewed before App wiring; componentize so promotion stays cheap.

### Decision rule

| If the UI work… | Land it in… | Then |
|-----------------|-------------|------|
| Has any visual surface to review (new node, surface, layer, state, or token in use) | **Design contract** (`DESIGN.md` + `tooling/design-tokens` for tokens and primitive styling) and **prototype handoff** for journeys and states, light + dark, all variants | Visual acceptance against the contract and prototype, before App wiring |
| Is reusable across `apps/web` (or future external consumers) **and** pure presentational (no daemon / routing / product state) | **`packages/nexus-ui`** | Promote **after** visual acceptance; record in plan/spec promotion list |
| Is coupled to daemon / product state / app routing | **`apps/web/src/components/**`** | Review against the design contract or prototype handoff when visual review is needed |

### Workflow

1. **Design contract first; prototype for interaction** — for any new UI surface, visual variant, or token-consuming component, settle tokens and primitive styling in the design contract, and hand off journeys and states through the prototype flow that already exists for iterations (both themes, all variants visible). No App wiring claim before that review.
2. **Componentize by default** — extract reusable presentational pieces into `@42ch/nexus-ui` rather than leaving them inline. "App-only for now" drifts; promotion is cheap, refactor-out is not. When in doubt, extract.
3. **No token system in the app** — tokens belong in the repo-root `DESIGN.md` / `DESIGN.dark.md` pair and are regenerated through `tooling/design-tokens`; never land a token system directly in `apps/web`. The design-tokens check remains the gate.
4. **Promotion requires a plan entry** — every primitive promotion into `@42ch/nexus-ui` is recorded in the active plan/spec's promotion list (see [`packages/nexus-ui/AGENTS.md`](packages/nexus-ui/AGENTS.md)). Do not silently promote.
5. **App integration last** — once the visual decision is accepted against the contract and prototype, wire real data/behavior in `apps/web` via a thin re-export wrapper (promoted primitive) or an app-local presentational extract (kept app-local).

### Anti-patterns

- Landing a new visual system (Timeline, Layer switcher, Story beats, Canvas surfaces, World/Work/Global Timeline, etc.) directly in `apps/web` with no review against the design contract or prototype handoff.
- Landing a token system directly in `apps/web` instead of `DESIGN.md` / `DESIGN.dark.md` via `tooling/design-tokens`.
- Promoting a primitive to `@42ch/nexus-ui` without a plan/spec entry, or before visual acceptance.
- Treating "App needs it now" as a reason to skip visual review — contract and prototype review are cheap; visual rework against wired App data is not.

### Authority

- Design contract + tokens: [`DESIGN.md`](DESIGN.md), [`DESIGN.dark.md`](DESIGN.dark.md), [`tooling/design-tokens/AGENTS.md`](tooling/design-tokens/AGENTS.md)
- Promotion rules + package boundary: [`packages/nexus-ui/AGENTS.md`](packages/nexus-ui/AGENTS.md)
- Promotion mechanics + classification labels (`promoted primitive` / `web-only wrapper` / `studio-local fixture` — now rendered by tests and the prototype handoff / `future web product component`): [`.agents/knowledge/architecture-patterns/ui-component-promotion-workflow.md`](.agents/knowledge/architecture-patterns/ui-component-promotion-workflow.md). Surface routing is this policy above; the knowledge entry keeps the placement rules and promotion mechanics.

## Release Policy (decoupled from development)

Releases are a **standalone process, fully decoupled from development**:

- **Never inside a development flow.** No release action — version-bump PR, tag, release-producer runs, GitHub Release publish — may execute inside an iteration, plan, task, PR lifecycle, or any phase / post-phase step of a development workflow.
- **Independent trigger.** A release runs only after the development work it ships is fully merged to the target branch, and starts as its own authorized process (a release-pipeline run per [`docs/release.md`](docs/release.md)), never as a development-phase activity.
- **Iteration Done never depends on a release.** A delivery iteration's acceptance criteria must not include executing a release; at most it delivers release *readiness* (pipeline fixes, runbooks, verification gates).
- **Verification lives in the release process.** Release-time gates (e.g. the packaged `verify-launch` probe) run within the release process itself, not inside an iteration.

## Development Policy

**Formatting:** `cargo fmt` must use a **pinned nightly** toolchain so local matches CI exactly (rustfmt formatting rules drift across nightly versions). The pin is defined once as `FMT_NIGHTLY` in `.github/workflows/ci.yml`. Read it and use it: `FMT_NIGHTLY=$(sed -n 's/^ *FMT_NIGHTLY: "\(.*\)"/\1/p' .github/workflows/ci.yml)` then `rustup toolchain install "$FMT_NIGHTLY" --component rustfmt` and `cargo +"$FMT_NIGHTLY" fmt --all` (and `--check` to verify). Stable `cargo fmt` ignores `.rustfmt.toml`'s `ignore` field and will **incorrectly reformat** generated code under `crates/nexus-contracts/src/generated/`. When bumping the pin, update only `FMT_NIGHTLY` in CI.

**Clippy:** Workspace-level config in root `Cargo.toml` enables `pedantic` + `nursery` as `warn`, inherited by all crates. CI runs `cargo clippy --all --all-targets -- -D warnings`. CI also lints the opted-in crates with Windows-gated code that the host target never compiles: `cargo clippy -p nexus-config-metadata -p nexus-preset --target x86_64-pc-windows-msvc --no-deps --all-targets --features nexus-preset/windows-cross-lint -- -D warnings` (install `x86_64-pc-windows-msvc`). The opt-in set is exactly those two crates; `windows-cross-lint` is nexus-preset's opt-in feature that enables `blake3/pure`, keeping the dependency build pure Rust so no MSVC assembler or archiver is needed, and `--no-deps` keeps third-party crates out of the lint set. `nexus-core` is excluded because its default graph needs an MSVC C toolchain; its Windows surface is compiled and tested by the native `windows-latest` platform leg. Other `cfg(windows)` code is outside this gate's scope; the command is not a workspace-wide Windows lint. When fixing clippy errors, auto-fix first (`cargo clippy --fix --allow-dirty --allow-staged`), then handle residual manually. **Do not suppress** with `#[allow(...)]` without a brief justification comment. **Do not change runtime behavior** when fixing lint errors.

**TypeScript / Oxlint:** Workspace TypeScript packages pin one exact `typescript` version across their `package.json` files (root `package.json` is the reference). Lint SSOT is root **Oxlint** (`.oxlintrc.json`, type-aware via `oxlint-tsgolint`) — run `pnpm lint` locally; CI `typescript-checks` runs it alongside `pnpm run typecheck`. **`pnpm run lint` must exit 0 with zero warnings** (warning-clean is enforced in CI). No ESLint in this repo.

**Pre-push hook:** `pnpm install` runs the prepare script, which sets `core.hooksPath` to `.githooks` inside a git work tree (non-git environments skip it, e.g. container builds). The hook reads Git's push refspec and checks the committed range of each pushed branch — new branches fall back to `@{upstream}` / `origin/main`; deletions and tags are skipped. It lints existing changed TS, TSX, JS, JSX, MJS, CJS, MTS, and CTS files, and typechecks the workspace packages owning additions, modifications, deletions, both sides of cross-package moves, and package configs (`tsconfig*`/`package.json`) — root dependency files (lockfile, root `package.json`) typecheck the whole workspace. Each package's workspace dependency graph is built first so `tsc` resolves their `dist` declarations; CI remains the full-workspace backstop.

**Rust `target/` disk hygiene:** `target/debug` is gitignored but grows without bound on macOS/Linux when the workspace is rebuilt often. Stale `.o` files under `target/debug/deps` and old `target/debug/incremental/*` hashes (e.g. after `pnpm run codegen`, crate renames, or repeated `cargo * --all`) are the usual cause — not a single bug. CI uses ephemeral runners + `rust-cache`; **local developers and agents must not mirror CI’s `--all` cadence during iteration.**

**Preferred layout — repo [`.envrc`](.envrc) + [direnv](https://direnv.net/):** this is the supported way to relocate and scope the Rust build cache. The `.envrc` auto-detects context: only the **main checkout** owns the canonical `~/.cache/nexus-target` (no suffix); **every worktree** — feature (`.worktrees/v1190-*`) and integration (`.worktrees/iteration-*`) alike — gets its **own isolated** `~/.cache/nexus-target-<dirname>`, cleaned after its own merge. No two checkouts share a target dir: cargo's fingerprint records the target dir and the package, never which checkout wrote the bytes, so a shared dir serves one checkout's fresh-looking `rmeta` to another's build.

```bash
# After clone or `git worktree add` (once per checkout root):
direnv allow
# Preflight: fail loudly if this shell's CARGO_TARGET_DIR is not this checkout's:
tooling/check-target-dir.sh
# Confirm cargo sees the correct scoped dir:
#
#   main checkout:                  ~/.cache/nexus-target
#   worktree <name> (feature or integration): ~/.cache/nexus-target-<name>
cargo metadata --no-deps --format-version 1 | jq -r .target_directory
```

Without direnv, export the same variable for the shell session. **Do not** set `build.target-dir` in root `Cargo.toml` (not a valid package/workspace key), project `.cargo/config.toml` (cannot expand `$HOME` / XDG; absolute paths are not portable for this OSS repo), or user-level `~/.cargo/config.toml` (pollutes every Rust project on the machine). Env (`CARGO_TARGET_DIR`) already overrides config when both are set — keep the single SSOT in [`.envrc`](.envrc).

Workspace `Cargo.toml` keeps the `dev` profile lean: `debug = 1` (line-limited) for workspace crates, `debug = false` for non-member dependencies, and `split-debuginfo = "unpacked"`. That reduces **per-artifact** size; it does **not** remove orphan hashes — still use scoped builds + sweep/clean below.

| Phase | Command scope |
|-------|----------------|
| **Daily iteration** (default) | `cargo check -p <crate>`, `cargo test -p <crate>`, `cargo clippy -p <crate> -- -D warnings` for the crate you are editing |
| **Pre-commit / gate** | `SQLX_OFFLINE=true cargo clippy --all --all-targets -- -D warnings`, `SQLX_OFFLINE=true cargo test --all` (matches CI) |
| **After codegen or large contract/workspace graph changes** | Prefer `cargo clean` once, then rebuild scoped or `--all` as needed — avoids piling orphan artifacts (including legacy `nexus42d` names) |

**Cleanup (repo root; with direnv this is `$CARGO_TARGET_DIR` → `~/.cache/nexus-target`):**

- **Reclaim disk immediately:** `cargo clean` (next full build is slow; expected). If it errors on `target/debug/incremental` (“Directory not empty”), remove the heavy subtrees then retry: `rm -rf "$CARGO_TARGET_DIR"/debug/{deps,incremental}` && `cargo clean` (fallback: `target/debug/...` only if direnv/`CARGO_TARGET_DIR` is unset).
- **Periodic maintenance (recommended every ~5 iterations or monthly):** `cargo install cargo-sweep` once, then from the repo root (direnv on so `CARGO_TARGET_DIR` is set):

```bash
# Drop artifacts built by toolchains no longer installed via rustup
cargo sweep --installed
# Drop artifacts unused for 30+ days (incremental + old dep hashes)
cargo sweep --time 30
```

  Optional dry-run: append `-d`. Do **not** use `cargo sweep -i N` for age-based cleanup — `-i` is `--installed` (boolean); age uses `--time` / `-t`.
**Merge gate — feature-branch target cleanup (HARD):** before merging a feature branch into the integration branch, that feature's scoped `CARGO_TARGET_DIR` **must be removed** — a feature target never outlives its own merge. With the scoped `.envrc` layout the removal is precise, by exact name, and never a wildcard: `rm -rf ~/.cache/nexus-target-*` would delete a peer's target while that peer is still building. This is not optional housekeeping — parallel worktree target dirs compound silently and can degrade the host. The rule is **immediate per-slice reclamation, not a cap on concurrent development**. Concretely:

```bash
# Before merging: remove THIS feature's scoped build cache (exact name only)
rm -rf ~/.cache/nexus-target-<dirname>
```

Then reclaim the worktree itself — non-forcibly, after the reviewed merge and the ownership release. See **Worktrees** below and [`docs/CONTRIBUTING.md`](docs/CONTRIBUTING.md) → **Worktree lifecycle and reclamation** for the full ordering and the two measured non-forced refusal routes.

Integration verification (`cargo check --workspace`) runs from the integration worktree with its own `~/.cache/nexus-target-iteration-<id>` — it does not depend on, and never shares, any feature's cache.

**Quick stats:** `du -sh ~/.cache/nexus-target-*` shows every feature's cache size at a glance.


- **Anti-patterns:** Building without `CARGO_TARGET_DIR` / direnv (fills a per-checkout `target/` inside the worktree); exporting the canonical `~/.cache/nexus-target` by hand in a worktree, or letting any two checkouts share one target dir (serves another checkout's `rmeta` to this build — `tooling/check-target-dir.sh` refuses it); running `cargo test --all` / `cargo clippy --all` on every small edit; skipping cleanup for months while agents run full-workspace builds; treating `target/` bloat as safe to commit (it is always gitignored — clean locally instead); merging a feature branch without cleaning its scoped target dir first; storing feature target dirs inside the worktree itself (they belong in `~/.cache/nexus-target-<name>` for centralized cleanup and statistics).

### Git & repository hygiene

**Clone & fetch (developers):**

```bash
git clone --filter=blob:none --recurse-submodules <url>
cd nexus
git submodule update --init --recursive   # after pull if skill dirs are empty
```

- **`--filter=blob:none`:** faster first clone (blobs fetched on checkout as needed).
- **`--recurse-submodules`:** required for developers — [`.agents/skills/`](.agents/skills) (ACP skill root) must be present. Two submodules (~272 KB total) are not a clone bottleneck.
- Optional user `~/.gitconfig`: `[clone] filter = blob:none`, `[fetch] prune = true`, `[maintenance] auto = true`. Do **not** set `recurseSubmodules = false` globally.

**Submodule policy:**

| Context | Submodule | Notes |
|---------|-----------|-------|
| Developer clone | **Full** init | `--recurse-submodules` at clone; `git submodule update --init --recursive` after a pull only when the skill dirs are empty |
| New worktree | **Full** init | **Required** after every `git worktree add`: run the checked-in initializer (see **Worktrees** below). The raw `git submodule update --init --recursive` is not an alternative step — it is only what the initializer runs internally for submodules that are still missing |
| CI default jobs | **Off** | `actions/checkout` without `submodules: true` (Rust/TS builds do not read skills) |
| CI job needing skills | **On demand** | Add `submodules: true` only when the job touches `.agents/skills/` |

Running the raw command in place of the initializer is not equivalent: the initializer also validates already-initialized metadata, refuses a copied or out-of-subtree gitdir and an unmerged index state, and reports a deliberately different submodule HEAD instead of resetting it.

**Worktrees:**

- Path: `.worktrees/<name>/` only (`.worktrees/` is gitignored). Feature tracks use feature names; the **integration worktree** is `.worktrees/iteration-<id>/` (currently `.worktrees/iteration-v1.197/` on `iteration/v1.197`). Integration is a merge and final-verification location, **not** a development slot: no feature is developed there, and it does not build in parallel with feature writers.
- Share the main repo object store — worktrees do not re-download packs; slowness is checkout (~4k files), not network.
- After **every** `git worktree add`, initialize that checkout's submodules with the checked-in initializer — never by copying `.git` metadata:

  ```bash
  node scripts/init-worktree-submodules.mjs --worktree "$PWD/.worktrees/<name>"
  ```

  It runs native `git submodule update --init --recursive` for the submodules that are missing and validates the ones that already exist, so a repeated call keeps each submodule's own gitdir, index, config and HEAD (an intentional pin difference is reported, never reset) and shares nothing with main. Every initialized path is validated first, and the command writes exactly one JSON object to stdout. Exit `0` means the checkout is valid and its submodules were validated or initialized; exit `2` is an invalid invocation; exit `1` is a Git, safety or operational failure whose reason is on stderr, and whose `refusal` object says what the failure left behind: `init.refuse.preflight` left the checkout exactly as it was — either this run attempted no mutation at all (`initialized_paths: null`) or it ran the native update and completed no submodule (`initialized_paths: []`); `init.refuse.partial` means at least one submodule is initialized when the failure happened, and `initialized_paths` lists those paths (≥ 1, re-observed read-only) — the note distinguishes a set this run created from one that was already initialized before it. Initialization is not transactional and nothing is rolled back, so a re-run validates the initialized subset and finishes the rest; `initialized_paths` is also `null` when the checkout could not be re-read (an unknown state, never an empty one). Keep full recursive submodules; never disable recursion globally.
- **Size concurrency by resources, not by a fixed count.** Recompute each iteration:

  `K = min(ready independent tasks, floor(disk budget / per-track target estimate), max(1, cores / 2))`

  and round the available tracks down; zero ready tasks means zero development tracks. Measured 2026-09-25 example: 10 cores, 32 GiB RAM, a ~120 GiB budget and 20 GiB per track gave **K=2** with two ready plans and K=4 once four independent tasks were ready — the number follows ready work and its dependencies and is **not** a standing worktree limit.
- **Watermark gate before another track opens:** root free ≥ **90 GiB** and total feature targets ≤ **120 GiB**. If either fails, reclaim and re-measure before scheduling — a full disk is answered by reclamation, never by refusing concurrency.
- Activate each feature's `.envrc`/direnv and confirm the isolated cache before building:

  | Checkout | `CARGO_TARGET_DIR` |
  |----------|--------------------|
  | main checkout | `${XDG_CACHE_HOME:-$HOME/.cache}/nexus-target` — canonical, and **never** a worktree's removal target |
  | worktree `<name>` (feature or integration) | `${XDG_CACHE_HOME:-$HOME/.cache}/nexus-target-<dirname>` — that checkout's own, never another's |

- **Reclaim inside your own slice.** Remove only the owned feature target before merging (with its temporary build products, in the same task/track slice); after the reviewed merge and the lawful release, remove that owned worktree non-forcibly and prune safely. Do not park a finished track for a later task. Six concurrent targets once consumed 98 GiB — that mandates immediate reclamation, not suppressed concurrency.
- **Exit gates.** Each completed slice proves its own worktree/target/temp footprint is absent with raw command output; failed reclamation fails that exit gate. At final development convergence, when no peer feature remains, `git worktree list` shows only main + integration; after authorized integration cleanup, only main.
- **Sweeper checkpoints (PM).** At every reschedule the PM runs `node scripts/worktree-sweep.mjs` against the current iteration's active-plan inventory. A dry-run proposal is evidence, never authorization to delete. Exact argv, checks and guard semantics → [`docs/CONTRIBUTING.md`](docs/CONTRIBUTING.md) → **Worktree lifecycle and reclamation**.
- **Guards are not obstacles.** Active, dirty and unmerged refusals exist to protect other people's work — resolve the fact behind them, never force past them. `git worktree remove --force` is not an accepted cleanup route, a wildcard `rm -rf` is never a cleanup route, and `git submodule deinit` is not a cleanup step (it unregisters the submodule in the shared superproject config). For the two measured non-forced refusals, use the documented exact-path route in the lifecycle checklist.
- Optional sparse-checkout when editing a subtree only: `git sparse-checkout init --cone` then `git sparse-checkout set apps/web …`.

**Commit discipline (controls object growth):**

| Rule | Practice |
|------|----------|
| Iteration / hotfix landing | GitHub PR → `target_branch` only (never local `git merge` onto the protected branch). **Merge method by PR commit count** (commits on the PR head vs base): **≤30 → merge commit** (`gh pr merge --merge`); **>30 → squash** (`gh pr merge --squash`). Rationale: harness process noise stays local, so most PRs stay small enough for a merge commit; squash only when the history is too long to keep. |
| Harness **results** | Commit `.mstarc`, `.agents/AGENTS.md`, `.agents/knowledge/`, `.agents/adr/`, and `docs/specs/` when shared; do **not** commit ignored process under `.mstar/` |
| Codegen | Schema changes and generated output in the **same commit** (see [`docs/CONTRIBUTING.md`](docs/CONTRIBUTING.md)) |
| Never commit | `target/`, `.worktrees/`, `node_modules/`, `.mstar` process paths above (gitignored — agents must self-check) |

Harness process paths are **local** (see [`.agents/AGENTS.md`](.agents/AGENTS.md)).

**Periodic maintenance (monthly or every ~5 iterations):**

```bash
git count-objects -vH
git maintenance run --task=gc --task=incremental-repack
cargo sweep --installed   # requires cargo-sweep; drop uninstalled-toolchain artifacts
cargo sweep --time 30     # drop artifacts unused for 30+ days
```

If `.git` exceeds ~100 MiB or clone slows again: consider `git filter-repo` or an orphan history squash (solo maintainer only; see team before force-push on a shared default branch).

**Anti-patterns:** committing ignored `.mstar/` process paths; per-worktree `target/` without cleanup; developer clone with `--no-recurse-submodules` and no follow-up `submodule update`; `cargo build --all` inside every worktree during daily iteration.

**Merge discipline:** All PRs to the protected branch (`target_branch`, usually `main`) land via **GitHub PR** only; never local `git merge` onto the protected branch. Merge method by **PR commit count** (head vs base): **≤30 → merge commit**; **>30 → squash**. Branch naming → upstream `mstar-iteration` / `mstar-branch-worktree`.

**Merge authorization gate (HARD — binds every agent, including autonomous harness workflows):**

1. **Green CI is a precondition, never a bet.** A PR does not land while any required check is queued, in progress, or failed. Local scoped tests, L2 reviews, QC/QA approvals, and workflow gate verdicts do not substitute for the CI matrix — the agent waits for every required run to finish and re-verifies all checks green immediately before merging.
2. **Merging is human-confirmed.** Agents (including PM/coordinator seats driving autonomous-execute, hotfix, delivery tails, or any "PM-verified merge" workflow semantics) stop at **merge-ready**: post the PR link plus full check status and wait for an explicit human instruction in the conversation. Approval of a plan, a fix request, or a harness workflow's autonomous-execute semantics authorizes the *work* — never the landing of a PR to the protected branch. No agent runs `gh pr merge` (or any equivalent) on its own authority.
3. **Post-merge is still watched.** After a human-confirmed merge, the agent tracks the target branch's post-merge runs to completion; a red run is fixed forward or reverted, and any follow-up landing again passes gates 1–2.

## Versioning Policy

- Schema contracts use `schema_version` field aligned with bundle envelope
- CLI / runtime SemVer must reflect breaking wire changes
- `@42ch/nexus-contracts` major bump → coordinated update across CLI + platform API + npm package
- npm and Rust workspace versions may differ; `schema_version` is the cross-language lock

## Pre-release Development (Version < 1.0)

Breaking changes are expected and allowed — API shapes, CLI flags, on-disk paths, config file layout, and behavior may change without a deprecation period. Local persistence may be wiped rather than migrated. After first release, follow SemVer.

## Constraints & Pitfalls

- **Do not treat the Electron-owned TS service as an ACP Agent/Server** — it is the local HTTP host for browser/desktop and hosts the provider adapters; Nexus' own surfaces are ACP clients (the retired `nexus42 daemon` group is not an ACP server either)
- **Do not sync full manuscript text by default** — only structured deltas/bundles
- **World history is immutable** — changes go through Fork, not in-place mutation
- **Wire contracts must match schemas** — no drift between `schemas/` and generated types
- **Single truth source for DTOs** — avoid parallel handwritten types in Rust or TypeScript

## TypeScript Contract Package (cross-repo)

`nexus-platform` (private repo) consumes `@42ch/nexus-contracts` via npm semver lock. **No handwritten second DTO source** in platform — all wire types come from this repo's schemas.
