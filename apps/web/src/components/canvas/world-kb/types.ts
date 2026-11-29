/**
 *
 * These mirror the design-language contracts `WorldKbNodeData` /
 * `WorldKbEdgeData` from the Draft spec, now backed by the V1.73 generated
 * projections. They are UI-only: the wire DTOs in `@42ch/nexus-contracts`
 * remain the single source of truth for transport shapes.
 */
import type {
  BlockType,
  WorldKbCandidateProjection,
  WorldKbEntityProjection,
  WorldKbSourceAnchorProjection,
} from '@42ch/nexus-contracts';

/**
 * Lifecycle rendered as a promotion-state badge on every World KB node.
 *
 * Pending candidates come from `kb_extract_jobs`; confirmed/rejected/merged
 * come from the KeyBlock `status` column (entity-scope-model §5.5).
 */
export type EntityLifecycle = 'pending' | 'confirmed' | 'rejected' | 'merged';

/** Node data payload consumed by the World KB custom React Flow node. */
export interface WorldKbNodeData {
  [key: string]: unknown;
  worldId: string;
  keyBlockId?: string;
  candidateId?: string;
  jobId?: string;
  entityKind: BlockType;
  name: string;
  lifecycle: EntityLifecycle;
  version: number;
  sourceAnchorCount: number;
  computable: boolean;
  updatedAt?: string;
}

/** Edge data payload for source-anchor provenance + read-only relationships. */
export interface WorldKbEdgeData {
  [key: string]: unknown;
  relationType: 'source_anchor' | 'relationship';
  sourceAnchorIds: string[];
  confidence?: number;
  promotionState?: EntityLifecycle;
  needsReview?: boolean;
  source?: 'manual' | 'extraction';
}

/**
 * All BlockType variants that may appear as World KB entities.
 *
 * V1.123 P1: `'era'` is intentionally NOT listed here — era KeyBlocks are
 * World-scoped world-shape markers surfaced on the Timeline Brief layer only
 * (architect-locked `three-layer-architecture.md` §2 + §8). They are not
 * editable from the World KB surface (no `kb.patch_entity` write affordance
 * in the World KB inspector); Timeline Brief is their hero surface.
 */
export const WORLD_KB_BLOCK_TYPES: readonly BlockType[] = [
  'character',
  'ability',
  'scene',
  'organization',
  'item',
  'conflict',
  'info_point',
  'event',
  'species',
  'faction',
  'magic_system',
  'technology',
  'deity',
  'level',
  'economy_tier',
  'dialogue',
  'beat',
  'act',
] as const;

/**
 * Human-readable label for each BlockType (Title Case per DESIGN.md voice).
 *
 * V1.123 P1 (compiler-forced by Task 1's `BlockType` wire expansion): added
 * `era: 'Era'` so `Record<BlockType, string>` stays exhaustive. The label
 * surfaces in read-only contexts (Timeline Brief-era node, alt-view table);
 * the World KB inspector intentionally does not offer `era` in its
 * block-type selector (see `WORLD_KB_BLOCK_TYPES` above).
 */
export const BLOCK_TYPE_LABELS: Record<BlockType, string> = {
  character: 'Character',
  ability: 'Ability',
  scene: 'Scene',
  organization: 'Organization',
  item: 'Item',
  conflict: 'Conflict',
  info_point: 'Info Point',
  event: 'Event',
  species: 'Species',
  faction: 'Faction',
  magic_system: 'Magic System',
  technology: 'Technology',
  deity: 'Deity',
  level: 'Level',
  economy_tier: 'Economy Tier',
  dialogue: 'Dialogue',
  beat: 'Beat',
  act: 'Act',
  era: 'Era',
};

/**
 * Map a raw `status` string from a KeyBlock / candidate projection to the
 * lifecycle badge. Unknown / direct-insert statuses normalize to `confirmed`
 * (entity-scope-model §5.5: `manual` direct inserts render as confirmed).
 */
export function lifecycleFromStatus(status: string | undefined): EntityLifecycle {
  const s = (status ?? '').toLowerCase();
  if (s === 'pending') return 'pending';
  if (s === 'rejected') return 'rejected';
  if (s === 'merged') return 'merged';
  return 'confirmed';
}

/** True when a BlockType represents a derived/computable block kind. */
export function isComputableBlock(kind: BlockType): boolean {
  return kind === 'beat' || kind === 'act' || kind === 'economy_tier';
}

/**
 * Stable row/node id for a World KB node, prefixed by kind so entity and
 * candidate ids can never collide (`entity:<keyBlockId>` vs
 * `candidate:<candidateId>`).
 *
 * This is the SINGLE source of the prefixed format — both the alt-view row
 * keys and the canvas `selectedId` prop MUST be produced by this helper so the
 * selection-highlight contract holds. Hand-rolling the format in either place
 * caused V1.73 greploop issue 1 (raw id vs prefixed id → no highlight).
 */
export function worldKbNodeId(node: WorldKbNodeData): string {
  return node.candidateId ? `candidate:${node.candidateId}` : `entity:${node.keyBlockId}`;
}

export type {
  WorldKbCandidateProjection,
  WorldKbEntityProjection,
  WorldKbSourceAnchorProjection,
};
