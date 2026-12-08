# Strategy simulation — capability boundary

## Scope

What a strategy simulation reports, what it refuses to claim, and where the disclosure must appear.

## Current state

### What simulation answers

| Answers | Does not answer |
|---|---|
| Which states are reachable from the entry node | What any node would output |
| Where the graph can stop and wait (statically) | Whether a wait's signal will actually fire |
| A declared-class effect summary over explored nodes and collapsed nodes themselves (a collapsed node is not expanded, so no nested body, successor or effect beyond it is included) | What a real judge branch would decide |
| Which declared judge outcomes are entered one level deep | Which outcome a judge would actually pick |
| Whether two runs of the same document produce identical bytes | Whether the graph is useful |

### Levels

`simulation_level` is an open string. `judge_branch_reachability` is the only level produced today:

- The default/linear closure from `entry` is explored to completion and listed in `nodes_visited`.
  A node whose `exit_when` is `llm_judge` follows its single walkable `default` edge, when it has
  one, and is listed in `stubbed_judges`. The walk counts only `default` edges whose target is a
  declared node: more than one is a deterministic error, while zero is allowed so a go/nogo judge
  with no fallback still yields a trajectory. An edge of any kind whose target is an undeclared
  node is discarded by the walk — never followed, collapsed or refused — and never fabricated into
  a node. A collapsed target that is itself an `llm_judge` is
  listed in `stubbed_judges` too: the walk names it but never evaluates it, and its own outcomes
  are not entered.
- Every declared non-default judge outcome (`go`, `nogo`, `conditional`, or a `linear` edge carrying
  a routing `label`) whose target is a declared node *outside the explored closure* is entered
  exactly one level and listed in `collapsed_nodes`; a target the closure also reaches stays
  explored. A bare `linear` edge from an `llm_judge` to a declared node is neither a declared
  outcome nor a fallback,
  so the walk refuses the document deterministically instead of following or collapsing it: either
  choice would report a closure the document never declared. The refusal names the judged node and
  the unlabeled target and asks for a `default` fallback or a routing `label` outcome. A collapsed
  node is **not expanded**: its successors are neither walked nor named. `collapsed_nodes` and
  `nodes_visited` are therefore disjoint. Traversal is a set walk, so cycles and joins terminate
  without revisiting a node.
- No provider is called. A trajectory carries no cost, no latency and no output.
- Waits are derived from the explored and collapsed sets: a `manual_wait` node, or a state whose
  `exit_when` is `manual`, yields `reason: manual` with the node id. So a wait on an alternate-only
  node is predicted, but a wait reachable only *through* a collapsed node is not — an under-report
  by construction. Within both sets the list over-reports instead: a wait the run would never reach
  is still named.
- A document-global signal is not bounded by the walk at all: `signals[].action: pause` yields a
  `reason: signal` wait for the document, whichever nodes the walk visits.

Consumers MUST treat an unknown `simulation_level` as a newer, unsupported level rather than assuming
a known one, and MUST NOT read a node's absence from `nodes_visited` as "unreached": a collapsed
node is absent there by design.

### Contract boundary

The trajectory wire contract is v2-only: `schema_version` is the const `2`, `collapsed_nodes` is
required, and no generated deserializer accepts a v1 payload. The daemon refuses one on approve.
Approvals written after this change store the v2 shape; the approval row is append-only, so rows
written before it may retain an older shape, and no stored-row reader currently deserializes a
trajectory, so that retained history is not a v2 guarantee.

The web disclosure and overlay still render a payload without `collapsed_nodes` defensively, because
out-of-contract runtime data can reach the browser. That is display tolerance, not a compatibility
promise, and it never invents the missing fact: the disclosure says collapse coverage is unavailable,
and the overlay marks no node unreached, so "zero collapsed" is never inferred from absence.

### Disclosure

Any surface offering an approve decision from a simulation MUST show, for the document hash being
approved: the level in words, the stubbed-judge count with ids, the explored-closure size and the
alternate-only collapsed count with ids (unique node ids, not branch edges), the declared effect
summary, the static label on predicted waits, and a statement that a passed simulation does not
preview output. A bare "simulated" badge is a defect, and so is rendering the explored and collapsed
states identically.

These elements are what the shipped surface renders
(`apps/web/src/components/canvas/strategy-canvas/approve-disclosure.tsx`), and the bound note on the
wait list states that collapsed nodes are entered one level and nothing beyond them is walked.

### Upgrade path

Deeper levels are not promised: expanding a collapsed branch, a budgeted model-call mode, and
signal-conditioned waits. None of them is implied by this document.

## Invariants

- **Nothing executes.** The walk builds no graph and resolves no capability. `write_candidate` and
  `external` reach no port. A simulator that ever needs to dispatch must do it through a registry that
  is fresh per call; a shared registry would make the isolation claim untestable (see
  `.agents/knowledge/architecture-patterns/isolation-tests-need-observable-difference.md`).
- **The effect summary is a declared-class estimate, not a forecast or an upper bound.**
  `effect_summary` is the maximum declared `effect_class` over the nodes in the explored closure and
  in the collapsed set, under the total order `pure < read < write_candidate < external`, taken from
  the generated enum's `Ord`. A collapsed node contributes only its own declared class: it is not
  expanded, so nothing reachable through it — including any nested content or effect — is counted.
  Effects beyond a collapsed node are therefore excluded, which makes this a summary of what the
  walk saw, never a bound on the document. A deferred (`defer_until_apply`) nest likewise
  contributes its declared class and its body is not walked.
- **The wait list is not exhaustive.** Waits on collapsed nodes are predicted, but a wait reachable
  only *through* a collapsed node is never predicted; the disclosure's bound note states that
  one-level cutoff. Within both sets the list over-reports: a wait the run would never reach is
  still named.

## Where it lives

- Trajectory contract: `schemas/daemon-api/orchestration/simulation-trajectory.schema.json`.
- Walk: `crates/nexus-workflow-simulate/src/lib.rs` (a pure IR walk; no capability registry and no
  engine).

## Change obligations

A change to what a level answers, to the effect order, or to the disclosure set updates this page in
the same change and the trajectory schema with it. A new level is added here only once it produces a
trajectory, not when its issue is filed.
