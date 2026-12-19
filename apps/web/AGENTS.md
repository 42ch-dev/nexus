# apps/web — AGENTS.md

The local-first **Control Room + Setup** Web UI. React SPA served by the
first-party hosts — the standalone TypeScript service (`apps/nexus-service`),
which is the local HTTP host for browser and Electron and owns the
`/v1/daemon/*` surface since the v1.193 P2 retirement of the integrated
daemon — and loaded inside the Electron desktop host (`apps/desktop-electron`).
Parent rules: [`../../AGENTS.md`](../../AGENTS.md) (repo),
[`../../.agents/AGENTS.md`](../../.agents/AGENTS.md) (harness).

## Identity & placement

- This is the **OSS local Web UI** (`apps/web`), a pnpm workspace member under
  `apps/*`. It is **not** the private `nexus-platform` cloud SaaS — do not
  introduce cloud/platform-gated features, platform auth, or platform-only types
  here (spec invariant: `web-rebuild-ia.md` §7).
- Consumes `@42ch/nexus-contracts` via `workspace:*`. **Never** hand-write a
  second source of wire DTO types in this package — all wire types come from the
  generated contracts.

## SSOT & authority

- **Design tokens**: Root [`DESIGN.md`](../../DESIGN.md) + [`DESIGN.dark.md`](../../DESIGN.dark.md) are the **sole normative SSOT** (Production completeness). Shared CSS variables + Tailwind preset live in `tooling/design-tokens` (`@nexus/design-tokens`). `src/index.css` + `tailwind.config.ts` *consume* them via `@import '@nexus/design-tokens/tokens.css'` and the shared preset; they do not invent tokens. If a token you need is missing, **report** it to the architect — do not fabricate a value.
- **Product contract**: [`web-rebuild-ia.md`](../../.agents/adr/implemented/feature/2026-10-22-web-rebuild-ia.md) (implemented IA decision).
- **Transport boundary**: the `NexusClient` interface
  (`src/lib/nexus/types.ts`). Screens must depend only on the interface, never
  on `fetch`/`window.nexusDesktop` directly — the client factory selects
  `BrowserClient` or `DesktopClient` (`web-rebuild-ia.md` §7; `desktop-shell.md` §5), which
  keeps a host change a one-impl swap rather than a rewrite. The HTTP path
  prefix is the frozen `/v1/daemon/*`; the SPA reaches the local service (the
  standalone TypeScript service, or the Electron-owned one) at
  `http://127.0.0.1:<port>/v1/daemon/*`.

## Contracts status (post Wave-1 merge)

This app builds against the **V1.64 hardened contract base** (Track B / plan P0
merged on the integration branch). Cursor pagination (F-P1), the shared
`ErrorResponse` (F-E1), and the findings list endpoint (F-P2) are all available
and consumed by the screens. Remaining gaps the UI adapts around:

| Gap | Adaptation | Target |
| --- | --- | --- |
| List arrays not unified to `items` (F-P3) | **Resolved** — every list endpoint returns the canonical `{ items, pagination }` shape; screen code consumes generated contract types directly (the former `src/lib/nexus/adapters.ts` normalizer was removed in v1.220). | — |
| No `sort_by`/`sort_order` (F-F1) | Client-side `sortByDate` for small un-paginated lists; cursor-paginated lists keep server order. | V1.66+ server-side sort |
| `CreateWorkRequest` has no `work_profile` field | **Resolved (V1.67 G1)** — the Create-Work dialog exposes a Work-profile selector (novel/essay/game-bible/script, default `novel`) wired to the existing `work_profile` field. | — |
| Preset get/update/delete (no routes/contracts) | **Resolved (V1.67 G2)** — `getPreset`/`updatePreset`/`deletePreset` promoted onto `NexusClient` (21 → 24); daemon routes + contracts already shipped. A form-based management UI is deferred to the V1.68 canvas. | V1.68 canvas UI |
| Capability admission gates not in list response | Capabilities page shows name + I/O schemas only; admission-gate logic is daemon-side. | Future capability-detail endpoint |

## Build / typecheck contract

- `build` and `typecheck` resolve contracts and UI declarations from their
  `dist/` directories. Use `pnpm run build:web` for a standalone build;
  it selects web and its dependencies so pnpm builds them in workspace order.
  Do not build shared dependencies from a web build lifecycle hook: sibling
  workspace builds can be reading those outputs. `pnpm --filter web run
  typecheck` still prepares its dependencies via `pretypecheck`.
- Workspace + lockfile surfaces touched here (`pnpm-workspace.yaml`, root
  `package.json`, lockfile) are shared with P0's codegen — coordinate at
  integration merge (compass §3 parallelism note).

## Conventions

- **TypeScript strict.** No `any` for wire shapes; prefer generated types.
- **Styling**: Tailwind utilities referencing DESIGN.md theme keys; compose with
  `cn()` (`src/lib/utils.ts`). App-owned component primitives live in
  `src/components/ui/` and read from the DESIGN.md component tables. V1.99-approved
  shared presentational primitives may be consumed from `@42ch/nexus-ui` directly
  or through thin app-local wrappers/re-exports; app behavior, routing, daemon data,
  and product copy stay in `apps/web`.
- **Accessibility (WCAG 2.1 AA floor)**: keep keyboard paths, the global
  focus-visible ring (`src/index.css`), visible labels (no icon-only nav), and
  reduced-motion handling. DESIGN.md dark/light tokens must both pass contrast.
- **Voice & Content**: follow DESIGN.md §Voice & Content — Title Case for titles/
  nav/buttons/headers; sentence case for helpers/errors/toasts; Verb-only for
  buttons/CTAs (single Title Case verb — `Save`, `Create`, `Delete`); name the
  changed object in the dialog title / surrounding copy when screen readers need
  it. Avoid protocol jargon (`ACP`, `cursor token`) in the UI surface.
- **Local service port**: the desktop host resolves its local port as explicit
  launch value → valid `NEXUS_DAEMON_PORT` → `8420`
  (`apps/desktop-electron/src/env.ts`); the standalone service's own default is
  `8421` (`apps/nexus-service/src/config.ts`). The Vite dev/preview proxy
  forwards `/v1/daemon/*` to that endpoint via `VITE_DAEMON_URL`
  (`vite.config.ts`). The service is owned by the Electron host or started
  standalone — never launched by `nexus42`.
- **i18n (V1.112+):** see the [i18n conventions](#i18n) section below.

## i18n

- **Library:** `i18next` + `react-i18next`.
- **Catalog location:** `src/locales/{en,zh-CN}/`.
- **Namespaces (21):**

  | Namespace | Scope |
  |-----------|-------|
  | `common` | Shared actions, generic loading/error fragments |
  | `shell` | Header, sidebar, mobile nav, route titles, not-found |
  | `settings` | Settings shell helper, section nav labels, Appearance page |
  | `setup` | Setup wizard (P1) |
  | `canvas` | Canvas inspectors, panels, and commands (P1) |
  | `reading` | Reading toolbar and inspectors (P1) |
  | `findings` | Findings list/detail chrome (P1) |
  | `memory` | Memory, soul, and chapters chrome (P1) |
  | `commands` | Command-palette action labels and group headings (P1) |
  | `works` | Works hub, work rail, and work create/detail labels |
  | `schedule` | Schedule page and create-schedule dialog |
  | `sessions` | Sessions list and session run view |
  | `strategies` | Strategies page, preset list/detail, validation dialog, and profile bar |
  | `capabilities` | Developer capabilities page: filters, schemas, and admission-gate labels |
  | `characters` | Developer characters page and character detail/binding labels |
  | `modules` | Developer modules page and Compute Run Studio module select/detail labels |
  | `worlds` | Worlds list, sidebar, and world app/overview chrome |
  | `inspector` | Moment/assembly inspector: trace, slot map, budget, and directive blocks |
  | `pack` | Pack panel, import/export dialogs, and results |
  | `worldFindings` | World findings page and panel |
  | `worldRules` | World rules section and rule form |

- **Locale files:** one JSON file per namespace per locale under
  `src/locales/{en,zh-CN}/`. File names are kebab-case (`world-findings.json`,
  `world-rules.json`) while the i18next namespace keys are camelCase
  (`worldFindings`, `worldRules`). Both locales carry the same 21 namespace
  files; pluralized leaf keys are locale-specific (English uses i18next
  `_one`/`_other` suffixes where `zh-CN` may use a base key).

- **Key convention:** dot-separated within the namespace file, e.g.
  `settings.appearance.language.label` or `shell.nav.works`. English source
  strings follow DESIGN.md §Voice & Content (Title Case for nav/titles/buttons).
- **Usage pattern:** `const { t } = useTranslation('<namespace>')` and render
  `t('path.to.key')`. Do not concatenate translated strings in components; use
  i18next interpolation (`{{name}}`) when a value is dynamic.
- **Rule:** new user-facing strings in `apps/web` must use i18n from day one.
- **Caller-owned copy:** pass `t()` strings into `@42ch/nexus-ui` and shared
  primitives; do not bake product copy into packages.
- **User-facing-only catalogs:** only author-visible product chrome enters the
  locale catalogs. Exclude developer-auxiliary surfaces (the retired
  `apps/design-studio` gallery), test fixtures, and manuscript body text.
- **Normative spec:**
  the V1.112 frontend i18n amendments (shipped); the distilled pattern note lives at
  [`.agents/knowledge/architecture-patterns/web-i18n-pattern.md`](../../.agents/knowledge/architecture-patterns/web-i18n-pattern.md).
