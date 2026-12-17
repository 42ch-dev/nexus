# AGENTS.md — `.agents/` (harness layer)

Project identity, tech stack, build/test policy: root [`AGENTS.md`](../AGENTS.md). Runtime lifecycle: upstream `mstar-*` skills — do not copy them here.

## Source priority

1. Current user instruction
2. Root [`AGENTS.md`](../AGENTS.md)
3. This file
4. Upstream `mstar-*` skills

## Path symbols

Resolve live values with `mstar-harness harness paths`; `.mstarc` declares only the corpus keys that differ from the defaults. The harness root is fixed at `.mstar/` (no `harness_dir` key).

| Symbol | Default | Tracked |
| --- | --- | --- |
| `{HARNESS_DIR}` | `.mstar/` | no |
| `{PLAN_DIR}` | `.mstar/plans/` | no |
| `{SDD_DIR}` | `.mstar/sdd/<plan-id>/` | no |
| `{ITERATION_DIR}` | `.mstar/iterations/` | no |
| `{WORKFLOW_DIR}` | `.mstar/workflows/` | no |
| `{REVIEW_DIR}` | `.mstar/reviews/` | no |
| `{NOTES_DIR}` | `.mstar/notes/` | no |
| `{KNOWLEDGE_DIR}` | `.agents/knowledge/` | yes |
| `{ADR_DIR}` | `.agents/adr/` | yes |
| `{SPECS_DIR}` | `docs/specs/` (declared in `.mstarc`) | yes |

## Invariants

- **Process stays local. Results are shared.** `.mstar/` is gitignored as a whole: `store.db`, `plans/`, `iterations/`, `sdd/`, `reviews/`, `workflows/`, `notes/`, `archived/`, and `backups/` never leave the control checkout. Do not `git add -f` process paths unless the user overrides. Do not name, quote, or link process paths from tracked docs.
- **Results live outside `.mstar/`.** Tracked results are `.agents/AGENTS.md` (this file), `.agents/knowledge/`, `.agents/adr/`, `docs/specs/`, and `.mstarc`.
  - [`.agents/knowledge/`](knowledge/AGENTS.md) — distilled reusable engineering experience and methodology; not current-state.
  - [`.agents/adr/`](adr/README.md) — one decision among real alternatives, with its rationale and consequences.
  - [`docs/specs/`](../docs/specs/README.md) — current-state specification corpus: layers, boundaries, contracts, data flow, current paths and commands.
- **Authority lanes.** Execution state lives in `{HARNESS_DIR}/store.db` (active-only; legacy `status.json` and workflow snapshots are never read or imported). Issues, milestones, and the optional Linear mirror binding live in the repository-scoped collaboration store (`~/.mstar/repos/<host>/<owner>/<repo>/collaboration.db`; no project layer, project rows, or `_default` scope). Git documents (knowledge, specs, ADRs, changelog) are authoritative for their content. `planboard.md` is a disposable pointer; `{NOTES_DIR}` holds local dated notes (`YYYY-MM-DD/<slug>.md`), create-only, with no DB, schema, or gate.
- **Documents are discovered from Git.** Document identity, path, kind, and lifecycle come from the path and frontmatter (`listDocuments` / `getDocument`); there is no catalog in `store.db`. README tables are prose navigation, not registries.
- **`docs/`** is human contributor and integrator documentation. Wire/schema **code** SSOT is repo-root `schemas/`.
- Do not put plan progress, residual prose, or QC narratives in root `AGENTS.md`.
- Waiving a test/QC finding as “pre-existing” requires reproducing it against current `origin/<target_branch>` HEAD.

## Layout

| Path | Tracked | Holds |
| --- | --- | --- |
| `.mstarc` (repo root) | yes | Harness corpus declarations (`specs_dir=docs/specs`; the rest use defaults) |
| `.agents/AGENTS.md` | yes | This file — the only tracked harness rules file |
| `.agents/knowledge/` | yes | Distilled engineering knowledge |
| `.agents/adr/` | yes | Architecture decision records |
| `.agents/skills/` | yes | Agent skills (`<slug>/SKILL.md`) |
| `docs/specs/` | yes | Current-state specification corpus |
| `.mstar/plans/` | no | Main plans and durable gate summaries |
| `.mstar/iterations/` | no | Iteration packages (compass, guides, prototypes) |
| `.mstar/sdd/` | no | SDD scratch and review bundles |
| `.mstar/reviews/` | no | Review run directories and evidence |
| `.mstar/workflows/` | no | Workflow notes and reports |
| `.mstar/notes/` | no | Local dated notes (`{NOTES_DIR}`) |
| `.mstar/store.db` | no | Execution authority (plans, workflows, sessions) |
| `~/.mstar/repos/<host>/<owner>/<repo>/collaboration.db` | no | Repository-scoped issue, milestone and Linear-binding authority |

## Anti-patterns

- Treating ignored process files as clone-shared SSOT or team handoff
- Dumping unfinished specs into `knowledge/` or decisions into `docs/specs/`
- Duplicating wire contracts under `docs/specs/` that belong in `schemas/`
- Pointing tracked docs at ignored local files
- Keeping tracked rules under `.mstar/` (`.mstar/AGENTS.md` is retired; this file is the harness SSOT)
- Reintroducing file-era residual registers or project-scoped paths under `.mstar/projects/`
