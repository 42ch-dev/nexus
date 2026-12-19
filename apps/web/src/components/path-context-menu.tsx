/**
 *
 * Contract: `docs/specs/surfaces/desktop-shell.md` §9 authoritative path guard
 * and file actions (Copy path remains browser clipboard behavior). Entry
 * order: **Copy Path** (browser + desktop) → **Open With…** (desktop only) →
 * **Reveal in Finder** (desktop only). Browser build renders Copy Path only —
 * **no greyed-out teasing** of unavailable native actions. The historical
 * record of the retired spec is `.agents/adr/archived/feature/2026-10-22-web-ui-design-requirements-historical-notes.md`.
 *
 * Desktop actions are surfaced only when {@link useDesktopCapabilities} returns a
 * non-null capability object (i.e. inside the desktop shell). The authoritative
 * runtime path guard lives in the desktop `open_with` / `reveal_in_finder`
 * commands (`apps/desktop-electron`); a rejection is surfaced here as
 * plain-language copy (`Path not opened. The file is outside the active workspace.`).
 *
 * `useContextMenu` extracts the open/close + Escape/click-away handling so both
 * the body view and the outline editor share one menu implementation.
 */
import { useCallback, useEffect, useState } from 'react';
import { Copy, ExternalLink, FolderSearch } from 'lucide-react';

import { useTranslation } from 'react-i18next';
import { MenuItem } from '@/components/ui';
import { useDesktopCapabilities } from '@/lib/client-context';
import { useToast } from '@/lib/use-toast';
import { errorMessage } from '@/lib/error-message';
import type { DesktopCapabilityError } from '@/lib/nexus';

interface MenuPosition {
  x: number;
  y: number;
}

/**
 * Shared right-click menu state: position, open flag, and the click-away /
 * Escape listeners that close it. Both chapter surfaces use this so the menu
 * behavior is identical.
 */
export function useContextMenu() {
  const [open, setOpen] = useState(false);
  const [position, setPosition] = useState<MenuPosition>({ x: 0, y: 0 });

  const openMenu = useCallback((event: React.MouseEvent) => {
    event.preventDefault();
    setPosition({ x: event.clientX, y: event.clientY });
    setOpen(true);
  }, []);

  useEffect(() => {
    if (!open) return;
    function close() {
      setOpen(false);
    }
    function handleKeyDown(event: KeyboardEvent) {
      if (event.key === 'Escape') close();
    }
    window.addEventListener('click', close, { once: true });
    window.addEventListener('keydown', handleKeyDown);
    return () => {
      window.removeEventListener('click', close);
      window.removeEventListener('keydown', handleKeyDown);
    };
  }, [open]);

  return { open, position, openMenu, close: () => setOpen(false) } as const;
}

function isOutsideWorkspaceError(err: unknown): boolean {
  return (
    err !== null &&
    typeof err === 'object' &&
    (err as DesktopCapabilityError).code === 'path_outside_workspace'
  );
}

interface PathContextMenuProps {
  /** Workspace-relative or absolute path to act on (e.g. body_path / outline_path). */
  path: string;
  /** Label shown above the path preview (e.g. "Body path"). */
  pathLabel: string;
  /** Menu anchor position (clientX / clientY). */
  position: MenuPosition;
  /** Called when any item fires or the menu loses focus. */
  onClose: () => void;
  /** aria-label for the menu region (per-surface). */
  regionLabel?: string;
}

/**
 * Render the path context menu. The parent controls `position` + `onClose`
 * (typically via {@link useContextMenu}); this component owns the action
 * handlers + desktop-gated entry rendering.
 */
export function PathContextMenu({
  path,
  pathLabel,
  position,
  onClose,
  regionLabel = 'Path context menu',
}: PathContextMenuProps) {
  const desktop = useDesktopCapabilities();
  const { t: commonT } = useTranslation('common');
  const { toast } = useToast();

  async function copyPath() {
    try {
      await navigator.clipboard.writeText(path);
      toast({ variant: 'success', title: commonT('toast.pathCopied') });
    } catch {
      toast({
        variant: 'error',
        title: commonT('toast.pathNotCopied'),
        description: commonT('toast.pathNotCopiedDescription'),
      });
    }
    onClose();
  }

  async function runNative(
    action: 'openWith' | 'revealInFinder',
    successKey: string,
    errorKey: string,
  ): Promise<void> {
    if (!desktop) return; // defended by conditional render; belt-and-suspenders.
    try {
      await desktop[action](path);
      toast({ variant: 'success', title: commonT(successKey) });
    } catch (err) {
      const title = isOutsideWorkspaceError(err)
        ? commonT('toast.pathNotOpened')
        : commonT(errorKey);
      toast({ variant: 'error', title, description: errorMessage(err) || commonT('toast.actionFailed') });
    }
    onClose();
  }

  return (
    <div
      role="menu"
      aria-label={regionLabel}
      style={{ left: position.x, top: position.y }}
      className="fixed z-50 min-w-[200px] rounded-popover border border-gray-alpha-400 bg-background-100 p-1 shadow-popover"
    >
      <MenuItem onClick={() => void copyPath()} icon={<Copy className="h-4 w-4" aria-hidden />}>
        {commonT('pathContextMenu.copyPath')}
      </MenuItem>
      {desktop && (
        <>
          <MenuItem
            onClick={() => void runNative('openWith', 'toast.openedInEditor', 'toast.couldNotOpenEditor')}
            icon={<ExternalLink className="h-4 w-4" aria-hidden />}
          >
            {commonT('pathContextMenu.openWith')}
          </MenuItem>
          <MenuItem
            onClick={() => void runNative('revealInFinder', 'toast.revealedInFinder', 'toast.couldNotRevealInFinder')}
            icon={<FolderSearch className="h-4 w-4" aria-hidden />}
          >
            {commonT('pathContextMenu.revealInFinder')}
          </MenuItem>
        </>
      )}
      {path && (
        <div className="px-3 py-2" aria-hidden>
          <span className="block max-w-[320px] truncate text-copy-13-mono text-gray-900" title={path}>
            {pathLabel}: {path}
          </span>
        </div>
      )}
    </div>
  );
}
