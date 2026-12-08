import { screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { ReactNode } from 'react';
import type { Node } from '@xyflow/react';
import type { SimulationTrajectory } from '@42ch/nexus-contracts';

vi.mock('@xyflow/react', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@xyflow/react')>();
  return {
    ...actual,
    Handle: ({ type: _type, position: _position }: { type: string; position: number }) =>
      null as unknown as ReactNode,
  };
});

import type { NodeProps } from '@xyflow/react';

import { renderInApp } from '@/test/test-providers';
import { candidateDocument, simulationTrajectory } from '@/test/simulation-fixture';
import type { StrategyNodeData } from '@/lib/canvas/strategy-graph';
import {
  buildStrategyGraphFromIr,
  type SlotPatternSummary,
} from '@/lib/canvas/strategy-graph-ir';
import {
  StrategyPatternSlotNode,
  StrategyStateNode,
  StrategyTerminalNode,
} from '@/components/canvas/strategy-nodes';

import { applyTrajectoryOverlay } from './simulation-overlay';

function canvasNode(id: string): Node<StrategyNodeData> {
  return {
    id,
    type: 'strategy-state',
    position: { x: 0, y: 0 },
    data: { stateId: id, label: id, stateKind: 'state', presetId: 'p', isTerminal: false, isInitial: false, isGroup: false },
  };
}

function nodeProps(
  data: Partial<StrategyNodeData>,
  type = 'strategy-state',
): NodeProps {
  return {
    id: 'routing',
    type,
    position: { x: 0, y: 0 },
    data: {
      stateId: 'routing',
      label: 'Routing',
      stateKind: 'state',
      presetId: 'p',
      isTerminal: false,
      isInitial: false,
      isGroup: false,
      ...data,
    } as StrategyNodeData,
    selected: false,
    draggable: false,
    selectable: false,
    connectable: false,
    deletable: false,
    focusable: false,
    dragging: false,
    zIndex: 0,
    isConnectable: false,
    positionAbsoluteX: 0,
    positionAbsoluteY: 0,
  } as unknown as NodeProps;
}

describe('applyTrajectoryOverlay', () => {
  it('marks explored, collapsed and unreached nodes distinctly', () => {
    const nodes = applyTrajectoryOverlay(
      [canvasNode('draft'), canvasNode('routing'), canvasNode('pause'), canvasNode('done')],
      simulationTrajectory({ collapsed_nodes: ['pause'] }),
    );
    const byId = new Map(nodes.map((n) => [n.id, n.data]));

    expect(byId.get('draft')?.simulated).toBe(true);
    expect(byId.get('draft')?.notReached).toBeUndefined();
    expect(byId.get('pause')?.predictedWait).toBe('manual');
    expect(byId.get('pause')?.branchNotExplored).toBe(true);
    expect(byId.get('pause')?.simulated).toBeUndefined();
    expect(byId.get('done')?.simulated).toBe(true);
  });

  it('never reads absence from nodes_visited as unreached', () => {
    const nodes = applyTrajectoryOverlay(
      [canvasNode('draft'), canvasNode('pause')],
      simulationTrajectory({ collapsed_nodes: ['pause'] }),
    );
    const byId = new Map(nodes.map((n) => [n.id, n.data]));

    expect(byId.get('pause')?.notReached).toBeUndefined();
    expect(byId.get('pause')?.branchNotExplored).toBe(true);
  });

  it('never marks unvisited nodes unreached when collapsed_nodes is missing', () => {
    // Out of contract: the generated type fixes `schema_version: 2` and requires
    // `collapsed_nodes`, so no generated deserializer accepts this payload. Only this overlay
    // tolerates out-of-contract runtime data; the cast stays at the test boundary.
    const outOfContract: Record<string, unknown> = {
      ...simulationTrajectory(),
      schema_version: 1,
    };
    delete outOfContract.collapsed_nodes;

    const nodes = applyTrajectoryOverlay(
      [canvasNode('draft'), canvasNode('done'), canvasNode('pause'), canvasNode('spare')],
      outOfContract as unknown as SimulationTrajectory,
    );
    const byId = new Map(nodes.map((node) => [node.id, node.data]));

    // The explored closure keeps its classification.
    expect(byId.get('draft')?.simulated).toBe(true);
    expect(byId.get('done')?.simulated).toBe(true);
    expect(byId.get('pause')?.predictedWait).toBe('manual');

    // No collapse coverage: nothing is claimed collapsed, and absence is not unreached.
    expect(byId.get('pause')?.branchNotExplored).toBeUndefined();
    expect(byId.get('pause')?.notReached).toBeUndefined();
    expect(byId.get('spare')?.notReached).toBeUndefined();
    expect(byId.get('spare')?.simulated).toBeUndefined();
  });

  it('marks a node in neither set as not reached', () => {
    const nodes = applyTrajectoryOverlay(
      [canvasNode('draft'), canvasNode('unreached')],
      simulationTrajectory(),
    );
    const byId = new Map(nodes.map((n) => [n.id, n.data]));

    expect(byId.get('unreached')?.notReached).toBe(true);
    expect(byId.get('unreached')?.simulated).toBeUndefined();
  });

  it('leaves nodes untouched without a trajectory', () => {
    const nodes = [canvasNode('routing')];

    expect(applyTrajectoryOverlay(nodes, null)).toEqual(nodes);
  });

  it('keeps a signal wait off the canvas because it has no target node', () => {
    const nodes = applyTrajectoryOverlay(
      [canvasNode('routing')],
      simulationTrajectory({
        predicted_waits: [{ reason: 'signal', subject: 'resume' }],
        stubbed_judges: [],
        collapsed_nodes: [],
      }),
    );

    expect(nodes[0].data.predictedWait).toBeUndefined();
  });

  it('does not attach a signal wait to a node whose id equals the signal name', () => {
    const nodes = applyTrajectoryOverlay(
      [canvasNode('draft'), canvasNode('resume')],
      simulationTrajectory({
        predicted_waits: [
          { reason: 'signal', subject: 'resume' },
          { reason: 'manual', subject: 'draft' },
        ],
        stubbed_judges: [],
        collapsed_nodes: [],
      }),
    );
    const byId = new Map(nodes.map((n) => [n.id, n.data]));

    expect(byId.get('resume')?.predictedWait).toBeUndefined();
    expect(byId.get('draft')?.predictedWait).toBe('manual');
  });
});

describe('StrategyStateNode — simulation markers', () => {
  it('renders the predicted-wait and collapsed-branch markers', () => {
    renderInApp(
      <StrategyStateNode {...nodeProps({ predictedWait: 'manual', branchNotExplored: true })} />,
    );

    expect(screen.getByTestId('strategy-node-predicted-wait')).toHaveTextContent(
      'Predicted wait (static)',
    );
    expect(screen.getByTestId('strategy-node-branch-not-explored')).toHaveTextContent(
      'Collapsed branch (not expanded)',
    );
  });

  it('renders the explored marker instead of the collapsed one', () => {
    renderInApp(<StrategyStateNode {...nodeProps({ simulated: true })} />);

    expect(screen.getByTestId('strategy-node-explored')).toHaveTextContent('Explored (static)');
    expect(screen.queryByTestId('strategy-node-branch-not-explored')).not.toBeInTheDocument();
  });

  it('renders neither marker for a node the walk never reached', () => {
    renderInApp(<StrategyStateNode {...nodeProps({ notReached: true })} />);

    expect(screen.queryByTestId('strategy-node-predicted-wait')).not.toBeInTheDocument();
    expect(screen.queryByTestId('strategy-node-explored')).not.toBeInTheDocument();
    expect(screen.queryByTestId('strategy-node-branch-not-explored')).not.toBeInTheDocument();
  });
});

describe('simulation markers — every real node variant', () => {
  /** A judge with declared outcomes but no `default` edge: its terminal is alternate-only. */
  const noDefaultJudge = () =>
    candidateDocument({
      entry: 'draft',
      nodes: [
        { id: 'draft', kind: 'outer_state', effect_class: 'pure' },
        { id: 'routing', kind: 'outer_state', effect_class: 'pure', exit_when: { kind: 'llm_judge' } },
        { id: 'done', kind: 'terminal', effect_class: 'pure' },
      ],
      edges: [
        { id: 'draft->routing', from: 'draft', to: 'routing', kind: 'linear' },
        { id: 'routing->done', from: 'routing', to: 'done', kind: 'go' },
      ],
    });

  it('renders a collapsed terminal projected from a judge with no default edge', () => {
    const graph = buildStrategyGraphFromIr(noDefaultJudge());
    const terminal = graph.nodes.find((node) => node.id === 'done');
    expect(terminal?.type).toBe('strategy-terminal');

    const [overlaid] = applyTrajectoryOverlay([terminal!], simulationTrajectory({
      nodes_visited: ['draft', 'routing'],
      collapsed_nodes: ['done'],
      predicted_waits: [],
      stubbed_judges: ['routing'],
    }));

    expect(overlaid.data.branchNotExplored).toBe(true);
    renderInApp(<StrategyTerminalNode {...nodeProps(overlaid.data, 'strategy-terminal')} />);
    expect(screen.getByTestId('strategy-node-branch-not-explored')).toHaveTextContent(
      'Collapsed branch (not expanded)',
    );
  });

  it('renders the collapsed marker on a pattern slot', () => {
    renderInApp(
      <StrategyPatternSlotNode
        {...nodeProps(
          {
            patternId: 'patterns/outline',
            patternVersion: '1.0.0',
            patternEffectClass: 'pure',
            branchNotExplored: true,
          },
          'strategy-pattern-slot',
        )}
      />,
    );

    expect(screen.getByTestId('strategy-node-branch-not-explored')).toBeInTheDocument();
    expect(screen.queryByTestId('strategy-node-explored')).not.toBeInTheDocument();
  });

  it('marks nothing on any variant when there is no trajectory', () => {
    const graph = buildStrategyGraphFromIr(noDefaultJudge());
    const untouched = applyTrajectoryOverlay(graph.nodes, null);
    expect(untouched).toEqual(graph.nodes);

    renderInApp(<StrategyTerminalNode {...nodeProps({}, 'strategy-terminal')} />);
    renderInApp(<StrategyPatternSlotNode {...nodeProps({}, 'strategy-pattern-slot')} />);
    expect(screen.queryByTestId('strategy-node-explored')).not.toBeInTheDocument();
    expect(screen.queryByTestId('strategy-node-branch-not-explored')).not.toBeInTheDocument();
    expect(screen.queryByTestId('strategy-node-not-reached')).not.toBeInTheDocument();
  });

  it('renders the not-reached marker instead of omitting the state', () => {
    renderInApp(<StrategyStateNode {...nodeProps({ notReached: true })} />);

    expect(screen.getByTestId('strategy-node-not-reached')).toHaveTextContent('Not reached (static)');
  });
});

describe('simulation markers — synthetic slot binding rows', () => {
  it('never classifies a binding row by its binding name, even when that name is a real node id', () => {
    const document = candidateDocument({
      entry: 'draft',
      nodes: [
        { id: 'draft', kind: 'outer_state', effect_class: 'pure' },
        {
          id: 'collect',
          kind: 'pattern_slot',
          effect_class: 'external',
          pattern: { registry_id: 'prompt-step', version: '1.0.0' },
          // `topic` also names a real IR node; `unrelated` names nothing.
          bind: { topic: 'collision', unrelated: 'x' },
        },
        { id: 'topic', kind: 'outer_state', effect_class: 'pure', exit_when: { kind: 'manual' } },
      ],
      edges: [
        { id: 'draft->collect', from: 'draft', to: 'collect', kind: 'linear' },
        { id: 'collect->topic', from: 'collect', to: 'topic', kind: 'linear' },
      ],
      nests: [
        {
          id: 'collect-region',
          parent_node: 'collect',
          expansion: 'expand_in_candidate',
          pin_policy: 'exact',
          child: { kind: 'pattern', registry_id: 'prompt-step', version: '1.0.0' },
        },
      ],
    });
    const patterns: SlotPatternSummary[] = [
      {
        id: 'prompt-step',
        version: '1.0.0',
        effect_class: 'external',
        slots: [{ name: 'topic', kind: 'string', required: false }],
      },
    ];

    const graph = buildStrategyGraphFromIr(document, {
      expandedSlots: new Set(['collect']),
      patterns,
    });
    const overlaid = applyTrajectoryOverlay(
      graph.nodes,
      simulationTrajectory({
        nodes_visited: ['collect', 'draft', 'topic'],
        collapsed_nodes: [],
        predicted_waits: [{ reason: 'manual', subject: 'topic' }],
      }),
    );
    const byId = new Map(overlaid.map((node) => [node.id, node.data]));

    const collisionRow = byId.get('collect::slot-row::topic')!;
    expect(collisionRow.slotBindingRow?.name).toBe('topic');
    expect(collisionRow.simulated).toBeUndefined();
    expect(collisionRow.predictedWait).toBeUndefined();
    expect(collisionRow.branchNotExplored).toBeUndefined();
    expect(collisionRow.notReached).toBeUndefined();

    const unreachedRow = byId.get('collect::slot-row::unrelated')!;
    expect(unreachedRow.notReached).toBeUndefined();

    // The real IR nodes still carry their own classification.
    expect(byId.get('topic')?.simulated).toBe(true);
    expect(byId.get('topic')?.predictedWait).toBe('manual');
    expect(byId.get('collect')?.simulated).toBe(true);
  });
});

describe('simulation markers — structural projection nodes', () => {
  function innerStepNode() {
    const graph = buildStrategyGraphFromIr(
      candidateDocument({
        entry: 'draft',
        nodes: [
          { id: 'draft', kind: 'outer_state', effect_class: 'pure' },
          {
            id: 'workshop',
            kind: 'outer_state',
            effect_class: 'pure',
            enter: [{ kind: 'inner_graph', name: 'workshop-graph' }],
          },
          { id: 'workshop-graph/describe', kind: 'inner_step', effect_class: 'external' },
          { id: 'done', kind: 'terminal', effect_class: 'pure' },
        ],
        edges: [
          { id: 'draft->workshop', from: 'draft', to: 'workshop', kind: 'linear' },
          { id: 'workshop->done', from: 'workshop', to: 'done', kind: 'linear' },
        ],
      }),
    );
    const inner = graph.nodes.find((node) => node.id === 'workshop-graph/describe')!;
    expect(inner.type).toBe('strategy-inner');
    expect(inner.data.simulationUnreachedNotInferable).toBe(true);
    return inner;
  }

  it('suppresses only the inferred unreached marker on an inner step', () => {
    const inner = innerStepNode();
    const overlay = (trajectory: Parameters<typeof simulationTrajectory>[0]) =>
      applyTrajectoryOverlay([inner], simulationTrajectory(trajectory))[0].data;

    const omitted = overlay({ nodes_visited: [], collapsed_nodes: [], predicted_waits: [] });
    expect(omitted.notReached).toBeUndefined();
    expect(omitted.simulated).toBeUndefined();
    expect(omitted.branchNotExplored).toBeUndefined();

    // An exact id is a fact, not an inference: the overlay neither invents nor hides it.
    const named = overlay({
      nodes_visited: ['workshop-graph/describe'],
      collapsed_nodes: [],
      predicted_waits: [{ reason: 'manual', subject: 'workshop-graph/describe' }],
    });
    expect(named.simulated).toBe(true);
    expect(named.predictedWait).toBe('manual');
    expect(named.notReached).toBeUndefined();
  });

  function containmentGraph(expandedSlots?: ReadonlySet<string>) {
    const patterns: SlotPatternSummary[] = [
      { id: 'prompt-step', version: '1.0.0', effect_class: 'external', slots: [] },
    ];
    return buildStrategyGraphFromIr(
      candidateDocument({
        entry: 'draft',
        nodes: [
          { id: 'draft', kind: 'outer_state', effect_class: 'pure' },
          {
            id: 'collect',
            kind: 'pattern_slot',
            effect_class: 'external',
            pattern: { registry_id: 'prompt-step', version: '1.0.0' },
          },
          {
            id: 'collect/judge',
            kind: 'pattern_slot',
            effect_class: 'read',
            pattern: { registry_id: 'prompt-step', version: '1.0.0' },
          },
          { id: 'done', kind: 'terminal', effect_class: 'pure' },
        ],
        edges: [
          { id: 'draft->collect', from: 'draft', to: 'collect', kind: 'linear' },
          { id: 'collect->done', from: 'collect', to: 'done', kind: 'linear' },
        ],
      }),
      {
        expandedSlots,
        patterns,
        containment: new Map([['collect/judge', 'collect']]),
      },
    );
  }

  const structuralTrajectory = simulationTrajectory({
    nodes_visited: ['collect', 'collect/judge', 'draft', 'done'],
    collapsed_nodes: [],
    predicted_waits: [{ reason: 'manual', subject: 'collect/judge' }],
  });

  it('classifies a walked containment child by its exact IR id and stays consistent with nodes_visited', () => {
    const graph = containmentGraph(new Set(['collect']));

    const child = graph.nodes.find((node) => node.id === 'collect/judge')!;
    expect(child.parentId).toBe('collect');
    expect(child.data.simulationUnreachedNotInferable).toBe(true);
    expect(structuralTrajectory.nodes_visited).toContain(child.id);

    const byId = new Map(
      applyTrajectoryOverlay(graph.nodes, structuralTrajectory).map((node) => [node.id, node.data]),
    );
    const childData = byId.get('collect/judge')!;
    expect(childData.simulated).toBe(true);
    expect(childData.predictedWait).toBe('manual');
    expect(childData.branchNotExplored).toBeUndefined();
    expect(childData.notReached).toBeUndefined();

    // The parent slot is a real, walked IR node: it keeps its classification.
    expect(byId.get('collect')?.simulated).toBe(true);
  });

  it('suppresses only the inferred unreached marker on an unvisited containment child', () => {
    const graph = containmentGraph(new Set(['collect']));

    const byId = new Map(
      applyTrajectoryOverlay(
        graph.nodes,
        simulationTrajectory({
          nodes_visited: ['collect', 'draft', 'done'],
          collapsed_nodes: [],
          predicted_waits: [],
        }),
      ).map((node) => [node.id, node.data]),
    );
    const childData = byId.get('collect/judge')!;
    expect(childData.notReached).toBeUndefined();
    expect(childData.simulated).toBeUndefined();
    expect(childData.branchNotExplored).toBeUndefined();
    expect(childData.predictedWait).toBeUndefined();
  });

  it('classifies a walked hidden containment child by its exact IR id', () => {
    const graph = containmentGraph();

    const child = graph.nodes.find((node) => node.id === 'collect/judge')!;
    expect(child.hidden).toBe(true);
    expect(child.data.simulationUnreachedNotInferable).toBe(true);

    // The trajectory names and waits on the hidden child; the parent is collapsed, not expanded.
    const byId = new Map(
      applyTrajectoryOverlay(graph.nodes, structuralTrajectory).map((node) => [node.id, node.data]),
    );
    const childData = byId.get('collect/judge')!;
    expect(childData.simulated).toBe(true);
    expect(childData.predictedWait).toBe('manual');
    expect(childData.branchNotExplored).toBeUndefined();
    expect(childData.notReached).toBeUndefined();

    expect(byId.get('collect')?.simulated).toBe(true);
  });
});
