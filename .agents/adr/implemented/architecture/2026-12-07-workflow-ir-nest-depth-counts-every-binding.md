# ADR: Workflow IR Nest Depth Counts Every Binding

Status: implemented — nexus_workflow_ir::structure::validate rejects child-bearing nest-binding chains deeper than MAX_NEST_DEPTH = 3.
Date: 2026-12-07
Scope: Workflow IR structural validation and Canvas composition.

## Problem

Nest depth is a structural bound, not a rendering preference. `WorkflowNestBinding.expansion` records when a collapsed region is intended to expand into concrete nodes and edges; it does not say that the child body has already been inlined into the candidate. If depth weighting followed that intent, a client could keep creating `expand_in_candidate` bindings while leaving every region collapsed in the stored document and avoid the bound.

Canvas makes that bypass concrete: its compose hook writes `expand_in_candidate` for both `nest` and `replace_subtree`. Treating that value as zero-weight would therefore let the primary authoring surface create an unbounded chain of collapsed bindings. Cycle detection alone is not a replacement for a depth bound, because a long acyclic chain has no cycle but still creates an unbounded composition chain.

## Decision

Every child-bearing `WorkflowNestBinding` contributes one level to nest depth, regardless of its `expansion` value, child kind, or whether the child body is currently resolvable. `nexus_workflow_ir::structure::nest_depth` computes the longest binding chain with a leaf at zero, and `nexus_workflow_ir::structure::validate` rejects a root whose depth exceeds `MAX_NEST_DEPTH = 3`.

`NestGraph::new` builds one edge for each valid child label. An unresolved workflow or unavailable pattern remains a leaf in that graph, so its binding still counts as one unexpanded level; a resolved pattern fragment contributes its own nests to the same walk. Malformed bindings are rejected separately by nest validation.

`expand_in_candidate` is intent for later materialization, not evidence of inlining. The current candidate keeps a collapsed slot and a binding while the child body remains a referenced document or pinned fragment. `compose::settle` reuses the shared validator and maps `NestCycle` and `NestDepthExceeded` to compose refusals, so Canvas and other compose clients do not own a different depth rule.

### Reopen trigger: materialized body with retained binding

Reopen this decision only when the IR can represent a materialized child body in the candidate while retaining the `WorkflowNestBinding` for stable identity, provenance, and pinning. At that point, `nest_depth` may stop adding one for the materialized binding and count the concrete body instead. `NestGraph::new` must still emit the binding's child edge for `find_cycle`; this trigger changes depth weighting only and must not remove the binding from cycle detection.

## Alternatives considered

- **Zero-weight `expand_in_candidate` bindings.** Rejected: expansion is an intent flag, not an inlined body. Canvas sets it on `nest` and `replace_subtree`, so this would let the primary authoring surface bypass the limit.
- **Count only resolved child bodies.** Rejected: an unresolved workflow or unavailable pattern is still a binding and may resolve to a body with more nests. The shared walk keeps unresolved children as leaves precisely so the binding still counts, while resolved fragments already participate in the same depth calculation.
- **Drop the depth limit and keep cycle detection.** Rejected: cycles and depth are different failures. A long acyclic chain would pass cycle detection while still creating an unbounded composition chain.
- **Count concrete nodes after expansion instead of bindings.** Rejected for the current IR: the candidate stores collapsed slots plus bindings, not materialized child bodies, so there is no concrete child graph to count without inventing a second representation.

## Consequences

The bound is conservative: a candidate can be refused at four bindings even when every region is marked `expand_in_candidate` and a human expects later expansion to flatten it. That refusal is preferable to a client-controlled bypass.

One rule covers workflow references, resolved pattern fragments, and unavailable pattern bodies. The structural tests accept three levels and reject four, including combined pattern/workflow chains and a declared pattern body whose fragment is unavailable.

Compose keeps one structural authority. `compose::settle` reports cycles before depth and returns `NestTooDeep` for a depth violation, so no Canvas-local constant or algorithm is needed. The cost is that useful deep compositions must be flattened with `unnest` or redesigned. A future materialized-body representation can relax depth weighting only under the reopen trigger above and without weakening cycle detection.
