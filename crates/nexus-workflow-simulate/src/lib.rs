//! Static Simulate: a reachability walk over a candidate Workflow IR.
//!
//! Nothing executes here. No node is entered, no capability is dispatched and no production
//! executor or provider is constructed: the walk reads the document's nodes, edges and nest
//! bindings and predicts what a default-branch run *would* reach. This crate links no capability
//! registry and no engine, which is what makes a zero dispatch count structural rather than
//! incidental.
//!
//! Static predictions are an over-approximation: a predicted wait may never fire. Every declared
//! judge outcome is entered exactly one level and reported in `collapsed_nodes`; a collapsed node
//! is not expanded, so anything reachable only *through* it stays invisible.
//!
//! Nest semantics are plain edge reachability, because a `defer_until_apply` child is
//! unresolved by contract (it is excluded from the canonical identity until Apply records its
//! hash), so its body carries no nodes or edges in a candidate. Structural validation does not
//! reject a producer that materialized a deferred body *and* made it edge-reachable; that body
//! would then be walked and rolled up.

use nexus_contracts::generated::daemon_api::orchestration::simulation_trajectory::{
    SimulationPredictedWait, SimulationPredictedWaitReason,
};
use nexus_contracts::{
    SimulationTrajectory, SimulationTrajectoryEffectSummary, SimulationTrajectorySchemaVersion,
};
use nexus_workflow_ir::{
    content_hash, WorkflowDocument, WorkflowEdge, WorkflowEdgeKind, WorkflowExitWhenKind,
    WorkflowNode, WorkflowNodeEffectClass, WorkflowNodeKind, WorkflowSignalBindingAction,
};
use std::collections::{HashMap, HashSet};

/// The emitted level: the default/linear closure is explored and every declared judge outcome is
/// entered one level deep, marked collapsed and not expanded.
const SIMULATION_LEVEL: &str = "judge_branch_reachability";

/// Trajectory contract revision for this shape (2 adds `collapsed_nodes`).
const SCHEMA_VERSION: i64 = 2;

/// A deterministic reason the trajectory cannot be produced.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SimulationError {
    /// The declared entry is not a node of this document.
    #[error("entry node `{0}` is not declared")]
    EntryNotFound(String),
    /// A judged node may declare at most one walkable `default` edge; more than one is ambiguous.
    /// Zero is allowed (a go/nogo judge with no fallback).
    #[error(
        "judge node `{node}` declares {count} walkable `default` edges; at most one is allowed"
    )]
    JudgeBranch { node: String, count: usize },
    /// A bare `linear` edge from a judged node is undeclared routing: it is neither the fallback
    /// the walk follows nor an outcome it may collapse. Following it would invent a default and
    /// collapsing it would invent an outcome, so the walk refuses and names the repair.
    #[error(
        "judge node `{node}` has an unlabeled `linear` edge to `{target}`; use `default` for the fallback branch or add a routing `label` for a declared outcome"
    )]
    UnlabeledJudgeLinear { node: String, target: String },
    /// The trajectory contract revision cannot be represented by the generated schema const.
    #[error("trajectory schema_version {0} is not the schema const")]
    SchemaVersion(i64),
    /// The approval identity cannot be computed over this document.
    #[error(transparent)]
    Hash(#[from] nexus_workflow_ir::CanonicalHashError),
}

/// Walk `document` from its entry and return the deterministic trajectory.
///
/// # Errors
///
/// Returns [`SimulationError`] when the entry is undeclared, a judged node declares more than one
/// walkable `default` edge into this document or a bare `linear` outgoing edge whose semantics the
/// walk refuses to guess (the refusal names the judged node and the unlabeled target), the
/// trajectory contract revision cannot be represented by the generated schema const, or the
/// canonical content hash cannot be computed.
pub fn simulate_document(
    document: &WorkflowDocument,
) -> Result<SimulationTrajectory, SimulationError> {
    let mut by_id: HashMap<&str, &WorkflowNode> = HashMap::with_capacity(document.nodes.len());
    for node in &document.nodes {
        by_id.insert(node.id.as_str(), node);
    }
    let mut outgoing: HashMap<&str, Vec<&WorkflowEdge>> = HashMap::new();
    for edge in &document.edges {
        outgoing.entry(edge.from.as_str()).or_default().push(edge);
    }

    if !by_id.contains_key(document.entry.as_str()) {
        return Err(SimulationError::EntryNotFound(document.entry.clone()));
    }

    let mut queue = std::collections::VecDeque::from([document.entry.as_str()]);
    let mut seen = HashSet::from([document.entry.as_str()]);
    let mut visited: Vec<&WorkflowNode> = Vec::with_capacity(document.nodes.len());
    // Targets of a declared non-default judge outcome, entered one level and not expanded.
    let mut collapsed: HashSet<&str> = HashSet::new();
    let mut stubbed_judges: Vec<&str> = Vec::new();
    let mut waits: Vec<SimulationPredictedWait> = Vec::new();

    while let Some(id) = queue.pop_front() {
        let node = by_id[id];
        visited.push(node);

        if is_manual_wait(node) {
            waits.push(SimulationPredictedWait {
                reason: SimulationPredictedWaitReason::Manual,
                subject: node.id.clone(),
            });
        }

        let outgoing = outgoing.get(id).map_or_default(Vec::as_slice);
        let next = successors(node, outgoing, &by_id, &mut collapsed, &mut stubbed_judges)?;
        for target in next {
            if by_id.contains_key(target) && seen.insert(target) {
                queue.push_back(target);
            }
        }
    }

    // A node the explored closure also reaches is explored, never collapsed: exploration wins.
    let mut collapsed_nodes: Vec<&WorkflowNode> = collapsed
        .iter()
        .filter(|id| !seen.contains(*id))
        .map(|id| by_id[id])
        .collect();
    collapsed_nodes.sort_unstable_by_key(|node| node.id.as_str());

    // Alternate-only nodes are entered one level, so they contribute their own predicted waits
    // and effect class; nothing beyond them is walked. A collapsed judge is named here but never
    // evaluated, so it is stubbed exactly like a walked one.
    for node in &collapsed_nodes {
        if is_manual_wait(node) {
            waits.push(SimulationPredictedWait {
                reason: SimulationPredictedWaitReason::Manual,
                subject: node.id.clone(),
            });
        }
        if is_judged(node) {
            stubbed_judges.push(node.id.as_str());
        }
    }

    for signal in &document.signals {
        if signal.action == WorkflowSignalBindingAction::Pause {
            waits.push(SimulationPredictedWait {
                reason: SimulationPredictedWaitReason::Signal,
                subject: signal.name.clone(),
            });
        }
    }

    let mut nodes_visited: Vec<String> = visited.iter().map(|node| node.id.clone()).collect();
    nodes_visited.sort_unstable();
    waits.sort_by(|left, right| (left.reason, &left.subject).cmp(&(right.reason, &right.subject)));
    waits.dedup_by(|left, right| left.reason == right.reason && left.subject == right.subject);
    let mut stubbed_judges: Vec<String> = stubbed_judges
        .iter()
        .map(|node| (*node).to_string())
        .collect();
    stubbed_judges.sort_unstable();
    stubbed_judges.dedup();

    let effect = visited
        .iter()
        .chain(collapsed_nodes.iter())
        .map(|node| node.effect_class)
        .max()
        .unwrap_or(WorkflowNodeEffectClass::Pure);

    Ok(SimulationTrajectory {
        schema_version: SimulationTrajectorySchemaVersion::try_from(SCHEMA_VERSION)
            .map_err(|_| SimulationError::SchemaVersion(SCHEMA_VERSION))?,
        ir_content_hash: content_hash(document)?,
        simulation_level: SIMULATION_LEVEL.to_string(),
        nodes_visited,
        collapsed_nodes: collapsed_nodes.iter().map(|node| node.id.clone()).collect(),
        predicted_waits: waits,
        effect_summary: effect_summary(effect),
        stubbed_judges,
    })
}

/// The edges the walk leaves `node` along.
///
/// A plain node follows every outgoing edge. A judged node follows its single walkable `default`
/// edge, if it has one, and registers each declared non-default outcome in `collapsed` instead of
/// queueing it: those are entered one level and never expanded.
fn successors<'a>(
    node: &'a WorkflowNode,
    outgoing: &[&'a WorkflowEdge],
    by_id: &HashMap<&'a str, &'a WorkflowNode>,
    collapsed: &mut HashSet<&'a str>,
    stubbed_judges: &mut Vec<&'a str>,
) -> Result<Vec<&'a str>, SimulationError> {
    let judged = is_judged(node);
    if !judged {
        return Ok(outgoing.iter().map(|edge| edge.to.as_str()).collect());
    }
    // A bare `linear` edge from a judge is semantically undeclared: the walk may neither follow it
    // (that would invent a fallback) nor collapse it (that would invent an outcome). Refusing keeps
    // the reported closure honest instead of silently truncating it, and names the edge to repair.
    // Only an edge to a declared node can be walked at all, so a dangling target of any kind is
    // discarded: never followed, collapsed or refused, whichever its kind.
    if let Some(edge) = outgoing.iter().find(|edge| {
        edge.kind == WorkflowEdgeKind::Linear
            && edge.label.is_none()
            && by_id.contains_key(edge.to.as_str())
    }) {
        return Err(SimulationError::UnlabeledJudgeLinear {
            node: node.id.clone(),
            target: edge.to.clone(),
        });
    }
    let mut defaults: Vec<&'a str> = Vec::new();
    for edge in outgoing {
        let target = edge.to.as_str();
        if !by_id.contains_key(target) {
            continue;
        }
        if edge.kind == WorkflowEdgeKind::Default {
            defaults.push(target);
        }
        if is_judge_outcome(edge) {
            collapsed.insert(target);
        }
    }
    if defaults.len() > 1 {
        return Err(SimulationError::JudgeBranch {
            node: node.id.clone(),
            count: defaults.len(),
        });
    }
    stubbed_judges.push(node.id.as_str());
    Ok(defaults)
}

/// A node that exits on a judge decision.
fn is_judged(node: &WorkflowNode) -> bool {
    node.exit_when
        .as_ref()
        .is_some_and(|exit| exit.kind == WorkflowExitWhenKind::LlmJudge)
}

/// A node the walk parks at: an explicit manual wait, or a state that exits on `manual`.
fn is_manual_wait(node: &WorkflowNode) -> bool {
    node.kind == WorkflowNodeKind::ManualWait
        || node
            .exit_when
            .as_ref()
            .is_some_and(|exit| exit.kind == WorkflowExitWhenKind::Manual)
}

/// A declared judge outcome: the lanes a judge selects between. `default` is the fallback the
/// explored closure follows, and `depends_on` is a graph dependency rather than an outcome.
///
/// A `linear` edge counts only when it carries a routing `label`: that is the projected N-way
/// outcome. A bare `linear` edge from an `llm_judge` is not a declared outcome — an unlabeled
/// judge advance is projected as `default` by the importer — so direct candidate IR carrying one
/// to a declared node is refused by `successors` rather than followed, collapsed or allowed to
/// contribute waits.
const fn is_judge_outcome(edge: &WorkflowEdge) -> bool {
    match edge.kind {
        WorkflowEdgeKind::Go | WorkflowEdgeKind::Nogo | WorkflowEdgeKind::Conditional => true,
        WorkflowEdgeKind::Linear => edge.label.is_some(),
        WorkflowEdgeKind::Default | WorkflowEdgeKind::DependsOn => false,
    }
}

/// The one conversion from the IR effect lattice to the trajectory wire enum.
const fn effect_summary(effect: WorkflowNodeEffectClass) -> SimulationTrajectoryEffectSummary {
    match effect {
        WorkflowNodeEffectClass::Pure => SimulationTrajectoryEffectSummary::Pure,
        WorkflowNodeEffectClass::Read => SimulationTrajectoryEffectSummary::Read,
        WorkflowNodeEffectClass::WriteCandidate => {
            SimulationTrajectoryEffectSummary::WriteCandidate
        }
        WorkflowNodeEffectClass::External => SimulationTrajectoryEffectSummary::External,
    }
}

#[cfg(test)]
mod tests;
