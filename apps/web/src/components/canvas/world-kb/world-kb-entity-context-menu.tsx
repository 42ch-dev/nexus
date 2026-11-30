/**
 *
 * Right-click on a canvas entity opens this menu. The only browser-available
 * action in this slice is "Connect to…", which opens the relationship inspector
 * in create mode with the source entity pre-filled.
 */
import { Link2 } from 'lucide-react';

import { MenuItem } from '@/components/ui';

export interface WorldKbEntityContextMenuProps {
  position: { x: number; y: number };
  entityName: string;
  onClose: () => void;
  onConnectTo: () => void;
}

export function WorldKbEntityContextMenu({
  position,
  entityName,
  onClose,
  onConnectTo,
}: WorldKbEntityContextMenuProps) {
  return (
    <div
      role="menu"
      aria-label={`Actions for ${entityName}`}
      style={{ left: position.x, top: position.y }}
      className="fixed z-50 min-w-[200px] rounded-popover border border-gray-alpha-400 bg-background-100 p-1 shadow-popover"
    >
      <MenuItem
        onClick={() => {
          onClose();
          onConnectTo();
        }}
        icon={<Link2 className="h-4 w-4" aria-hidden />}
      >
        Connect to…
      </MenuItem>
    </div>
  );
}
