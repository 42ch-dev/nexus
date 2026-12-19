# @42ch/nexus-ui

Nexus brand assets, design tokens, theme helpers, **React brand components** (`<NexusLogo>`, `<NexusMark>`), and **presentational UI primitives** (`<Button>`, `<Badge>`, `<Card>`, `<Input>`, `<Label>`, `<Textarea>`, `<Select>`, `<Tabs>`). Ships as a workspace package consumed by `apps/web`.

## Install (workspace)

```bash
pnpm add @42ch/nexus-ui --workspace
```

## Public exports

| Entry | Description |
|-------|-------------|
| `@42ch/nexus-ui` | Brand token constants (`brandColors`, `logoVariants`, `logoSquareVariants`, `logoCompactMarkHeightPx`, sizing guidance) + React components (`<NexusLogo>`, `<NexusMark>`, promoted UI primitives, `cn`) |
| `@42ch/nexus-ui/tokens` | Same token module (direct import) |
| `@42ch/nexus-ui/theme.css` | Brand CSS custom properties (`--nexus-brand-*`) |
| `@42ch/nexus-ui/assets/logos/logo-primary.svg` | Plain wide primary timeline mark (no plate) |
| `@42ch/nexus-ui/assets/logos/logo-white-bg.svg` | Plain wide mark for light surfaces (no plate) |
| `@42ch/nexus-ui/assets/logos/logo-primary-square.svg` | Square deep-blue plate lockup (sidebar, compose source) |
| `@42ch/nexus-ui/assets/logos/logo-white-bg-square.svg` | Square white plate lockup |
| `@42ch/nexus-ui/assets/logos/logo-white.svg` | Timeline mark — dark-gray→white gradient for dark heroes / ink titlebar |
| `@42ch/nexus-ui/assets/logos/logo-mono.svg` | Timeline mark — light-gray→black gradient (static) |
| `@42ch/nexus-ui/assets/logos/logo-text.svg` | Wordmark — lowercase `nexus` (`currentColor`) |

### Promoted primitives

| Component | Import | Variants | Notes |
|-----------|--------|----------|-------|
| `NexusLogo` | `import { NexusLogo } from '@42ch/nexus-ui'` | `variant`, `src`, `size?`, `label?`, `className?`, `draggable?` | Bundler-agnostic `<img>`; plate lockups + wide marks + wordmark; set `draggable={false}` in titlebar chrome to avoid native image ghost-drag |
| `NexusMark` | `import { NexusMark } from '@42ch/nexus-ui'` | `size`, `label`, `className` | Inline timeline mark; `currentColor`; height-driven / `w-auto` |
| `Button` | `import { Button } from '@42ch/nexus-ui'` | `variant` (`primary`, `secondary`, `tertiary`, `destructive`) + `size` (`tiny`, `small`, `default`, `large`) + `asChild` | Presentational only; primary uses blue-700/800/900 with theme-split label contrast |
| `Badge` | `import { Badge } from '@42ch/nexus-ui'` | `variant` (`neutral`, `running`, `queued`, `warning`, `error`, `preset`) + `tone` (`soft`, `solid`; default `soft`) | 24px status pill; soft = tinted fill + strengthened border; solid = semantic fill + high-contrast text (opt-in) |
| `Card` | `import { Card, CardHeader, CardTitle, CardDescription, CardContent } from '@42ch/nexus-ui'` | Five related sub-primitives; no variant axis | `Card` wraps content with border + shadow; `CardHeader`/`CardContent` layout helpers |
| `Input` | `import { Input } from '@42ch/nexus-ui'` | `invalid?: boolean` + native input attrs | V1.100 form-field contract; app owns id/describedby/copy |
| `Label` | `import { Label } from '@42ch/nexus-ui'` | Native label attrs (`htmlFor`) | Presentational `<label>`; app owns association IDs |
| `Textarea` | `import { Textarea } from '@42ch/nexus-ui'` | `invalid?: boolean` + native textarea attrs | Same invalid/`aria-invalid` pattern as Input |
| `Select` | `import { Select } from '@42ch/nexus-ui'` | `invalid?: boolean` + native select attrs | V1.101 native `<select>`; app owns `<option>` children; no Radix compound parts |
| `Tabs` | `import { Tabs, TabsList, TabsTrigger, TabsContent } from '@42ch/nexus-ui'` | Controlled (`value` + `onValueChange`) or uncontrolled (`defaultValue`) compound | V1.137 React context tabs; a11y roles on list/trigger/panel; TabsTrigger has no disabled prop |
| `Toast` | `import { ToastProvider, Toaster, useToast } from '@42ch/nexus-ui'` | `toast(input)` returns id; `dismiss(id)` removes; variants success/error/warning/info | Context-driven queue with body portal; no action-CTA or update API |
| `TransportErrorBlock` | `import { TransportErrorBlock } from '@42ch/nexus-ui'` | `kind` + optional `onRetry` / `onOpenSettings` callbacks | Six transport-failure kinds; compact text-link CTAs (not filled Button) |
| `RunFormFields` | `import { RunFormFields } from '@42ch/nexus-ui'` | Schema-driven invocation form; caller-owned `values` / `onChange` / `copy` | Derives entity pickers, enum selects, booleans, numbers, strings; unsupported kinds noted |
| `EntityPickerField` | `import { EntityPickerField } from '@42ch/nexus-ui'` | `entries`, `value`, `onChange`, optional `disabled` / `invalid` | Single-entity picker; empty-state when no entries |
| `ProposalSections` | `import { ProposalSections } from '@42ch/nexus-ui'` | `proposals`, `copy`, optional event selection callbacks | Run proposal inspector: report, knowledge updates, timeline events, new knowledge |
| `RunStatusBadge` | `import { RunStatusBadge } from '@42ch/nexus-ui'` | `status` + caller-owned `label` | Maps wire lifecycle status to semantic Badge variant |
| `RunsTable` | `import { RunsTable } from '@42ch/nexus-ui'` | `rows`, `copy`, optional `onOpenRun` | Runs history table; empty state when no rows |
| `ComputeResultNodeChrome` | `import { ComputeResultNodeChrome } from '@42ch/nexus-ui'` | Resolved strings + optional `runId` | Narrative-layer compute node body chrome |
| `ComputeInspectorSections` | `import { ComputeInspectorSections } from '@42ch/nexus-ui'` | Module/report/params/affected/run sections; optional `onOpenRun` | Compute result node inspector content |
| `Dialog` | `import { Dialog, DialogTrigger, DialogClose, DialogContent } from '@42ch/nexus-ui'` | Radix root/trigger/close + `DialogContent` (`title`, `description?`, `closeLabel?`, `bodyClassName?`, `className?`, `children`) | Modal dialog surface; caller owns open state; `closeLabel` sets the close-control aria-label (default "Close dialog") |
| `Sheet` | `import { Sheet, SheetTrigger, SheetClose, SheetContent } from '@42ch/nexus-ui'` | Radix root/trigger/close + `SheetContent` (`title`, `description?`, `closeLabel?`, `side?: 'end'`, `className?`, `children`) | End-side sheet surface; caller owns open state; `side` supports `'end'` |
| `Spinner` | `import { Spinner } from '@42ch/nexus-ui'` | `className?` | `Loader2` rotating icon (`aria-hidden`) |
| `LoadingState` | `import { LoadingState } from '@42ch/nexus-ui'` | `label?` (default `'Loading…'`) | Spinner + loading copy; caller-owned label |
| `EmptyState` | `import { EmptyState } from '@42ch/nexus-ui'` | `title`, `description?`, `action?`, `className?` | Centered empty-state display with optional action slot |
| `ErrorState` | `import { ErrorState } from '@42ch/nexus-ui'` | `title?` (default `'Could not load this view'`), `description?`, `onRetry?`, `retryLabel?` (default `'Try again'`) | `role="alert"` error surface; caller-owned copy and retry |
| `UnavailableState` | `import { UnavailableState } from '@42ch/nexus-ui'` | `title`, `description?`, `onRetry?`, `retryLabel?`, `action?`, `className?` | Neutral unavailable/idle state (not `ErrorState` framing); optional retry/action |
| `Table` | `import { Table, TableHeader, TableBody, TableRow, TableHead, TableCell } from '@42ch/nexus-ui'` | Native table/section/row/head/cell attrs + `ref`; `className?` | Token-styled table primitives with horizontal overflow wrapper; no data logic |
| `EmptyCreateCard` | `import { EmptyCreateCard } from '@42ch/nexus-ui'` | `icon` (`LucideIcon`), `title`, `description`, `onClick`, `disabled?`, `titleAttr?`, `className?` | Full-width empty-index create card CTA; caller-owned copy/icon |
| `ListStateContainer` | `import { ListStateContainer } from '@42ch/nexus-ui'` | `status` (`loading`, `error`, `empty`, `ready`) + `retry?`, `emptyAction?`, `emptyHint?`, `emptyTitle?`, `loadingLabel?`, `errorTitle?`, `retryLabel?` | Four-branch list container composing States; renders `children` only on `ready` |
| `ConfirmDialog` | `import { ConfirmDialog } from '@42ch/nexus-ui'` | `open`, `onOpenChange`, `title`, `description?`, `confirmLabel`, `cancelLabel`, `closeLabel?`, `destructive?`, `pending?`, `onConfirm` | Confirmation over Dialog + Button; `pending` disables actions and shows Spinner; close guarded while pending |
| `FormDialog` | `import { FormDialog } from '@42ch/nexus-ui'` | `open`, `onOpenChange`, `title`, `description?`, `children`, `onSubmit?`, `submitLabel`, `cancelLabel`, `closeLabel?`, `pending?`, `error?` | Form-in-modal over Dialog + Button; native form submit with pending guard and inline error slot |
| `FormSection` | `import { FormSection } from '@42ch/nexus-ui'` | `title`, `description?`, `error?`, `children`, `className?` | Fieldset/legend form section chrome with optional description and `role="alert"` error slot |
| `ListPageLayout` | `import { ListPageLayout } from '@42ch/nexus-ui'` | `title`, `description?`, `filters?`, `actions?`, `footer?`, `children`, `className?` | List-page chrome: header copy/actions, filters row, results region, footer slot |
| `SettingsSection` | `import { SettingsSection } from '@42ch/nexus-ui'` | `title`, `description?`, `children`, `className?` | Fieldset/legend settings section chrome with optional description |
| `SettingRow` | `import { SettingRow } from '@42ch/nexus-ui'` | `label`, `htmlFor?`, `hint?`, `children`, `className?` | Label/control/hint row; caller wires `aria-describedby` to its hint id |
| `SettingsLayout` | `import { SettingsLayout } from '@42ch/nexus-ui'` | `sections` (`{ id, label, icon }[]`), `activeId`, `onNavigate`, `hiddenIds?`, `navLabel`, `title?`, `helper?`, `children`, `className?` | Settings nav rail + outlet; caller owns section registry, active state, URL/state, and copy |
| `ListDetailShell` | `import { ListDetailShell } from '@42ch/nexus-ui'` | `list`, `detail`, `className?` | Responsive master/detail split (`360px` detail at `lg`); caller-owned regions, no open/close state |
| `FieldRow` | `import { FieldRow } from '@42ch/nexus-ui'` | `label`, `value?`, `className?` | Read-only label/value row; hides when `value` is `null`/`undefined`/`''` |
| `DetailCard` | `import { DetailCard } from '@42ch/nexus-ui'` | `title`, `description?`, `children`, `className?` | Detail panel chrome over Card primitives; caller-owned title/description and body |

All primitives are named root exports — no deep subpath imports. Variant helpers (`buttonVariants`, `badgeVariants`) are internal implementation details; do not import them from the package.

### Unpromoted components

Components that have NOT been promoted to `@42ch/nexus-ui` remain in `apps/web/src/components/ui/` and can be imported through the project-local `@/components/ui` alias.

PNG provenance (`logo-primary.png`, `logo-white-bg.png`, `logo-mono.png`, `logo-text.png`, `logo-variants-*.png`) lives under `assets/logos/` (Git LFS). **Consumers should use SVG variants**, not PNGs, in product UI.

## Logo variant selection

**Plain vs square:** `logoVariants` maps to **wide plain marks** (no plate). `logoSquareVariants` maps to **square plate lockups** (`*-square.svg`). Do not substitute plain marks for plate lockups or vice versa.

Plate lockups (`logoSquareVariants`) are **square**. Plain marks (`logoVariants`) and `<NexusMark>` are **wide** (`viewBox` 284×28) — size by **height**; width is auto.

**Compact mark scale:** `logoCompactMarkHeightPx` (14px) is the shared SSOT for titlebar, Brand hero mini marks, and app-icon inner scale (−30% from `logoShellHeightPx` 20px). Sidebar plate lockups use `logoShellHeightPx`.

| Surface | Variant | File | Notes |
|---------|---------|------|-------|
| Sidebar / header plate | Square primary | `logo-primary-square.svg` | Deep-blue plate at `logoShellHeightPx` (20px) |
| Ink titlebar compact mark | Plain white | `logo-white.svg` | At `logoCompactMarkHeightPx` (14px) — not the plate lockup |
| Light/white plate only | Square white-bg | `logo-white-bg-square.svg` | Square plate when deep-blue is wrong |
| Plain timeline mark | Plain primary | `logo-primary.svg` | Wide mark without plate |
| Dark hero / photography | Plain white | `logo-white.svg` | Dark-gray→white gradient |
| Static grayscale lockup | Plain mono | `logo-mono.svg` | Baked gradient |
| Inline UI (buttons, badges, list rows) | Tintable | `<NexusMark>` | Set `color` on parent; inherits via `currentColor` |
| Wordmark lockup | Text | `logo-text.svg` | Lowercase `nexus`; `currentColor` |
| Desktop app icon compose | Square primary | `logo-primary-square.svg` | Opaque squircle plate on 1024×1024 canvas (6% inset, 22% radius); no transparent inset |

### Accessibility

- **Alt text**: use `alt="Nexus"` on `<img>`; inline SVGs include `<title>` for screen readers.
- **Minimum size**: 24px height (`logoMinSizePx` in tokens). Below this, node detail may be lost.
- **Clear space**: keep padding ≥ 25% of logo height on all sides.
- **Contrast**: square `logo-primary-square` for plate lockups; plain marks for wide timeline usage. Use `logo-white-bg-square` only on light/white plates; `logo-white` on dark heroes and ink titlebar.

## Runtime dependencies

The package carries its own runtime dependencies for class composition and primitive behavior:

| Dependency | Role | Why package dep (not peer) |
|------------|------|---------------------------|
| `class-variance-authority` | Variant API (`cva`, `VariantProps`) | Non-singleton — each consumer can ship its own instance |
| `@radix-ui/react-slot` | `asChild` pattern in `Button` | Non-singleton — no shared Radix context needed |
| `clsx` + `tailwind-merge` | Internal `cn` helper for class de-duplication | Non-singleton; package-local configuration with DESIGN.md token class-group extension |

`react` (>=19) and `react-dom` (>=19) remain peer dependencies — consumers supply their own React instance.

## Usage examples

### TypeScript tokens

```ts
import { brandColors, logoVariants, logoSquareVariants, logoCompactMarkHeightPx } from '@42ch/nexus-ui';

const plateLockup = logoSquareVariants.primary;
const titlebarMarkHeight = logoCompactMarkHeightPx;
const accent = brandColors.cyan;
```

### CSS theme

```css
@import '@42ch/nexus-ui/theme.css';

.shell-header {
  color: var(--nexus-brand-deep-blue);
}
```

### Promoted primitives

```tsx
import { Button, Badge, Card, CardHeader, CardTitle, CardDescription, CardContent } from '@42ch/nexus-ui';

// Button with theme-split primary (light: ink fill; dark: cyan fill)
<Button variant="primary" size="large">Create</Button>
<Button variant="tertiary" asChild>
  <a href="/settings">Settings</a>
</Button>

// Badge with semantic status variants (default tone=soft)
<Badge variant="running">Running</Badge>
<Badge variant="error">Failed</Badge>
// Opt-in solid / emphasis tone
<Badge tone="solid" variant="running">Running</Badge>

// Card with sub-primitives
<Card>
  <CardHeader>
    <CardTitle>Project Overview</CardTitle>
    <CardDescription>Last updated 2 hours ago</CardDescription>
  </CardHeader>
  <CardContent>
    <p>Your works are ready.</p>
  </CardContent>
</Card>
```

### Brand components

```tsx
import { NexusLogo, NexusMark } from '@42ch/nexus-ui';

// The consumer resolves the SVG URL through its own bundler.
// In a Vite project, importing an SVG yields a URL string:
import logoPrimarySquare from '@42ch/nexus-ui/assets/logos/logo-primary-square.svg';
import logoText from '@42ch/nexus-ui/assets/logos/logo-text.svg';

function AppShell() {
  // Sidebar plate lockup — square asset at logoShellHeightPx.
  return <NexusLogo variant="primary" src={logoPrimarySquare} size={20} />;
}

// Titlebar chrome: compact plain mark on ink (apps/web: NexusInkLogo wrapper).
import logoWhite from '@42ch/nexus-ui/assets/logos/logo-white.svg';
import { logoCompactMarkHeightPx } from '@42ch/nexus-ui';

function TitlebarLogo() {
  return (
    <NexusLogo
      variant="white"
      src={logoWhite}
      size={logoCompactMarkHeightPx}
      draggable={false}
    />
  );
}

// Wordmark (currentColor — set color on parent for light/dark):
function Wordmark() {
  return (
    <span style={{ color: '#FFFFFF' }}>
      <NexusLogo variant="text" src={logoText} size={28} />
    </span>
  );
}

// Inline mono timeline mark — inherits color via `currentColor` (no SVG asset needed):
function Badge() {
  return (
    <span style={{ color: '#0D2B3E' }}>
      <NexusMark size={24} className="w-auto" />
    </span>
  );
}
```

**Why `<NexusLogo>` takes a `src` prop.** The package itself cannot bundle SVG assets — its build tool (`tsup` / `esbuild`) does not resolve `.svg` imports. Making SVG resolution the *consumer's* responsibility keeps the package bundler-agnostic: any consumer (Vite, webpack, Rollup, etc.) imports the SVG file through its own loader and passes the resulting URL. `<NexusMark>` sidesteps this by inlining timeline geometry as hand-authored JSX. See `AGENTS.md` § *Component export strategy*.

### Raw SVG URL (without the React component)

If you want the logo asset without the component wrapper — for example, a plain `<img>` in a non-React surface — import the SVG directly:

```ts
import nexusPlate from '@42ch/nexus-ui/assets/logos/logo-primary-square.svg';

// <img src={nexusPlate} alt="Nexus" height={20} style={{ width: 'auto' }} />
```

## Cross-surface compatibility

- Export paths are stable public API — future `nexus-platform` and other surfaces should import only documented entries.
- Do not deep-import `src/` or undocumented paths.
- Full brand token SSOT: root `DESIGN.md` / `DESIGN.dark.md` — all app surfaces consume these directly.

## Development

```bash
pnpm --filter @42ch/nexus-ui run build
pnpm --filter @42ch/nexus-ui run typecheck
```

## Roadmap

### Current API (0.2.0)

- **React brand components**: `<NexusLogo variant="..." src="...">` (presentational, explicit variant, `<img>`-based) and `<NexusMark>` (inline mono SVG, `currentColor`). React 19+ peer deps.
- **UI primitives**: `<Button>`, `<Badge>`, `<Card>`, `<Input>`, `<Label>`, `<Textarea>`, `<Select>`, `<Tabs>`, `<Toast>`, `<TransportErrorBlock>`, compute Run Studio composites (`RunFormFields`, `EntityPickerField`, `ProposalSections`, `RunStatusBadge`, `RunsTable`), and compute Timeline composites (`ComputeResultNodeChrome`, `ComputeInspectorSections`) — pure presentational, token-driven, compatible with `apps/web`. Variant helpers stay internal; no deep subpath exports.
- **Class composition**: package-local `cn` helper with DESIGN.md token class-group extension via `tailwind-merge` (public `cn` export).

### Deferred

- Layout primitives (Header/Sidebar/RootLayout) — coupled to app routing/state.
- npm publish (workspace-only for now).
- ThemeProvider consolidation into this package.
- Field groups / FormField composition — out of package scope (app-owned).
- Radix compound Select (Trigger/Value/Item) — separate future plan if needed.
