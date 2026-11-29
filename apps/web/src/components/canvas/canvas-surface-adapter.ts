import type { ReactNode } from 'react';
import type { Edge, EdgeTypes, Node, NodeTypes } from '@xyflow/react';

export type CanvasSurfaceKind =
  | 'strategy'
  | 'outline'
  | 'world-kb-entities'
  | 'world-kb-relationships'
  | 'timeline'
  | 'work-timeline';

export interface CanvasSurfaceLayoutOptions {
  direction?: 'TB' | 'LR';
  rankSep?: number;
  nodeSep?: number;
  /**
   * When false/undefined (default), `useAutoLayout` runs dagre on first open —
   * the historical behavior for Strategy and World KB.
   *
   * (R-V1114P0QC1-W003)
   */
  hasSuppliedPositions?: boolean;
}

export interface CanvasSurfaceAdapter<TGraph, TNodeData extends Record<string, unknown>, TEdgeData extends Record<string, unknown>> {
  surfaceKind: CanvasSurfaceKind;
  /** Project daemon graph DTO → React Flow nodes + edges. Owns parentId/extent nesting for sub-flows. */
  projectGraph(graph: TGraph): { nodes: Node<TNodeData>[]; edges: Edge<TEdgeData>[] };
  nodeTypes: NodeTypes;
  edgeTypes?: EdgeTypes;
  /** Layout options for dagre (T4 integration point — stub for now). */
  layoutOptions?: CanvasSurfaceLayoutOptions;
  renderInspector?(node: Node<TNodeData>): ReactNode;
  renderAltView?(): ReactNode;
  summarizeGraph(graph: TGraph): string;
}
