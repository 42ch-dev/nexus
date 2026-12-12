# Strategy composition — pattern packages, compose ops, approval and apply

## Scope

The wire contract for pattern packages, the four compose operations, what an approval freezes, and how
an approval becomes the running identity. The simulator contract is separate:
[strategy-simulation.md](strategy-simulation.md). The IR → Task mapping an applied identity executes
through is [orchestration-engine.md §8.2.1](orchestration-engine.md).

## Current state

### 1. Pattern packages

A pattern is a directory under the local registry (`~/.nexus42/patterns/<id>/` by default) holding
`pattern.toml` and `workflow.ir.json`. The manifest declares `id` (`[a-z][a-z0-9._-]*`, equal to the
directory name), SemVer `version`, an inclusive `ir_compat` range, a human `description`, `effect_class`,
`slots`, and `requires_capabilities`. Unknown fields are rejected. The same grammar is the
workflow-IR document id (`WorkflowDocumentId`), so a preset id needs no separate IR-id migration.

**The pin is the canonical content hash of the IR fragment, never the manifest and never the version
string.** Two packages may declare `1.0.0` with different bytes; the version is a label, the hash is the
identity. A declared `effect_class` that disagrees with the validator's rollup of the fragment makes the
package unavailable rather than silently preferred — neither value wins.

`GET /v1/daemon/patterns` lists packages with cursor pagination bounded to 1–200, ordered by UTF-8 byte
order, each entry carrying `available` and, when false, a `reason`. A malformed package never removes its
peers from the listing: the reader isolates per-package failures, and a directory name that is not UTF-8
carries an escaped identity so two such entries stay distinct. **Availability means readable and
manifest-valid, not structurally valid** — structural validation is composition's job, and a per-fragment
validate would emit spurious nest violations for fragments meant to be nested.

#### 1.1 The reader boundary

The registry root is canonicalized once before enumeration, and each package directory is canonicalized
before any of its members is read. Discovery is separate from refusal: an entry that is not a directory,
a dangling package symlink included, is skipped and produces no row, so a package whose link target is
missing disappears from the listing. A discovered directory that resolves outside the canonical root, or
fails to canonicalize, is listed unavailable with a fixed reason that carries no filesystem path, and its
peers still list. That row is built before the manifest is read, so its declared fields are null or empty
— `id`, `version`, `description`, `effect_class` and `content_hash` are null, `slots` and
`requires_capabilities` are empty — and only `package_dir`, `available: false` and the fixed `reason`
carry values; the summary schema's field descriptions state the same rule. A non-UTF-8 directory name is
reported unavailable before containment is checked, so its row carries the same null or empty
declarations. A package-directory symlink whose target resolves inside the root passes containment.

**Canonical package-directory containment** is what is enforced: the package directory's canonical target
is the root itself or a directory under it, and that check precedes any member read. It is not sealed
traversal — replacing a directory component between canonicalize and open can still redirect the read,
but that writer already holds write access to registry content — and it says nothing about member
targets, which the Unix member rules below refuse.

On Unix every member is opened read-only with no-follow, non-blocking and close-on-exec before any type
or size check, and the checks then read the opened descriptor rather than the path. A member that is a
final-component symlink, a FIFO or another non-regular file is one unavailable package — the symlink is
refused instead of followed, the FIFO is refused without waiting for a writer, and a socket open failure
is reported as a non-regular file. A member larger than `MAX_MEMBER_BYTES` (1 MiB) is unavailable, and
the read is capped at one byte over that limit so a file that grows after the metadata check is still
refused. This refuses a member symlink even when its target
is an in-root regular file: on Unix a member must itself be a regular file.

Two layouts that used to load stop loading. A package directory symlinked to a location outside the
canonical root becomes unavailable; materialize the package under the root. A member that is a symlink
becomes unavailable on Unix, including one whose target is in-root; replace the link with a regular file
or an in-package copy. In-root package-directory symlinks keep working when the target manifest's `id`
matches the link entry's name; a mismatch is reported as `IdMismatch`.

Non-Unix platforms open with the portable `File::open` and check the same descriptor afterwards. They
have neither guarantee above: a member symlink is followed to its target — which may be outside the
canonical root, since only the package directory is containment-checked — and a blocking member such as a
FIFO can stall the listing instead of being refused. **Canonical package-directory containment**, the
type check and the read bound hold on every platform; only final-component no-follow and FIFO non-stall
are Unix-only.

### 2. The candidate

A strategy's draft lives in one `strategy_candidates` row: `strategy_id` is the primary key, `document_json`
holds the complete `WorkflowDocument` with `state: candidate` and `id == strategy_id`, and `revision` is the
**single compare-and-swap authority** — the embedded `document.revision` mirrors the row in the same
transaction. A strategy with no row projects the preset import at revision `0` and persists nothing.

`GET /v1/daemon/strategies/{id}/candidate` returns the row when present, the revision-`0` projection
otherwise. It never creates a row.

### 3. Compose operations

`POST /v1/daemon/strategies/{id}/compose` carries `{base_revision, op, payload}` with `op` one of `nest`,
`unnest`, `replace_subtree`, `bind_slot`.

- **`nest`** inserts a collapsed `pattern_slot` carrying the resolved `{id, version, content_hash}` pin.
  An optional `attach_to` writes the edge from that target to the slot; a target naming no node is refused
  `unknown_attach_target` and a target equal to the slot is refused `self_attach`, both before any write.
  A slot with no inbound edge is unreachable to the static walk and therefore unnamed by any trajectory.
- **`unnest`** flattens a slot's children into the parent level; it refuses `nest_unflattenable` rather than
  dropping a body's `roles`/`assets`/`signals` or the removed slot's own `depends_on`/`on_timeout`.
  Slot bindings are dropped and reported as `slot_binding_dropped`.
- **`replace_subtree`** re-pins a region in place and is the only operation allowed to establish a new pin.
- **`bind_slot`** validates the value's kind against the pinned manifest's slot declaration.

Depth and cycle rules come from `nexus-workflow-ir` (`MAX_NEST_DEPTH = 3`), and resolved pattern fragments
participate in that walk — a compose-local depth constant or cycle algorithm is a defect. Every child-bearing
binding remaining in `WorkflowDocument::nests` counts one level regardless of its `expansion` value or
whether its child body is resolvable; a binding with no usable child label contributes no depth edge.
Malformed bindings on supplied workflow documents are rejected separately by `validate_nests`.
`unnest_slot` materializes a pattern body and removes that binding from the count. See the
[nest-depth ADR](../../../.agents/adr/implemented/architecture/2026-12-07-workflow-ir-nest-depth-counts-every-binding.md).
Effects join by worst case over `pure < read < write_candidate < external`, so nesting can never lower a
parent's class or hide `write_candidate`/`external`.

**Recorded pins are verified before use.** An operation resolves the pins it consumes and refuses when a
package's scanned hash differs from the recorded one (`pin_changed`) or the package is gone
(`pin_unavailable`); remaining stale pins surface as diagnostics rather than blocking unrelated operations,
so two stale regions cannot refuse each other's repair.

A stale `base_revision` returns 409 `strategy_candidate_conflict` with `{strategy_id, base_revision,
current_revision, conflicting_path, recovery_hint}` **before any write**. The client reloads the canonical
candidate and lets the user reapply; it never retries automatically.

### 4. What approval freezes

`POST /v1/daemon/strategies/{id}/approve` writes one immutable snapshot: the document, its canonical
content hash, the candidate revision, the exact simulation trajectory it was approved against, every
resolved pin `{id, version, content_hash}`, the approver and the timestamp.

Refusals: `simulation_missing`, `simulation_stale` (recorded trajectory hash ≠ current document),
`simulation_mismatch`, `pin_changed`, `pin_unavailable`, and 409 `strategy_already_approved` for the same
content (enforced by `UNIQUE(strategy_id, content_hash)`). The revision check and the insert are one
statement, so a compose landing in the window cannot leave a snapshot attributing the wrong revision.

Approve freezes identity; it does not apply, bind a schedule or execute. **Approve never renders as an
enabled no-op**: every surface that offers it shows what the current document hash's simulation level, the
stubbed judges, the effect summary and the pins are, or it renders disabled with a reason.

### 5. Apply — the running identity

`POST /v1/daemon/strategies/{id}/apply` carries `{content_hash}` and installs that approved snapshot as the
identity production intake reads. The body names the approval by content hash only; the id is derived from
the rows, never supplied.

**Every refusal happens before a row exists**, and each is a safety property rather than an input check:
`approval_not_found` (no approval carries that hash), `approval_strategy_mismatch` (the hash belongs to
another strategy, so no row could pair it with this one), `approval_hash_changed` (the frozen document no
longer hashes to the identity the approval recorded — installing it would install a changed hash),
`strategy_not_user_preset` (the intake only consults an apply for a user bundle, so an apply on any other
source records a row nothing reads), `document_unbuildable` (the approved document cannot become an outer
graph, so applying it would install an identity intake refuses to build — the payload carries the builder's
own reason), `strategy_has_no_schedule` (nothing would run) and `already_applied` (the named approval is
already current). `already_applied` and `approval_hash_changed` return 409; the rest are refusals on the
same envelope. Buildability is checked before both the schedule guard and the already-current guard, so two
orderings follow: a strategy that is both unscheduled and unbuildable reports `document_unbuildable` (the fix
is a re-approval, not a schedule), and a repeat apply of an approval that is already current but whose
document no longer builds reports `document_unbuildable` rather than 409 `already_applied` (the identity is
not usable, so idempotent success would be a lie; this is the one status change a client treating 409 as
success sees).

**The table is append-only and carries no current pointer.** The current apply of a strategy is the row with
no successor; a superseded approval is a legal rollback, expressed as a new apply naming it. There is no
separate rollback code path and nothing ever updates or deletes an apply row. The already-current guard, the
supersede link and the insert are **one statement** — it reads the current row through its own subqueries in
the same statement that writes, so two concurrent applies cannot both believe they are first and no writer
supersedes a row it did not see.

`GET /v1/daemon/strategies/{id}/applied` answers the Canvas' and the intake's question from those rows: the
current apply and the highest-`candidate_revision` approval, each null when absent. One total order backs it
(`candidate_revision` DESC, `approved_at` DESC, `approval_id` DESC).

`GET /v1/daemon/strategies/{id}/approvals` lists every approval newest-first. **This read is what makes
rollback reachable**: the status read reports only the newest approval, so without it a client cannot name a
superseded one. Its order is the status read's, so the first item is exactly `newest_approval`. Applying a
listed row appends an apply and leaves the list untouched.

#### 5.1 What intake does with an applied identity

**Anchors.** Every code reference below names the file and the item that decides the claim — function,
match arm, struct field or table row — and that name is authoritative; a `:line` only locates the item in
the current tree, so formatting may move it while the claim stays with the name.

**One rule, four admission entries.** Schedule admission (`WorkflowRunCoordinator::admit_schedule_inner`,
`crates/nexus-execution/src/workflow.rs`), `WorkflowRunCoordinator::start_session`
(`workflow.rs`) and both preset trait entries — `start_session_with_preset` and
`start_session_with_preset_for_creator`, which share `start_preset_entry`
(`crates/nexus-orchestration/src/engine.rs`) — ask the same question before they build: which document does
this strategy run? All four resolve it through `resolve_applied_document`
(`crates/nexus-core/src/owner/applied_documents.rs` — the only place that function exists), the one
route through `is_user_preset`, `current_apply` and `verified_apply_document`
(`crates/nexus-core/src/apply.rs`). The two coordinator entries reach it through the
`AppliedAdmissionPort` their owner installs; the two trait entries reach it through the installed
`AppliedDocumentSource` (`start_preset_entry` in `engine.rs`). One `CreatorAppliedDocuments` answers
both ports, and the daemon installs it in `crates/nexus-core/src/owner/lifecycle.rs`.

**The rule.** When the answer is a document, the entry builds the graph from that document with
`IrTemplateSource::OwnSource` and freezes the `AppliedRunIdentity` the answer carries on the run descriptor
it writes; when the answer is `None`, a user bundle is refused before graph construction
(`yaml_intake_disabled` — the switch below) while a non-user bundle builds its YAML descriptor with
`build_wired_outer_graph` and freezes no identity. For a run admitted with a resolved document, no entry
admits YAML and recovers into IR: the graph the run executes and the identity its descriptor freezes come
from the same resolution. The `(None, current)` arm below is left to a descriptor that records no intake
mode at all, a row predating the field: a newly admitted user run either resolves a document or is refused,
so no new run can be put on a document it never ran. Both admission
entries resolve before the binding gate, so the roles validated are the roles the applied graph consumes —
`export_preset(&document)` when an apply exists, the loaded manifest otherwise (`export_preset` and
`validate_agent_bindings` in both `start_session` and `admit_schedule_inner`).

| Entry | Resolves through | Applied graph | Descriptor write |
| --- | --- | --- | --- |
| schedule admission (`admit_schedule_inner`) | `AppliedAdmissionPort::admit` (`workflow.rs:3056`), answered by `resolve_applied_document` in `crates/nexus-core/src/owner/applied_documents.rs` | `build_wired_outer_graph_from_ir(.., OwnSource)` (`workflow.rs:3095`) | `admit_schedule_run_with_input` sets `descriptor.applied` (`crates/nexus-orchestration/src/engine.rs:4655`) |
| `start_session` | `AppliedAdmissionPort::admit` (`workflow.rs:1661`), answered by `resolve_applied_document` in `crates/nexus-core/src/owner/applied_documents.rs` | `build_wired_outer_graph_from_ir(.., OwnSource)` (`workflow.rs:1711`) | `start_preset_run_with_input` sets `descriptor.applied` (`crates/nexus-orchestration/src/engine.rs:4555`) |
| `start_session_with_preset` | `start_preset_entry` reads `AppliedDocumentSource::applied_document` (`crates/nexus-orchestration/src/engine.rs:4476`) | `start_preset_entry` builds with `build_wired_outer_graph_from_ir(.., OwnSource)` (`crates/nexus-orchestration/src/engine.rs:4503`) | `start_preset_run` sets `descriptor.applied` (`crates/nexus-orchestration/src/engine.rs:4370`) |
| `start_session_with_preset_for_creator` | the same `start_preset_entry` call | the same `start_preset_entry` build | the same `start_preset_run` write |

**Precedence.** The document a run is built from follows from the loader's classification and that apply
read, in exactly three cases:

| Strategy the loader resolved | Document the run is built from |
| --- | --- |
| a user bundle with a current apply | the applied `WorkflowDocument`, through the [§8.2.1 mapping](orchestration-engine.md#821-ir--task-mapping) — the apply is the only source |
| an embedded or `_system.` preset | the YAML descriptor — the apply branch is never entered and the intake key is never consulted |
| a user bundle with no current apply | refused before graph construction — `yaml_intake_disabled`, never a YAML fallback |

The apply branch is entered only for a user bundle: `is_user_preset` requires the source identity the
loader recorded to be a directory bundle and refuses every `_system.` id, so an embedded or system preset
never names a strategy and is never looked up. The discriminator is that loader classification, never a
preset lookup — the embedded-first lookup would hand an applied user bundle the embedded preset's graph
when the ids collide. A user bundle whose apply rows have no successor-less row is refused: `current_apply`
returning `None` is an answer, and for a user bundle that answer is the intake refusal — see the
intake-mode switch below.

**Recovery** re-enters through the same route instead of a second reader (`AppliedDocumentSource` →
`is_user_preset` → `current_apply` → `verified_apply_document`), and a strategy with no apply recovers its
descriptor graph exactly as before — for legacy rows. A row that records an intake mode follows the
recorded mode instead (see below).

**The intake switch.** `[strategy_intake] mode = "ir-only"` in the home `config.toml` is the only arm;
`strategy_intake_mode` (`crates/nexus-home-layout/src/strategy_intake.rs`) reads it per new admission. A
missing file, table or key — and an engine with no configured home, which has no key to read — defaults to
`ir-only`. An unreadable document, an unknown mode value, or the removed `yaml-only` arm is a refusal:
`RunControlError::InvalidIntakeConfig` at the two coordinator entries, which `map_run_control_error`
(`crates/nexus-core/src/owner/handle_ops.rs`) renders as the coded `intake_config_invalid`, and at the two
preset trait entries an `EngineError::GraphFlow(GraphError::StorageError)` whose message begins with that
code. The `yaml-only` value refuses with the replacement named (`ir-only`) and is never mapped silently
onto it: an operator still carrying the key is mid-incident, and a silent switch of the document their
bundles run is the worst outcome. **The code does not cross the trait boundary** —
`start_preset_entry` wraps the reason in a storage error, so there is no
`intake_config_invalid` code for a caller mapping `EngineError` structurally; only the text names it, and
nexus-core's `RunControlError::Admission` arm reports it as an internal refusal. The coordinator entries
above are where the code is a contract. Embedded and `_system.` presets never consult the key: the
classification is `is_user_strategy_bundle` (`strategy_intake.rs`), the same decision `is_user_preset`
(`crates/nexus-core/src/apply.rs`) delegates to, so both sides of the gate agree.

- **New admissions** (`intake_mode_for_admission` in `crates/nexus-core/src/owner/applied_documents.rs`
  gates `admit_schedule_inner` and `start_session`; the same gate inlined in `start_preset_entry` in
  `crates/nexus-orchestration/src/engine.rs` covers both preset trait entries): a current apply runs
  through `resolve_applied_document` and a user bundle with none refuses with
  `RunControlError::YamlIntakeDisabled` at the coordinator entries; the inlined copy in `start_preset_entry`
  refuses with the same reason wrapped in `EngineError::GraphFlow(GraphError::StorageError)`, whose message
  begins `yaml_intake_disabled` — the text, not a code. Either way the refusal lands before graph
  construction — never a YAML fallback.
- **The descriptor is the observability record.** `RunDescriptorV1.intake_mode`
  (`crates/nexus-session-storage/src/run_state.rs`) freezes `Some(IrOnly)` on new user-preset runs and is
  omitted — byte for byte — on embedded/system and legacy rows. Child descriptors inherit the root's
  value; the auto-chain and raw-construction sites record none. A row persisted under the removed
  `yaml-only` arm no longer decodes: its recovery is a decode refusal, never a silent re-run under another
  arm.
- **Recovery follows the recorded mode, not the current config** (the `descriptor.intake_mode` check in
  `reconstruct_runner`, `engine.rs`): `Some(IrOnly)` resolves and checks the recorded identity as the
  `Some(recorded)` rows always have, and a `Some(IrOnly)` row without a recorded identity refuses
  (`yaml_intake_disabled`, non-replayable) instead of rebuilding from YAML; `None` retains the legacy
  `(None, current)` arm below. The current config affects new admissions only.
- **Lifetime.** The `yaml-only` kill-switch that re-enabled YAML intake for one minor release after
  default-off was removed at v1.244.0. Bundle discovery and import/export have no removal
  boundary: the switch changes which document executes, never whether a bundle exists or can be imported or
  exported.

**The legacy `(None, current)` arm.** `reconstruct_runner`
(`crates/nexus-orchestration/src/engine.rs:3845`) first selects the apply read by the recorded mode — the
`descriptor.intake_mode` check (`crates/nexus-orchestration/src/engine.rs:3997`) — and then matches the
descriptor's recorded identity against that resolution **before** it builds: the
`(descriptor.applied.as_ref(), applied)` match (`crates/nexus-orchestration/src/engine.rs:4035`).

| `descriptor.applied` | Resolved current apply | Graph rebuilt from |
| --- | --- | --- |
| `None` | any | the resolved applied document when there is one, else the YAML bundle — the `(None, current)` arm |
| `Some(recorded)` | identity equal | the applied document — the `current.identity == *recorded` guard |
| `Some(recorded)` | a different apply, or none | typed refusal `reconstruction_unavailable` — the `(Some(recorded), current)` fallback |

The first row is the pre-freeze arm: a descriptor that records neither an identity nor a mode rebuilds from
whatever the strategy's current apply is, exactly as it did before either field existed. That is what lets a
no-apply legacy run reconstruct, and it is also the last way a restart can switch a run onto a document it
never ran, so its reachability is bounded rather than assumed:

- **A run admitted with a current apply cannot reach it.** All four entries freeze the identity they
  resolved, so the descriptor is `Some(recorded)` and recovery compares: the same apply rebuilds the same
  document, any other apply or no current apply refuses. The trait entries resolve through the installed
  `AppliedDocumentSource`; an engine without one resolves no apply, so under `ir-only` a user bundle refuses
  and an embedded preset freezes no identity — the row-1 case below.
- **A run admitted while its strategy had no current apply records no identity by definition**, and an
  apply installed before that run restarts reinterprets its persisted position through row 1. The freeze
  closes the runs admitted under an apply; it cannot close the absence of one.
- **A descriptor written outside those four entries records no identity either.** Those constructions are
  the sites below, and the verdict on each is what bounds this arm.

Both sides re-run the same recomputation before building: an apply whose `document_json` no longer hashes
to its recorded `content_hash` is `applied_document_changed`, and one that cannot be read is
`applied_document_unverifiable`. Bytes edited after apply are therefore a typed refusal, not a
reinterpreted run.

**The applied-mode reclassification.** Every site the change named, plus `build_descriptor`, is decided by the
named item; the `:line` locates that item in the current tree.

| Site | Verdict |
| --- | --- |
| `crates/nexus-core/src/owner/handle_ops.rs:1448` `freeze_descriptor` (`applied: None`, `:1562`) | **Inert** — this is a schedule admission *payload*, not a run descriptor: `admit_schedule_inner` re-reads only `work_id`, `input`, `agent_bindings` and `source` from it (`workflow.rs:3000`) and resolves the apply itself (`workflow.rs:3056`) |
| `crates/nexus-execution/src/workflow.rs:2577` `prepare_legacy_row` (`applied: None`, `:2678`) | **Inert** — the same payload write, read back by the same four fields |
| `crates/nexus-orchestration/src/auto_chain.rs:1383` `enqueue_descriptor_json` (`applied: None`, `:1420`) | **Unreachable with a user apply** — it requires `embedded_source_identity` (`:1399`), so the source is never `Directory` and `is_user_preset` is false |
| `crates/nexus-session-storage/src/storage/sqlite.rs:437` `child_descriptor` (`applied`, `:453`) | **Already correct** — `applied: root.applied.clone()`; a child run inherits the root's identity |
| `crates/nexus-orchestration/src/engine.rs:4727` `start_session_with_creator` (`applied: None`, `:4763`) | **Callable, no known production caller** — `GraphFlowEngine::start_session` forwards here unconditionally (`:4723`) and `OrchestrationEngine::start_session_with_graph` (`:4939`) exposes that route, so a store-backed engine started this way writes `applied: None`; no in-repo production caller holds a store (the callers are `start_session` and the two `workflow_store == None` fallbacks, `:4354` and `:4565`) |
| `crates/nexus-orchestration/src/engine.rs:4887` `new_session` (`applied: None`, `:4907`) | **Callable, no known production caller** — the `GraphFlowEngine` trait implementation is public and its store arm writes `applied: None`; only `EngineProxy::new_session` refuses (`:3265`, `NoGraphLoaded`), and nothing in this tree calls the other one in production |
| `crates/nexus-orchestration/src/engine.rs:4269` `build_descriptor` (`applied: None`, `:4295`) | **Fixed** — the shared skeleton starts empty, and all three callers overwrite it with the identity they resolved before persisting: `start_preset_run` (`:4314`), `start_preset_run_with_input` (`:4512`), `admit_schedule_run_with_input` (`:4626`) |

**Known limits on the applied path.** Each bounds what an applied run can do; none of them turns the
applied document back into a hint.

- **Every applied prompt runs under the `default` role.** The prompt capability sends `agent_ref: None`, so
  a prompt role declared only in the applied document passes admission and never drives a prompt.
- **`required_prompt_roles` scans `llm_judge` exits and inner-graph `acp_prompt` nodes only.** A document
  that prompts through a capability enter action contributes no required role, so a run can be admitted
  without the `default` binding and fail at the prompt instead of at admission.
- **A run whose descriptor records no applied identity still resolves against the current apply.** Rows
  persisted before the descriptor carried one, runs whose descriptor is built outside the four admission
  entries, and runs admitted while the strategy had no current apply hold no identity, so an apply installed
  before such a run restarts reinterprets that run's persisted position. The freeze closes only the runs
  admitted under an apply; the out-of-admission construction sites are the reclassification table above,
  where each is inert, unreachable with a user apply, already inheriting the root identity, or a raw
  constructor with no known production caller whose store-backed entry stays callable.
- **Reconstruction validates inner descendants against the descriptor manifest** while it builds the graph
  from the applied document. The applied path admits one inner shape — a declared inner graph
  with no steps (see below) — and that shape is built and enterable: `project_inner_graphs` keeps it,
  `build_inner_graphs` inserts it, and `EnterAction::InnerGraph` spawns a child session for it. On restart
  the child's `graph_name` is checked against the descriptor manifest's `valid_inner` before the terminal
  short-circuit, so an inner graph only the applied document declares already makes the run
  non-replayable.
- **Apply validates the bytes it installs, not whether intake can build a graph from them**, so an applied
  document installs and then refuses at admission. The applied path carries no bundle root —
  serving a template would mean reading another package's bytes — so the §8.2.1 template refusal is
  unconditional there rather than conditional on a bad path: **any state whose `exit_when` is `llm_judge`
  is refused, and so is every inner step of every inner graph**, whether or not it names a template — the
  schema allows an inner graph with no steps, which is the only inner-graph shape the applied path admits.
- **A standalone `judge`, `manual_wait` or `join` node has no projected preset representation and never
  will**, so a build from such a document refuses it `ir_unprojected` permanently
  ([§8.2.1](orchestration-engine.md#821-ir--task-mapping)). The authoring form is the `outer_state`
  carrier: `exit_when.kind=llm_judge` plus its branch edges for a judgment, `exit_when.kind=manual` for a
  wait, and `merge` / `converge` / `timeout_ms` / `on_timeout` for a join. No direct projection of the
  kind spelling is planned (COMPASS D10).

### 6. Why one structural authority

The Canvas may not write structure through two authorities. With the compose flag on, a candidate document
owns the graph. The legacy YAML structural entry points — transition create, edge create/reconnect, node
patches and per-section inspector saves — are gone from the Canvas rather than guarded: there is no
flag-off route that dispatches them, and the Canvas writes no structure in either flag state. Compose is
its only structural write surface, and a per-control guard is not the mechanism: each round closed one
control and left its neighbour reachable, so the controls themselves were deleted.

The flag is `strategy_canvas_compose`, resolved per surface. Developer entrance defaults on, content-creator
default off, an explicit selection wins. Flag-off renders the applied document read-only; the authoring
entry out of that view opens Compose.

### 7. Boundaries

Compose, approve and apply ship. IR-primary authoring for the daemon surfaces and retirement of the
hand-authored YAML path do not: under the default `ir-only` intake, §5.1 refuses a user bundle with no
current apply before graph construction instead of falling back to its YAML manifest, and the bundle format
is not retired — only its hand-authored form stops being the main path.

The registry is local, operator-owned state, not a publication channel. Only the local operator/owner may
place, edit, replace or retarget a package directory, its members, its symlinks or their resolved targets,
and the product adds no writer that could do so: the authority is the filesystem write access on that
machine, not a role or capability the daemon checks. Candidate approval is the same authority — the
recorded approver is the local principal that performed it (§4), and approving a candidate at its exact
current pins is the trust decision. Registry presence is not provenance: `available` means a local
directory was readable and manifest-valid (§1), never that a package was published, signed, came from a
trusted author, or may be trusted. No publishing channel ships, and adding one needs its own policy.

The guarantees are platform-scoped (§1.1): **canonical package-directory containment**, member type and
the read bound hold everywhere, while final-component no-follow and FIFO non-stall hold only on Unix — so
on a non-Unix platform a member symlink may point outside the root. Two layouts that used to load no
longer do: an external package-directory symlink (materialize the package under the root) and a Unix
member symlink, in-root targets included (replace it with a regular file).

#### 7.1 Repository samples

Every bundle under `strategy-samples/` is IR-primary: `workflow.json` is a `WorkflowDocument` with
`state: candidate` and is the hand-edited authoring source, and `preset.yaml` is that document's export,
not a file an author edits. Authoring is direct JSON editing — no candidate row, compose op, approve or
apply is involved, and Canvas is not required for repository sample authoring. CI closes the pair: it
imports each committed `preset.yaml`, re-exports the sample's `workflow.json` through
`nexus_preset::export_preset` (`crates/nexus-preset/src/workflow_ir.rs`), and fails at the divergent YAML
path when the committed manifest is not that export. `assets[]` is the one member the export does not
project, so it stays hand-maintained: one entry per carrier-named template, each `content_hash` a BLAKE3
digest over the template's bytes.

Two surfaces stay YAML-primary and this page's boundary holds for them: `examples/first-workflow` and the
embedded presets keep `preset.yaml` as their source, and they are the live evidence that a hand-authored
YAML bundle still imports and exports. Nothing in the sample switch touches the intake precedence of
§5.1, the Canvas's single structural authority of §6, or the pattern registry policy above. The authoring note
(`## Deprecation — hand-authored YAML as the main path` in `docs/strategy-authoring.md`) deprecates
hand-authored YAML as the main authoring path only: it changes neither YAML-primary case above,
keeps `preset.yaml` supported, and names `nexus42 preset import <dir>` as the conversion route.

## Invariants

- **One pin authority.** Identity is the canonical content hash of the IR fragment; the manifest version
  and the manifest itself never are. Approve records hashes and apply recomputes them.
- **One compare-and-swap authority.** `strategy_candidates.revision` is the only one, and the embedded
  `document.revision` mirrors it in the same transaction.
- **One structural authority.** The Canvas writes structure only through Compose; the legacy YAML
  structural controls are deleted, so neither flag value reaches them.
- **One reader boundary.** The registry root and every package directory are canonicalized before reads,
  every member is checked on its opened descriptor, and a Unix member open never follows a
  final-component symlink. A listing's `available` is readability and manifest validity, never trust.
- **Nothing refuses after a write.** Every refusal in compose, approve and apply is decided before the
  row exists — the stale-revision check, the already-current guard and the insert are one statement each.
- **Append, never mutate.** `strategy_applies` and `strategy_approvals` are read-only after write; the
  current apply is derived as the row with no successor, so rollback is another append.
- **Approval is not a no-op surface.** Every control that offers approve shows the level, the stubbed
  judges, the effect summary and the pins for the hash being approved, or renders disabled with a reason.

## Where it lives

- Core: `crates/nexus-core/src/apply.rs` (apply, current-apply read), the strategy candidate and approval
  services beside it.
- Reader: `crates/nexus-pattern/src/lib.rs` (registry scan, package containment, member reads).
- Storage: `strategy_candidates`, `strategy_approvals`, `strategy_applies` in `crates/nexus-local-db`.
- Contracts: `schemas/daemon-api/orchestration/strategy-{apply-request,applied-status,approvals}.schema.json`.
- Service: `apps/nexus-service/src/presets.ts` (routes), `apps/nexus-service/src/errors.ts` (status mapping).
- Surface: `apps/web/src/components/canvas/strategy-canvas/`.

## Change obligations

A change to a refusal, a status code, the totals order backing the applied and approval reads, the
composition flag's audience default, or the reader's containment and member-open guarantees updates this
page in the same change. When such a change alters what a listed field can contain without altering the
wire shape, the field descriptions in `schemas/daemon-api/patterns/pattern-summary.schema.json` are
updated with this page, while its types, enums and `required` list stay unchanged; only a change to the
shape itself updates those. A second write authority, a current pointer, or an in-place update of an apply
row contradicts this page and needs its own decision record first.
