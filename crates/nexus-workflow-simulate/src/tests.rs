//! Static-walk behavior: reachability, wait classification, nest rollup, determinism and the
//! zero-dispatch proof. Fixtures are IR documents in their wire shape, parsed through the same
//! generated contract the route carries.
//!
//! see docs/specs/orchestration/strategy-simulation.md

use super::*;

fn document(text: &str) -> WorkflowDocument {
    serde_json::from_str(text).expect("fixture is a valid workflow document")
}

fn simulate(document: &WorkflowDocument) -> SimulationTrajectory {
    simulate_document(document).expect("simulation succeeds")
}

/// A judged state that reaches a manual wait node, with a global pause signal.
const WAITS_AND_JUDGE: &str = r#"{
    "ir_version": 0,
    "id": "waits-and-judge",
    "version": 1,
    "revision": 3,
    "state": "candidate",
    "meta": {
        "description": "manual, judge and signal predictions",
        "kind": "creator",
        "run_intents": ["work_init"],
        "requires_capabilities": []
    },
    "entry": "confirm",
    "terminal": ["done"],
    "nodes": [
        {"id": "confirm", "kind": "outer_state", "effect_class": "read", "exit_when": {"kind": "manual"}},
        {"id": "route", "kind": "outer_state", "effect_class": "read", "exit_when": {"kind": "llm_judge"}},
        {"id": "gate", "kind": "manual_wait", "effect_class": "pure"},
        {"id": "done", "kind": "terminal", "effect_class": "pure"}
    ],
    "edges": [
        {"id": "confirm->route", "from": "confirm", "to": "route", "kind": "linear"},
        {"id": "route->gate", "from": "route", "to": "gate", "kind": "default"},
        {"id": "gate->done", "from": "gate", "to": "done", "kind": "linear"}
    ],
    "nests": [],
    "assets": [],
    "signals": [{"name": "approve", "action": "pause"}],
    "roles": [],
    "effect_summary": "read",
    "provenance": {"source": "compose"}
}"#;

#[test]
fn walk_reaches_the_default_branch_and_classifies_waits() {
    let trajectory = simulate(&document(WAITS_AND_JUDGE));

    assert_eq!(
        trajectory.nodes_visited,
        ["confirm", "done", "gate", "route"],
        "every node reachable on the default branch is visited"
    );
    assert_eq!(trajectory.stubbed_judges, ["route"]);
    assert_eq!(trajectory.simulation_level, "judge_branch_reachability");
    assert_eq!(*trajectory.schema_version, 2);
    assert_eq!(
        trajectory.collapsed_nodes,
        Vec::<String>::new(),
        "this judge declares only its default outcome"
    );
    assert_eq!(
        trajectory
            .predicted_waits
            .iter()
            .map(|wait| (wait.reason, wait.subject.as_str()))
            .collect::<Vec<_>>(),
        [
            (SimulationPredictedWaitReason::Manual, "confirm"),
            (SimulationPredictedWaitReason::Manual, "gate"),
            (SimulationPredictedWaitReason::Signal, "approve"),
        ]
    );
    assert_eq!(
        trajectory.effect_summary,
        SimulationTrajectoryEffectSummary::Read
    );
}

/// A deferred slot is one opaque node: its region never joins the walk or the rollup.
const DEFERRED_NEST: &str = r#"{
    "ir_version": 0,
    "id": "deferred-nest",
    "version": 1,
    "revision": 0,
    "state": "candidate",
    "meta": {
        "description": "opaque pattern slot",
        "kind": "creator",
        "run_intents": [],
        "requires_capabilities": []
    },
    "entry": "slot",
    "terminal": ["done"],
    "nodes": [
        {"id": "slot", "kind": "pattern_slot", "effect_class": "pure",
         "pattern": {"registry_id": "patterns/outline", "version": "1.0.0"}},
        {"id": "child", "kind": "inner_step", "effect_class": "external", "step_kind": "acp_prompt"},
        {"id": "done", "kind": "terminal", "effect_class": "pure"}
    ],
    "edges": [{"id": "slot->done", "from": "slot", "to": "done", "kind": "linear"}],
    "nests": [{
        "id": "nest-outline",
        "parent_node": "slot",
        "expansion": "defer_until_apply",
        "pin_policy": "exact",
        "child": {"kind": "pattern", "registry_id": "patterns/outline", "version": "1.0.0"}
    }],
    "assets": [],
    "signals": [],
    "roles": [],
    "effect_summary": "pure",
    "provenance": {"source": "compose"}
}"#;

#[test]
fn deferred_nest_stays_one_opaque_node() {
    let trajectory = simulate(&document(DEFERRED_NEST));
    assert_eq!(trajectory.nodes_visited, ["done", "slot"]);
    assert!(
        !trajectory.nodes_visited.iter().any(|node| node == "child"),
        "an unexpanded slot body is not walked"
    );
    assert_eq!(
        trajectory.effect_summary,
        SimulationTrajectoryEffectSummary::Pure,
        "the slot contributes its own declared class, not the unresolved body"
    );
}

/// Two expanded nest levels; the deepest child writes a candidate.
const TWO_LEVEL_NEST: &str = r#"{
    "ir_version": 0,
    "id": "two-level-nest",
    "version": 1,
    "revision": 0,
    "state": "candidate",
    "meta": {
        "description": "expanded nest chain",
        "kind": "creator",
        "run_intents": [],
        "requires_capabilities": []
    },
    "entry": "outer",
    "terminal": ["done"],
    "nodes": [
        {"id": "outer", "kind": "nest_group", "effect_class": "pure", "child_workflow_id": "wf-outer"},
        {"id": "inner", "kind": "nest_group", "effect_class": "pure", "child_workflow_id": "wf-inner"},
        {"id": "leaf", "kind": "inner_step", "effect_class": "write_candidate", "step_kind": "acp_prompt"},
        {"id": "done", "kind": "terminal", "effect_class": "pure"}
    ],
    "edges": [
        {"id": "outer->inner", "from": "outer", "to": "inner", "kind": "linear"},
        {"id": "inner->leaf", "from": "inner", "to": "leaf", "kind": "linear"},
        {"id": "leaf->done", "from": "leaf", "to": "done", "kind": "linear"}
    ],
    "nests": [
        {"id": "nest-outer", "parent_node": "outer", "expansion": "expand_in_candidate",
         "pin_policy": "exact",
         "child": {"kind": "workflow", "workflow_id": "wf-outer", "workflow_revision": 1,
                   "content_hash": "aa"}},
        {"id": "nest-inner", "parent_node": "inner", "expansion": "expand_in_candidate",
         "pin_policy": "exact",
         "child": {"kind": "workflow", "workflow_id": "wf-inner", "workflow_revision": 1,
                   "content_hash": "bb"}}
    ],
    "assets": [],
    "signals": [],
    "roles": [],
    "effect_summary": "pure",
    "provenance": {"source": "compose"}
}"#;

#[test]
fn expanded_nest_rolls_effects_up_two_levels_without_mutating_the_input() {
    let document = document(TWO_LEVEL_NEST);
    let before = serde_json::to_string(&document).expect("input serializes");

    let trajectory = simulate(&document);

    assert!(
        trajectory.effect_summary >= SimulationTrajectoryEffectSummary::WriteCandidate,
        "a nested candidate write must not be hidden by its parents, got {:?}",
        trajectory.effect_summary
    );
    assert_eq!(trajectory.nodes_visited, ["done", "inner", "leaf", "outer"]);
    assert_eq!(
        serde_json::to_string(&document).expect("input serializes"),
        before,
        "the input document is never mutated"
    );
}

fn judge_with_defaults(edges: &str) -> WorkflowDocument {
    document(&format!(
        r#"{{
        "ir_version": 0, "id": "judge-shape", "version": 1, "revision": 0, "state": "candidate",
        "meta": {{"description": "judge edges", "kind": "creator", "run_intents": [], "requires_capabilities": []}},
        "entry": "judge", "terminal": ["done"],
        "nodes": [
            {{"id": "judge", "kind": "outer_state", "effect_class": "pure", "exit_when": {{"kind": "llm_judge"}}}},
            {{"id": "done", "kind": "terminal", "effect_class": "pure"}}
        ],
        "edges": {edges},
        "nests": [], "assets": [], "signals": [], "roles": [],
        "effect_summary": "pure", "provenance": {{"source": "compose"}}
    }}"#
    ))
}

/// A judge that declares outcomes but no `default` edge is still walkable: every outcome is
/// entered one level instead of the walk refusing the document.
#[test]
fn a_judge_without_a_default_edge_explores_its_declared_outcomes() {
    let go_and_nogo = judge_with_defaults(
        r#"[
            {"id": "j->d", "from": "judge", "to": "done", "kind": "go"},
            {"id": "j->j", "from": "judge", "to": "judge", "kind": "nogo"}
        ]"#,
    );

    let trajectory = simulate(&go_and_nogo);
    assert_eq!(trajectory.nodes_visited, ["judge"]);
    assert_eq!(
        trajectory.collapsed_nodes,
        ["done"],
        "the judge is an outcome target too, but it is explored, so it is not collapsed"
    );
    assert_eq!(trajectory.stubbed_judges, ["judge"]);
}

#[test]
fn a_judged_node_refuses_more_than_one_default_edge() {
    let two = judge_with_defaults(
        r#"[
            {"id": "j->d", "from": "judge", "to": "done", "kind": "default"},
            {"id": "j->j", "from": "judge", "to": "judge", "kind": "default"}
        ]"#,
    );
    let error = simulate_document(&two).unwrap_err();
    assert_eq!(
        error,
        SimulationError::JudgeBranch {
            node: "judge".into(),
            count: 2
        }
    );
    assert_eq!(
        error.to_string(),
        "judge node `judge` declares 2 walkable `default` edges; at most one is allowed",
        "the refusal states the maximum, not a requirement to keep a default"
    );
}

#[test]
fn a_default_edge_to_an_undeclared_node_is_never_followed_or_fabricated() {
    let dangling = judge_with_defaults(
        r#"[{"id": "j->missing", "from": "judge", "to": "missing", "kind": "default"}]"#,
    );

    let trajectory = simulate(&dangling);
    assert_eq!(trajectory.nodes_visited, ["judge"]);
    assert_eq!(
        trajectory.collapsed_nodes,
        Vec::<String>::new(),
        "a target outside the document is not a walkable branch"
    );
}

/// Two judges route into one another and into a shared join. `shared` is both an alternate
/// outcome and a default target, so exploration wins; `deep` is reachable only through the
/// alternate node and is never entered.
const BRANCHED: &str = r#"{
    "ir_version": 0,
    "id": "branched",
    "version": 1,
    "revision": 0,
    "state": "candidate",
    "meta": {"description": "judge outcomes", "kind": "creator", "run_intents": [], "requires_capabilities": []},
    "entry": "judge",
    "terminal": ["done"],
    "nodes": [
        {"id": "judge", "kind": "outer_state", "effect_class": "pure", "exit_when": {"kind": "llm_judge"}},
        {"id": "shared", "kind": "outer_state", "effect_class": "read", "exit_when": {"kind": "manual"}},
        {"id": "alternate", "kind": "outer_state", "effect_class": "external", "exit_when": {"kind": "manual"}},
        {"id": "deep", "kind": "inner_step", "effect_class": "write_candidate", "step_kind": "acp_prompt"},
        {"id": "done", "kind": "terminal", "effect_class": "pure"}
    ],
    "edges": [
        {"id": "judge->shared:default", "from": "judge", "to": "shared", "kind": "default"},
        {"id": "judge->shared:go", "from": "judge", "to": "shared", "kind": "go"},
        {"id": "judge->alternate", "from": "judge", "to": "alternate", "kind": "nogo"},
        {"id": "judge->judge", "from": "judge", "to": "judge", "kind": "conditional"},
        {"id": "shared->judge", "from": "shared", "to": "judge", "kind": "linear"},
        {"id": "shared->done", "from": "shared", "to": "done", "kind": "linear"},
        {"id": "alternate->deep", "from": "alternate", "to": "deep", "kind": "linear"}
    ],
    "nests": [], "assets": [], "signals": [], "roles": [],
    "effect_summary": "external", "provenance": {"source": "compose"}
}"#;

#[test]
fn alternate_outcomes_are_collapsed_one_level_and_never_expanded() {
    let trajectory = simulate(&document(BRANCHED));

    assert_eq!(trajectory.nodes_visited, ["done", "judge", "shared"]);
    assert_eq!(
        trajectory.collapsed_nodes,
        ["alternate"],
        "an outcome target outside the explored closure is entered once; a node reachable from both sets is explored"
    );
    assert!(
        !trajectory.nodes_visited.iter().any(|node| node == "deep"),
        "a collapsed node is not expanded"
    );
}

#[test]
fn alternate_only_nodes_contribute_waits_and_the_effect_summary() {
    let trajectory = simulate(&document(BRANCHED));

    assert_eq!(
        trajectory
            .predicted_waits
            .iter()
            .map(|wait| wait.subject.as_str())
            .collect::<Vec<_>>(),
        ["alternate", "shared"],
        "the alternate-only manual wait is predicted alongside the explored one"
    );
    assert_eq!(
        trajectory.effect_summary,
        SimulationTrajectoryEffectSummary::External,
        "the collapsed node's own declared class enters the summary; the deeper write is not entered"
    );
}

#[test]
fn a_collapsed_judge_is_stubbed_without_walking_its_outcomes() {
    let document = document(
        r#"{
        "ir_version": 0,
        "id": "collapsed-judge",
        "version": 1,
        "revision": 0,
        "state": "candidate",
        "meta": {"description": "alternate judge", "kind": "creator", "run_intents": [], "requires_capabilities": []},
        "entry": "route",
        "terminal": ["done"],
        "nodes": [
            {"id": "route", "kind": "outer_state", "effect_class": "pure", "exit_when": {"kind": "llm_judge"}},
            {"id": "review", "kind": "outer_state", "effect_class": "pure", "exit_when": {"kind": "llm_judge"}},
            {"id": "deep", "kind": "outer_state", "effect_class": "write_candidate"},
            {"id": "done", "kind": "terminal", "effect_class": "pure"}
        ],
        "edges": [
            {"id": "route->done", "from": "route", "to": "done", "kind": "default"},
            {"id": "route->review", "from": "route", "to": "review", "kind": "nogo"},
            {"id": "review->deep", "from": "review", "to": "deep", "kind": "nogo"}
        ],
        "nests": [], "assets": [], "signals": [], "roles": [],
        "effect_summary": "pure", "provenance": {"source": "compose"}
    }"#,
    );

    let trajectory = simulate(&document);

    assert_eq!(trajectory.nodes_visited, ["done", "route"]);
    assert_eq!(
        trajectory.collapsed_nodes,
        ["review"],
        "the alternate judge is entered one level, not expanded"
    );
    assert_eq!(
        trajectory.stubbed_judges,
        ["review", "route"],
        "a collapsed judge is named but never evaluated, so it is stubbed like a walked one"
    );
    assert!(
        !trajectory.nodes_visited.iter().any(|node| node == "deep"),
        "the collapsed judge's own outcomes are not walked"
    );
}

#[test]
fn cycles_and_joins_terminate_without_revisiting_a_node() {
    let trajectory = simulate(&document(BRANCHED));

    assert!(
        trajectory
            .nodes_visited
            .windows(2)
            .all(|pair| pair[0] != pair[1]),
        "no node is visited twice: {:?}",
        trajectory.nodes_visited
    );
    assert!(trajectory
        .collapsed_nodes
        .iter()
        .all(|node| !trajectory.nodes_visited.contains(node)));
}

#[test]
fn the_same_document_serializes_to_identical_bytes_twice() {
    let document = document(WAITS_AND_JUDGE);
    let first = serde_json::to_string(&simulate(&document)).expect("trajectory serializes");
    let second = serde_json::to_string(&simulate(&document)).expect("trajectory serializes");
    assert_eq!(first, second);
}

/// A capability-bearing candidate: the walk sees the `enter` action and never resolves it.
const CAPABILITY_BEARING: &str = r#"{
    "ir_version": 0,
    "id": "capability-bearing",
    "version": 1,
    "revision": 0,
    "state": "candidate",
    "meta": {
        "description": "one capability enter action",
        "kind": "creator",
        "run_intents": [],
        "requires_capabilities": ["record.probe"]
    },
    "entry": "work",
    "terminal": ["done"],
    "nodes": [
        {"id": "work", "kind": "outer_state", "effect_class": "write_candidate",
         "enter": [{"kind": "capability", "name": "record.probe"}],
         "exit_when": {"kind": "rule"}},
        {"id": "done", "kind": "terminal", "effect_class": "pure"}
    ],
    "edges": [{"id": "work->done", "from": "work", "to": "done", "kind": "linear"}],
    "nests": [],
    "assets": [],
    "signals": [],
    "roles": [],
    "effect_summary": "write_candidate",
    "provenance": {"source": "compose"}
}"#;

#[test]
fn a_capability_bearing_document_simulates_without_resolving_the_capability() {
    let trajectory = simulate_document(&document(CAPABILITY_BEARING))
        .expect("a capability-bearing document still simulates");

    assert_eq!(trajectory.nodes_visited, ["done", "work"]);
    assert_eq!(
        trajectory.effect_summary,
        SimulationTrajectoryEffectSummary::WriteCandidate
    );
}

/// A judged node whose outside lane is one labeled `linear` route: that is the projected N-way
/// outcome, so it collapses while the `default` target is explored.
const LABELED_LINEAR_ROUTE: &str = r#"{
    "ir_version": 0,
    "id": "labeled-linear-route",
    "version": 1,
    "revision": 0,
    "state": "candidate",
    "meta": {"description": "labeled linear route", "kind": "creator", "run_intents": [], "requires_capabilities": []},
    "entry": "judge",
    "terminal": ["done"],
    "nodes": [
        {"id": "judge", "kind": "outer_state", "effect_class": "pure", "exit_when": {"kind": "llm_judge"}},
        {"id": "explored", "kind": "outer_state", "effect_class": "pure"},
        {"id": "branch_manual", "kind": "outer_state", "effect_class": "read", "exit_when": {"kind": "manual"}},
        {"id": "done", "kind": "terminal", "effect_class": "pure"}
    ],
    "edges": [
        {"id": "judge->explored", "from": "judge", "to": "explored", "kind": "default"},
        {"id": "judge->branch_manual", "from": "judge", "to": "branch_manual", "kind": "linear", "label": "left"},
        {"id": "explored->done", "from": "explored", "to": "done", "kind": "linear"}
    ],
    "nests": [], "assets": [], "signals": [], "roles": [],
    "effect_summary": "read", "provenance": {"source": "compose"}
}"#;

#[test]
fn a_labeled_linear_edge_from_a_judge_is_a_declared_outcome() {
    let trajectory = simulate(&document(LABELED_LINEAR_ROUTE));

    assert_eq!(trajectory.nodes_visited, ["done", "explored", "judge"]);
    assert_eq!(
        trajectory.collapsed_nodes,
        ["branch_manual"],
        "the labeled linear route is a declared outcome and collapses one level"
    );
    assert_eq!(
        trajectory
            .predicted_waits
            .iter()
            .map(|wait| wait.subject.as_str())
            .collect::<Vec<_>>(),
        ["branch_manual"]
    );
}

/// A bare `linear` edge from a judge carries no declared semantics: it is neither the fallback the
/// closure follows nor an outcome it may collapse. Following it would invent a default and
/// collapsing it would invent an outcome, both silently reporting a closure the document never
/// declared. The walk therefore refuses deterministically, naming the judged node and the unlabeled
/// target and asking for a `default` fallback or a routing `label` outcome.
/// An edge to an undeclared node is discarded before any judged-edge rule applies: a bare `linear`
/// edge to a missing target is not a repair request, and the valid `default` traversal is unaffected.
#[test]
fn a_bare_linear_edge_to_an_undeclared_node_is_ignored() {
    let dangling = judge_with_defaults(
        r#"[
            {"id": "j->d", "from": "judge", "to": "done", "kind": "default"},
            {"id": "j->missing", "from": "judge", "to": "missing", "kind": "linear"}
        ]"#,
    );

    let trajectory = simulate(&dangling);
    assert_eq!(trajectory.nodes_visited, ["done", "judge"]);
    assert_eq!(
        trajectory.collapsed_nodes,
        Vec::<String>::new(),
        "a target outside the document is not a walkable branch"
    );
    assert_eq!(trajectory.stubbed_judges, ["judge"]);
}

#[test]
fn a_bare_linear_edge_from_a_judge_is_refused() {
    let bare_only =
        judge_with_defaults(r#"[{"id": "j->d", "from": "judge", "to": "done", "kind": "linear"}]"#);

    let error = simulate_document(&bare_only).unwrap_err();
    assert_eq!(
        error,
        SimulationError::UnlabeledJudgeLinear {
            node: "judge".into(),
            target: "done".into()
        }
    );
    assert_eq!(
        error.to_string(),
        "judge node `judge` has an unlabeled `linear` edge to `done`; use `default` for the fallback branch or add a routing `label` for a declared outcome",
        "the refusal names the source, the unlabeled target and both repairs"
    );
}

#[test]
fn a_bare_linear_edge_from_a_judge_is_refused_even_with_a_default() {
    let bare_and_default = judge_with_defaults(
        r#"[
            {"id": "j->d", "from": "judge", "to": "done", "kind": "default"},
            {"id": "j->j", "from": "judge", "to": "judge", "kind": "linear"}
        ]"#,
    );

    assert_eq!(
        simulate_document(&bare_and_default).unwrap_err(),
        SimulationError::UnlabeledJudgeLinear {
            node: "judge".into(),
            target: "judge".into()
        },
        "the refusal depends on the bare edge, never on whether a default is also present"
    );
}
