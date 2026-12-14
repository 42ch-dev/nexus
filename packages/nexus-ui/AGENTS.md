# @42ch/nexus-ui — AGENTS.md

Publishable npm workspace package for Nexus brand assets, design tokens, theme CSS, **React brand components** (`<NexusLogo>`, `<NexusMark>`, retained specimen `<NexusLogoVariant>`), and V1.99-approved pure presentational primitives. V1.83 shipped the assets/tokens/theme foundation; V1.87 promoted the package to a React component library (adds `react` / `react-dom` as peer deps); V1.99 may promote a small UI primitive batch under the component-promotion boundary.

## Promotion list (per-plan audit trail)

Every primitive promoted into this package is recorded here with: component name, the plan/spec that approved the promotion, and the date. New promotions append a row; existing rows are not rewritten unless the API breaks.

| Component | Plan / Spec | Date | Notes |
|-----------|-------------|------|-------|
| `<NexusLogoVariant>` | `2026-07-22-vi-logo-upgrade` T2 | 2026-07-22 | Timeline specimens (`elegant` \| `nature` \| `parchment` \| `scifi`), retained after the gallery that rendered them was retired; no live surface uses them. Palette props / `logoVariantPalettes` defaults; no SVG assets; not a runtime theme switcher. |
| `<Button>`, `<Badge>`, `<Card>` (+ sub-primitives) | V1.99 P0 | 2025-04 | First presentational batch. CVA + token-driven. |
| `<Input>`, `<Label>`, `<Textarea>` | V1.100 P2 | 2025-04 | Form-field presentational slice. |
| `<Select>` | V1.101 P2 | 2025-05 | Native Select presentational. |
| `<Toast>` (`ToastProvider` / `Toaster` / `useToast`) | V1.106 P0 | 2025-05 | Presentational toast primitives. |
| `<TransportErrorBlock>` | V1.129 P1 — `transport-error-ux.md` | 2026-07-21 | Pure presentational transport-failure block. Props: `kind`, `onRetry?`, `onOpenSettings?`, `detail?`, `title?`. No `react-i18next` import; CTA matrix driven by `kind`. |
| `<Tabs>` (`TabsList` / `TabsTrigger` / `TabsContent`) | V1.137 P2 — `p2-tabs-nexus-ui-promotion` | 2026-07-23 | React context compound; controlled + uncontrolled. Ported from `apps/web/src/components/ui/tabs.tsx`; package `cn` only. HubTabBar out of scope. |
| `<RunStatusBadge>`, `<EntityPickerField>`, `<RunFormFields>`, `<ProposalSections>`, `<RunsTable>` | V1.147 P1 — `2026-07-31-v1.147-p1-compute-run-studio-modules` T2 | 2026-07-31 | Compute Run Studio primitive set. Pure presentational: data + caller-owned copy + callbacks; structural mirrors only (no wire-contract imports). Studio fixture: `compute-run-studio.tsx` (Components → Run Studio). |
| `<ComputeResultNodeChrome>`, `<ComputeInspectorSections>` | V1.147 P2 — `2026-07-31-v1.147-p2-compute-on-timeline` T2 | 2026-08-01 | compute-on-Timeline primitive set (behavior spec §5). `ComputeResultNodeChrome` = Narrative node body (Cpu icon + kind pill + provenance chip + module/run meta; composes with the app `NodeChromeShell` — RF wrapper stays App-local per V1.124 extract pattern). `ComputeInspectorSections` = node inspector content (module + version + provenance + report/params digests + affected knowledge + Run id + Open Run affordance; provenance renders in every state). Pure presentational; caller-owned copy/callbacks. Studio fixture: `timeline-compute.tsx` (Components → Compute Timeline). |
| `<Dialog>`, `<Sheet>`, `<States>` (`Spinner` / `EmptyState` / `LoadingState` / `ErrorState` / `UnavailableState`), `<Table>`, `<EmptyCreateCard>` | `20261022-ui-library-teardown` T2 | 2026-10-22 | V1.148 P1 keep-web batch. Radix-dialog surfaces + states + data-table primitives + empty-create CTA card. Pure presentational; package owns defaults, app wrappers inject locale-aware copy via `??` (`closeLabel`, loading/error title, retry label) with caller override. |
| `<ListStateContainer>`, `<ConfirmDialog>`, `<FormDialog>` / `<FormSection>` | `20261022-ui-library-teardown` T3 | 2026-10-22 | V1.149 P1 L2 pattern batch. Async-state machine wrapper + confirmation and form-in-modal patterns over the promoted Dialog/Button primitives. Pending-close guard (Escape/outside/X funnel through a guarded `onOpenChange`), always-`preventDefault` submit wrapper with pending intercept, caller-owned `closeLabel` copy prop with English fallback. |
| `<ListPageLayout>` | `v1218-batch3-patterns` T1 | 2026-10-22 | V1.150 P1 L2 pattern. List-page chrome over the promoted Card primitives (header copy + actions, filters row, results region, load-more footer). Pure presentational: caller-owned copy (`title`, `description?`) and slots (`filters?`, `actions?`, `children`, `footer?`); the caller composes `ListStateContainer`/`Table` in `children` — no status/copy prop tunneling, no query/router/i18n deps. |
| `<SettingsSection>`, `<SettingRow>`, `<SettingsLayout>` | `v1218-batch3-patterns` T2 | 2026-10-22 | V1.150 P2 L2 pattern family. SettingsSection = section chrome parallel to FormSection minus `error` (fieldset/legend, caller copy `title`/`description?`, caller-owned cards/forms). SettingRow = label/control/hint row (`label`, `htmlFor?` → Label a11y, `hint?`, caller-owned control; caller owns aria-describedby). SettingsLayout = settings nav rail + outlet promoted from the app frame: caller-owned `sections` registry (id/label/icon), `activeId`/`onNavigate`, `hiddenIds?` entrance filter, `navLabel`, optional page chrome `title?`/`helper?`. Typed registry, URL aliasing, section renderers stay app-side; no query/router/i18n deps. |
| `<ListDetailShell>`, `<FieldRow>`, `<DetailCard>` | `v1218-batch3-patterns` T3 | 2026-10-22 | V1.150 P3 L2 pattern family. ListDetailShell = fixed-width responsive master/detail split (stack below lg, `lg:grid-cols-[minmax(0,1fr)_360px]`), caller-owned `list`/`detail` regions, no open/close state and no drag-resize (contract amendment vs prototype rev 1). FieldRow = read-only label/value row, null-hide on null/undefined/`''` value. DetailCard = detail panel chrome over the promoted Card primitives (caller `title`, optional `description?`, FieldRow groups in `children`). HubCard NOT promoted — kept app-side per plan D5 (single consumer); no query/router/i18n deps. |

A promotion entry alone is not sufficient — the workflow in root `AGENTS.md` (UI Component Policy) must be followed: design-contract review first → package promotion → app wiring.

## Purpose

- Canonical SVG logo variants and PNG source provenance (LFS)
- Machine-consumable brand token constants (`src/tokens.ts`)
- Optional CSS custom properties (`theme.css`)
- React brand primitive components (`<NexusLogo>`, `<NexusMark>`, retained specimen `<NexusLogoVariant>`) — presentational only, no theme context / atmosphere switcher
- Approved React UI primitives that are pure presentational, token-driven, and reusable across `apps/web`

## Boundaries

### Two-tier model vs this package (V1.128)

`@42ch/nexus-ui` holds **only promoted primitives** — brand VI plus plan-approved pure presentational React (Button, Badge, Card, Input, Label, Textarea, Select, Toast, `cn`, logos).

| Import elsewhere | Lives in this package? | Notes |
| --- | --- | --- |
| `@42ch/nexus-ui` | **Yes** | Public named exports only — not every UI symbol in Nexus |
| `@web-ui/*` | **No** | Transitional mirror of unpromoted `apps/web/src/components/ui/*` |
| `@web-layout/*`, `@web-canvas/*`, `@web-setup/*`, `@web-settings/*`, `@web-global-timeline/*`, `@web-shell/*` | **No** | Design Studio Vite aliases to `apps/web` presentational extracts — product chrome, not package candidates unless a plan promotion list says otherwise |

**Do not** assume “import everything from nexus-ui.” App shell, canvas chrome, setup compositions, and settings section bodies stay in `apps/web` (surfaced in Studio via `@web-*`) until an explicit promotion decision.

- **Consumer wrappers** under `apps/web/src/components/ui/` that re-export from this package (`button.tsx`, `badge.tsx`, `card.tsx`, `input.tsx`, `label.tsx`, `textarea.tsx`, `select.tsx`, `tabs.tsx`) **must not** import `clsx`, `class-variance-authority`, `tailwind-merge`, `@/lib/*`, or deep-import `@42ch/nexus-ui/src/*`. The package is the sole class-merge authority (`cn`). Enforced by `tooling/check-ui-guardrails.sh` (CI job `ui-guardrails`).

- **Must not** import from `apps/web`, `nexus-platform`, app aliases, daemon clients, app routing/state, desktop IPC, or localStorage
- **Must not** export product screens, layout shells, Web-only primitives, data-aware controls, or app chrome
- **May** export plan-approved presentational primitives only when the active plan/spec records the component in the promotion list
- **Must not** duplicate the full DESIGN.md token contract — root `DESIGN.md` / `DESIGN.dark.md` own normative cross-app tokens; this package references token-backed class names and keeps only the existing brand primitive slice in `theme.css`
- **Must not** import `.svg` files in package source — tsup/esbuild cannot resolve `.svg` imports. Components that need SVG assets use consumer-provided `src` prop (NexusLogo) or hand-authored JSX (NexusMark) for bundler-agnostic portability.
- **Must not** import `.png` or other runtime assets from component source. Keep assets behind documented public asset exports or consumer-resolved `src` props.
- **Must** own its own `cn` helper (`clsx` + `tailwind-merge` with DESIGN.md token class-group extension) for class composition. It **must not** import from `apps/web/src/lib/utils.ts` or any app-local utility.

## Dependencies

- **Runtime/peer**: `react` (>=18), `react-dom` (>=18) — peer deps only (consumers ship React)
- **Runtime/package deps**: non-singleton implementation helpers are allowed only when imported by promoted primitives (for example `class-variance-authority`, `@radix-ui/react-slot`, `clsx`, `tailwind-merge`, `lucide-react` for icon imports such as the Toast leading icons). Do not make these peer dependencies unless consumers must share a singleton instance.
- **Dev-only**: `typescript`, `tsup`, `@types/react`, `@types/react-dom`, package tests
- Consumers: `apps/web` (workspace); future external surfaces via public exports

## Asset policy

| Asset type | Storage | Role |
|------------|---------|------|
| `assets/logos/*.png` | Git LFS | Source/provenance references only |
| `assets/logos/*.svg` | Normal git text | App-consumable canonical marks |

## Public exports

Documented in `package.json` `exports` and `README.md`. Do not rely on undocumented internal paths.

### V1.99 primitive export strategy

- First-batch primitives use named exports from `@42ch/nexus-ui` through `src/index.ts`.
- Do not add per-component deep public subpaths unless the active plan explicitly locks that API.
- Keep `src/components/*` internal; consumers must not deep-import package source files.
- If apps need app-specific behavior, keep a thin wrapper in the app and import the presentational primitive from the package.

### Component export strategy

- **`<NexusLogo>`**: bundler-agnostic — accepts `src` prop (consumer resolves SVG URL through their bundler, e.g. Vite). Does not import `.svg` files. Variants: `primary` \| `whiteBg` \| `white` \| `mono` \| `text`. **Asset split:** plain marks (`logoVariants`) vs square plates (`logoSquareVariants` / `*-square.svg`). Sidebar plate → `logo-primary-square.svg`; ink titlebar → plain `logo-white.svg` at `logoCompactMarkHeightPx`. **Wordmark rule:** when the UI needs Nexus logo text, always use `variant="text"` + `logo-text.svg` (apps/web: `NexusTextLogo`) — never UI-font typesetting as a brand substitute.
- **`<NexusMark>`**: hand-authored wide timeline SVG JSX (no asset import) — inherits color via `currentColor`; height-driven / `w-auto` friendly.
- **`<NexusLogoVariant>`**: hand-authored timeline specimens with palette props, retained after the gallery that rendered them was retired. No asset import; not wired as a product theme preference.

## Pre-release

Package version and export paths may change before 1.0. Coordinate breaking export changes with the active iteration's plan owner(s) before shipping.
