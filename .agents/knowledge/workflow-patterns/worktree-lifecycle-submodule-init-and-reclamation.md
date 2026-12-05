---
module: developer worktree lifecycle (submodule metadata, concurrency budget, reclamation)
date: 2026-09-25
last_updated: 2026-12-06
problem_type: workflow_issue
category: workflow-patterns
severity: high
plan_id: 2026-09-25-v1.197-p1-worktree-submodule-gitdir
applies_when:
  - creating or automating a linked worktree in a repository that carries submodules
  - deciding how many development tracks may run concurrently
  - reclaiming a finished track's worktree, cargo cache or temporary build footprint
  - diagnosing a cleanup probe that refuses a worktree, or a submodule that resolves in the main checkout but not in a linked one
  - reclaiming squash-merge lineage leftovers (local iteration/feature branches whose PRs were squash-merged)
tags:
  - git-worktree
  - submodule
  - resource-budget
  - reclamation
  - convergence
  - cargo-target-dir
  - mstar-worktree-cleanup
  - squash-merge
---

# Worktree lifecycle: native submodule initialization, resource-budget concurrency, guarded reclamation

## Context

Nexus runs development work in linked worktrees under `.worktrees/<name>/`, each with its own scoped `CARGO_TARGET_DIR` (see the scoped-cargo-target-dir doc). Two things quietly broke that lifecycle and are now handled by checked-in tooling:

1. A **linked worktree's submodule metadata** can be absent or wrong, so `git status` inside it aborts and every cleanup probe refuses the checkout (fail-closed, so the track sticks around forever).
2. **Nothing reclaimed a finished slice.** An iteration that finished weeks earlier still held tens of gigabytes of target caches; six concurrent targets once consumed 98 GiB of `/tmp` in a single iteration and degraded the host.

The rule that replaced them is a **resource budget plus immediate reclamation**, not a cap on worktree count. The repository now owns two scripts and a published checklist; this doc records the invariant behind them.

## Guidance

### Initialize linked-worktree submodules with native Git, never by transplanting metadata

After `git worktree add`, run the checked-in initializer:

```sh
node scripts/init-worktree-submodules.mjs --worktree <absolute-checkout>
```

It discovers administrative directories through Git itself (`rev-parse --absolute-git-dir`, `git worktree list`, `git config`), so each checkout gets **its own** submodule gitdir and index; it initializes only submodules that are still missing; and it validates already-initialized ones. The raw `git submodule update --init --recursive` is what the initializer runs internally for missing paths — it is **not** an equivalent step to run instead, because it does not validate metadata, does not refuse a copied pointer, an out-of-subtree gitdir or an unmerged index, and would reset a deliberately different submodule HEAD.

Repeated calls are validated no-ops that preserve an intentionally different HEAD, and failures fail closed with a JSON refusal on stdout. The refusal distinguishes two states: `init.refuse.preflight` (this run attempted no mutation — either it refused before touching anything with `initialized_paths: null`, or the native command completed zero submodules, which reports `initialized_paths: []`) and `init.refuse.partial` (at least one submodule was initialized by this run and is **not** rolled back — `initialized_paths` names them). Re-running validates that subset and completes the rest.

### Decide concurrency from resources and ready work, not from a worktree count

```
K = min(ready independent tasks, floor(disk budget / per-track target estimate), max(1, cores / 2))
```

Round down, and re-measure every iteration and at each rescheduling checkpoint — the number is not a standing limit. Before opening another track, require **root free ≥ 90 GiB** and **total feature targets ≤ 120 GiB**; if either fails, reclaim first and re-measure rather than refusing to open the track. On this host the measured fields (10 cores, 32 GiB RAM, 20 GiB per track, ~120 GiB budget) gave `K = 2` with two ready plans and `K = 4` once four independent tasks were ready — the binding term was ready work, never disk.

Parallelism is not only for development: pass each task's review, merge incrementally into the plan's integration branch (merges stay serial but are cheap), then let the tri-QC seats and QA run on one frozen HEAD in parallel. The integration merge is the only hard serial point; it must never be widened into "plans run one at a time".

### Reclaim inside the slice, and prove it

Whoever creates a footprint reclaims it, in the **same slice** in which its owner completes: the feature worktree, its scoped target dir, and the temporary build products it produced under `/tmp` and `~/.cache` (not only `.worktrees/` and per-track targets). Evidence has two scopes:

- **Per slice** — the slice's own worktree, target and temporary paths are gone, `git worktree list` no longer lists it, and a per-track completion check passes.
- **Convergence** — with no peer feature in flight, only the main checkout and the integration worktree remain. Asserting this while a peer is still active is wrong evidence.

The repository sweeper turns both scopes into machine checks: `scripts/worktree-sweep.mjs --repo <root> --harness <dir> --workflow <id> --inventory <json>` (dry-run by default, `--check-exit <track-id>` and `--check-convergence` read-only, explicit `--apply`). Run its dry-run at rescheduling checkpoints; a dry-run proposal is **never** authorization. Its capacity block also reports `computed_k` and the watermark verdicts, so scheduling and reclamation evidence come from one place.

### The two obstacles that a non-forced removal must survive

Both were measured on this repository and both look like failures until you know them:

1. **A submodule-carrying worktree cannot be removed by `git worktree remove`** — `fatal: working trees containing submodules cannot be moved or removed`, and the refusal survives `git submodule deinit --all` and even dropping the gitlink from that worktree's index. Worse, `deinit` rewrites the **shared** superproject config, unregistering the submodule clone-wide. The documented non-force route is: prove merged + clean + released → `rm -rf <exact worktree path>` → `git worktree prune` → re-observe.
2. **An ignored-only build footprint also reads as dirty.** A checkout whose tracked tree is clean but which holds ignored outputs (a `node_modules/` or `dist/` left by a test hook) is refused as dirty. Enumerate the exact ignored paths and sizes as evidence, then take the same exact-path non-force route. Never `--force`, never a wildcard, never a guessed path.

A third, subtler one: a file attributed `filter=lfs` in `.gitattributes` while the committed blob is the raw binary reports as modified in **every fresh checkout** (the LFS clean filter turns it into a pointer for comparison). The bytes equal the committed blob, so it is an artifact, not an edit — never `git add -A` on such a tree, and never "fix" it by committing the pointer form.

### Branch cleanup belongs to the workflow-level checkpoint

After the non-force worktree route, the engine can no longer match the pruned path, so that track's branch legitimately stays behind with a `retained` verdict. Branch deletion is the workflow-level cleanup's job (the installed engine deletes merged branches once the owning plan row is `Done`), not the sweeper's — do not widen the tool into a workflow-wide scan to "finish the job".

## v1.205 update — engine `mstar worktree cleanup` mechanics and squash-lineage leftovers (measured 2026-10-05)

The v1.197 doc above records the invariants; the v1.205 maintenance round measured the **engine guard mechanics** and the **squash-merge lineage** class that sweeper-era notes left open. Refinements, each observed on this repository:

1. **The guard's cleanliness probe counts ignored files.** `mstar worktree cleanup --workflow <id>` decides `cleanup.refuse.dirty-worktree` from `git status --porcelain --ignored=matching` — a merged feature worktree that ran checks/tests is refused as dirty purely because of ignored build output (`target/`, module caches). Unlock: first enumerate — `git -C "$WT" status --porcelain` must be empty (no untracked non-ignored files); when it is not, enumerate the exact paths and keep/relocate anything that could be work (never blanket-delete). Only confirmed disposable build output is removed: either targeted `rm -rf <exact ignored paths>` or, once the status check is empty, `git clean -fdx`. Then re-run the dry-run — the verdict flips to `cleanup.remove.merged`.
2. **Lane-1 `--apply` order completes the branch story.** After the worktree is removed, `--apply` re-probes and re-plans in the same run: the branch that was `cleanup.refuse.checked-out` before becomes `cleanup.remove.merged` and is deleted (`git branch -d`, never `-D`), while the non-terminal integration branch stays `cleanup.refuse.non-terminal`. So "branch deletion belongs to the workflow-level checkpoint" now has its concrete command: `mstar worktree cleanup --workflow <id> [--apply]` at lane-1 (same round as `Done`) and lane-2 (Phase 6 §6.4).
3. **Ownership metadata is the claim predicate.** The guard only claims a merged leftover when the plan row still records `metadata.working_branch` + `metadata.worktree_path` (persisted in the same locked update as `status: Done`). Rows that went `Done` without persisting them (v1.193-era) refuse as `cleanup.refuse.foreign-*` — recorded as the standing producer obligation (`R-V1193-CLEANUP-OWNERSHIP`), not a guard defect.
4. **Squash-lineage evidence has two classes.** `git cherry <iteration-branch> <feature-branch>` (empty output = no patch unique to the feature branch) correctly proves containment for feature/fix branches that landed via an iteration PR **squash-merge** — patch-id equivalence survives the squash. Direct-to-main squashed branches (local `iteration/v1.20x` integration branches) cannot be cherry-proven (`-` lines only); use merge-SHA ancestry of the target (`git merge-base --is-ancestor <mergeSHA> main`) + empty `git diff <mergeSHA> <branch>` instead. Manual `-D` past the guard is only for an explicit cleanup mandate with per-branch evidence rows — a failing row means keep-and-report, never deletion.
5. **Bounded force on submodule worktrees: measured success where this doc's v1.197 note prescribed the rm+prune route only.** With trees clean (probe above) and merged evidence passing, `git worktree remove --force <wt>` succeeded on **all four** submodule-carrying leftovers on first attempt (2026-10-05, current git); `--force --force`, `submodule deinit`, and manual rm+prune were not needed. The dual gate (ignored-matching clean + passing merged-evidence row) is the authorization basis; the non-force route in this doc remains the default when force is not explicitly authorized.

```sh
# lane-1 / lane-2 reclaim of a merged plan's worktree+branch (engine guard)
git -C "$WT" clean -fdx                    # only after merged + porcelain empty (untracked gate)
mstar worktree cleanup --workflow <id>     # dry-run: expect cleanup.remove.merged
mstar worktree cleanup --workflow <id> --apply
```

## v1.211 update — sweep evidence discipline for squash lineage (measured 2026-10-11)

The v1.211 cleanup sweep (v1.210 merge-commit group removed; nine squash-era branches and four v1.209 worktrees retained under per-item authorization) refined how the evidence must be produced and recorded:

1. **The two legs, spelled out (extends the v1.205 mechanics above).** For each feature/fix branch: leg (a) containment = `git cherry <owning-iteration-branch> <branch>` — containment requires **empty output**; exit 0 with non-empty output does not prove it. `git cherry main <tip>` is the wrong command for squash merges — it systematically false-reports `+`-only (reproduced: 21/21 `+` on `fix/v1.206-pr366`). Leg (b) main-side landing = pin the squash SHA per branch, then `git merge-base --is-ancestor <SHA> main` + `git diff --quiet <SHA> <owning-iteration-branch>`. The grep must yield exactly one candidate (`#366→f4523a5c2`, `#367→02ab92812` unique); v1.209's `4dd62ff74` carries no PR marker and was pinned by manual inspection — on zero/multiple matches resolve by hand, never pick the first match. The three squash-era integration branches (`iteration/v1.20x`) have no owning iteration branch: leg (a) is N/A and leg (b) alone is operative.
2. **Verdict vocabulary is conservative.** A branch failing a leg is labeled `landing-unproven` (raw outputs + manual note); `diverged` requires positive evidence of unique content — a failed leg is absence of landing proof, not proof of divergence. Nothing in that state is deletion-eligible.
3. **Merge-commit tips reclaim with `-d`; squash tips keep residual status.** v1.210's four tips were main ancestors — `git branch -d` deleted them with its own merged check as the safety net (the ancestor check, re-run read-only afterwards, is the durable proof; recorded `-d`/`-D` output is textually identical and cannot distinguish the flag). Squash-era tips that are not ancestors stay as registered candidates; deletion waits for per-item user authorization.
4. **Authorization requests are enumerated per item.** Each branch, each retained worktree, each stale origin-ref candidate, and each `/tmp` advisory item gets its own numbered row with SHA/size; the request states "this request is not itself authorization", names a guard route (non-force `-d`, exact-path removal) and records keep(reason) rows for active caches (canonical `CARGO_TARGET_DIR`, wasm module cache). The evidence doc states plainly which groups **were not** deleted.
5. **Every sweep evidence doc carries a read-only replay section** — the literal commands with expected exit statuses, separated from the historical destructive actions ("not a replay block; do not rerun"). Record `du -sk` raw per item; keep subtotals honest (allocation estimates ≠ filesystem reclaim; v1.211's combined pre-removal estimate: 68,093,044 KiB ≈ 64.94 GiB).

## Hermetic guard suites (2026-12-06)

The destructive guards are tested through disposable Git repositories, never the live checkout:

```sh
pnpm run test:scripts
# equivalent CI entry:
node --test scripts/worktree-sweep.test.mjs scripts/init-worktree-submodules.test.mjs
```

`worktree-sweep.test.mjs` gives every child an allowlisted environment and a fixture-owned `HOME`/`TMPDIR`/cache. Its default `mstar-harness` is a fixture-local contract engine: it replays declared rows and performs only delegated fixture operations, while the production sweeper still owns protection and delegation decisions. A clean, unclaimed planted worktree with a permissive engine row proves no dry-run/apply handover occurs; a temporary ownership-boundary mutation must turn that assertion red. `MSTAR_REAL_ENGINE=1` opts into a real-engine smoke with a fixture-local store, but default CI does not treat that smoke as proof of production parser compatibility (`I-000703`).

`init-worktree-submodules.test.mjs` keeps real Git plumbing but asserts behavior, JSON refusal codes, and filesystem state rather than Git version or English stderr text. Teardown may delete only fixture-owned paths after a failed non-force removal, then proves the path, gitdir, registration, and branch are gone. The unreadable-directory case skips only on root; non-root runners retain the full JSON contract.

The dedicated `scripts-hermetic` CI job runs both suites on Ubuntu/Node 22 with a 15-minute bound and no installed harness CLI. A change to the root `test:scripts` command triggers the job through the root `package.json` filter.

## Why This Matters

- **The guard is the reclamation gate, not a quota.** A finished slice leaves nothing behind, so concurrency is safe exactly when reclamation is immediate and provable; capping worktree count would have hidden the real defect (unfinished slices) while still leaking 76 GiB after two completed iterations.
- **Fail-closed ownership beats convenient deletion.** A branch claim is not evidence of path ownership; the sweeper refuses to delete unless the snapshot's retained row proves the path, and it re-reads lease/merge/producer facts immediately before every mutation. That is why the plan-QC tri-review accepted the tool only after two corroborated Criticals were fixed.
- **Evidence must come from the artefact, not from prose.** Convergence for this iteration was signed off by running the sweeper's own `--check-convergence` (exit 0, no reasons) after the engine had deleted every merged branch — not by a PM assertion.

## When to Apply

- Any plan that creates, uses or reclaims a worktree in a repository with submodules.
- Any scheduling decision about how many tracks to run, or any disk-pressure symptom during a multi-track iteration.
- Any cleanup refusal on a worktree (`dirty-worktree`, `non-terminal`, `blocked` submodules) — check the two obstacles above before reaching for `--force`.
- Before declaring an iteration or plan formally complete: run the per-slice check, then the convergence check once no peer feature is in flight.

## Examples

```sh
# initialize a fresh worktree (required immediately after git worktree add)
node scripts/init-worktree-submodules.mjs --worktree "$PWD"

# checkpoint sweep (read-only): capacity, watermarks, per-track verdicts
node scripts/worktree-sweep.mjs --repo <main-root> --harness <control-harness> \
  --workflow <iteration-id> --inventory <inventory.json>

# per-slice and convergence completion checks
node scripts/worktree-sweep.mjs … --check-exit <track-id>
node scripts/worktree-sweep.mjs … --check-convergence

# reclaim an owned slice (only after merged + clean + released)
rm -rf ~/.cache/nexus-target-<track>            # scoped cache
rm -rf "$WT" && git worktree prune              # documented non-force route
```

Policy text and the full checklist live in the root `AGENTS.md` and `docs/CONTRIBUTING.md`.
