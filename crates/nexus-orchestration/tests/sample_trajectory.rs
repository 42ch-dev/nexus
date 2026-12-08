//! End-to-end Simulate evidence over the repository's `game-narrative` sample.
//!
//! `routing` is an `llm_judge` with a declared `default` edge, so the walk proves the judge stub
//! and the whole route payload shape without a model call, a provider or an engine. Its
//! `scheduled_sweep` alternate lane is itself an `llm_judge`: the walk names it one level deep but
//! never evaluates it, so it is stubbed too.
//!
//! The IR is the sample's golden candidate IR rather than a copy: `import_preset_bundle` produces
//! it from the shipped bundle and `crates/nexus-preset/tests/workflow_ir_round_trip.rs` fails when
//! that file drifts from the adapter's output, so this target cannot walk a stale sample.

use nexus_workflow_ir::WorkflowDocument;
use nexus_workflow_simulate::simulate_document;

const GAME_NARRATIVE: &str =
    include_str!("../../nexus-preset/tests/fixtures/workflow-ir/game-narrative.workflow.ir.json");

fn sample() -> WorkflowDocument {
    serde_json::from_str(GAME_NARRATIVE).expect("the sample IR parses")
}

fn simulate(document: &WorkflowDocument) -> nexus_contracts::SimulationTrajectory {
    simulate_document(document).expect("the sample simulates")
}

#[test]
fn the_sample_trajectory_walks_the_declared_default_judge_branch() {
    let trajectory = simulate(&sample());

    assert_eq!(*trajectory.schema_version, 2);
    assert_eq!(trajectory.simulation_level, "judge_branch_reachability");
    assert_eq!(
        trajectory.nodes_visited,
        ["done", "routing", "trigger_extract"],
        "the judge's conditional lane is not expanded into the explored closure"
    );
    assert_eq!(
        trajectory.collapsed_nodes,
        ["scheduled_sweep"],
        "the conditional lane is entered one level and marked collapsed"
    );
    assert_eq!(
        trajectory.stubbed_judges,
        ["routing", "scheduled_sweep"],
        "the collapsed alternate lane is itself a judge: named one level, never evaluated"
    );
    assert!(
        trajectory.predicted_waits.is_empty(),
        "the sample declares a force_transition signal only, never a pause"
    );
    assert_eq!(
        trajectory.effect_summary,
        nexus_contracts::SimulationTrajectoryEffectSummary::External
    );

    assert_eq!(trajectory.ir_content_hash.len(), 64);
    assert!(trajectory
        .ir_content_hash
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    assert_ne!(
        Some(&trajectory.ir_content_hash),
        sample().content_hash.as_ref(),
        "the recorded hash is not the approval identity"
    );
}

#[test]
fn the_sample_trajectory_is_byte_identical_across_runs() {
    let document = sample();
    let before = serde_json::to_value(&document).expect("document serializes");

    let first = serde_json::to_string(&simulate(&document)).expect("trajectory serializes");
    let second = serde_json::to_string(&simulate(&document)).expect("trajectory serializes");

    assert_eq!(first, second);
    assert_eq!(
        serde_json::to_value(&document).expect("document serializes"),
        before,
        "simulating never rewrites the input document"
    );
}
