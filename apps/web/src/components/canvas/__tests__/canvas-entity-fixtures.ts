import type { WorldKbEntityProjection } from '@42ch/nexus-contracts';

import { eraEntity as eraEntityInWorld } from './layer-fixtures';

/**
 * `layer-fixtures.eraEntity` pinned to `world-7` — the World every canvas
 * suite mounting `TimelineCanvas` / `WorkTimelineCanvas` here reads.
 */
export function eraEntity(
  overrides: Partial<WorldKbEntityProjection> &
    Pick<WorldKbEntityProjection, 'key_block_id' | 'canonical_name'>,
): WorldKbEntityProjection {
  return eraEntityInWorld('world-7', overrides);
}
