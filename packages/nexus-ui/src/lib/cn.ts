import { clsx, type ClassValue } from 'clsx';
import { extendTailwindMerge } from 'tailwind-merge';

const customTwMerge = extendTailwindMerge({
  extend: {
    classGroups: {
      'font-size': [
        'text-display-32',
        'text-display-24',
        'text-display-20',
        'text-heading-32',
        'text-heading-24',
        'text-heading-20',
        'text-heading-16',
        'text-label-14',
        'text-label-12',
        'text-copy-16',
        'text-copy-14',
        'text-copy-13',
        'text-copy-12',
        'text-button-14',
        'text-button-12',
        'text-label-12-mono',
        'text-copy-13-mono',
      ],
      'font-family': ['font-display'],
      shadow: [
        'shadow-elevation-0',
        'shadow-elevation-1',
        'shadow-elevation-2',
        'shadow-elevation-3',
        'shadow-elevation-4',
        'shadow-card',
        'shadow-popover',
        'shadow-modal',
      ],
      duration: ['duration-enter', 'duration-exit', 'duration-state', 'duration-popover'],
      'min-w': [
        'min-w-canvas-node-strategy-root',
        'min-w-canvas-node-strategy-primary',
        'min-w-canvas-node-strategy-secondary',
        'min-w-canvas-node-outline-scene-beat',
        'min-w-canvas-node-default',
      ],
      w: ['w-dialog', 'w-sheet'],
      'max-w': ['max-w-dialog'],
      opacity: ['opacity-disabled'],
      'max-h': ['max-h-listbox', 'max-h-dialog'],
    },
  },
});

/**
 * Merge Tailwind classes with conditional logic.
 *
 * Standard shadcn/ui helper. `cn` is the single entry point for composing
 * component classNames so DESIGN.md tokens (Tailwind theme keys) resolve
 * correctly and conflicting utilities are de-duplicated.
 */
export function cn(...inputs: ClassValue[]): string {
  return customTwMerge(clsx(inputs));
}
