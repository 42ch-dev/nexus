/**
 *
 * The trajectory names node ids, which are the preset state ids on this
 * surface. Predicted waits and collapsed judge branches are attached to the
 * matching nodes so the creator sees them on the canvas — not only inside the
 * Approve modal. Signal waits have no target node, so they stay modal-only.
 *
 * Three states are written explicitly, never inferred from a missing marker:
 * `simulated` for the explored closure, `branchNotExplored` for a node entered
 * one level through a non-default judge outcome, and `notReached` for the rest.
 * A collapsed node is absent from `nodes_visited` by design, so absence there
 * must never be read as unreached. The same holds for structural projection
 * nodes (inner steps, containment children): only an exact id match classifies
 * them. A synthetic slot binding row is never classified: its stateId is a
 * binding name, not an IR node id.
 *
 * The contract (`schema_version 2`) always carries `collapsed_nodes`. A payload
 * without it is out-of-contract runtime data, not "zero collapsed nodes": its
 * absence says nothing about collapse coverage, so nothing is marked unreached.
 */
import type { Node } from '@xyflow/react';

import type { SimulationTrajectory } from '@42ch/nexus-contracts';

import type { StrategyNodeData } from '@/lib/canvas/strategy-graph';

export function applyTrajectoryOverlay(
  nodes: Node<StrategyNodeData>[],
  trajectory: SimulationTrajectory | null,
): Node<StrategyNodeData>[] {
  if (!trajectory) return nodes;

  const waitByNode = new Map<string, 'manual'>();
  for (const wait of trajectory.predicted_waits) {
    if (wait.reason === 'manual') waitByNode.set(wait.subject, wait.reason);
  }
  const explored = new Set(trajectory.nodes_visited);
  // Out of contract (no generated deserializer accepts it): unknown collapse coverage is not zero.
  const collapsed = trajectory.collapsed_nodes ? new Set(trajectory.collapsed_nodes) : null;

  return nodes.map((node) => {
    // A synthetic binding row borrows a slot name as its stateId, not an IR node id: never
    // classify it, even when the name collides with a real node id.
    if (node.data.slotBindingRow !== undefined) return node;
    const { stateId } = node.data;
    const predictedWait = waitByNode.get(stateId);
    const isExplored = explored.has(stateId);
    const isCollapsed = collapsed !== null && !isExplored && collapsed.has(stateId);
    // Structural projection nodes are not ordinary outer-walk members, so absence from the
    // explored closure is not evidence of unreached. Exact ids still classify them.
    const notReached =
      node.data.simulationUnreachedNotInferable !== true &&
      collapsed !== null &&
      !isExplored &&
      !isCollapsed;
    return {
      ...node,
      data: {
        ...node.data,
        ...(predictedWait ? { predictedWait } : {}),
        ...(isExplored ? { simulated: true } : {}),
        ...(isCollapsed ? { branchNotExplored: true } : {}),
        ...(notReached ? { notReached: true } : {}),
      },
    };
  });
}
