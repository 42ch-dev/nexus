# tooling/design-tokens — AGENTS.md

**`@nexus/design-tokens`** — shared Tailwind preset + CSS variable layers for all Nexus product surfaces.

Parent rules: root [`AGENTS.md`](../../AGENTS.md) ("New crate policy").

## Purpose

- `tokens.css` (`./src/tokens.css`): CSS custom property projection of repo-root `DESIGN.md` (light) and `DESIGN.dark.md` (dark). All token values are generated/derived from the DESIGN pair; do not invent tokens here.
- `tailwind.preset.ts` (`./tailwind.preset.ts`): Tailwind v3 preset that maps the CSS variables into `theme.extend` (colors, fonts, shadows, durations, radii, etc.). Shared by all Nexus product surfaces so there is no per-app `theme.extend` duplication.

## Key Rules

- **DESIGN.md / DESIGN.dark.md are the SSOT.** This package's `tokens.css` and preset are GENERATED/derived from them. If a token is missing, report it — do not handcraft a value inline.
- **Do not invent tokens here.** New token needs must originate in the root DESIGN pair, then flow through this package as CSS variables.
- **The consumer app** (`apps/web`) imports `@nexus/design-tokens/tokens.css` and uses the Tailwind preset — no per-app duplicate `theme.extend`.
- **No per-app token overrides.** Theme variants (light/dark) are expressed via the `.dark` class block in `tokens.css` only.

## Dependencies & Relationships

| Dependency | Role |
|-----------|------|
| `@42ch/nexus-ui` (`theme.css`) | Brand VI primitives (`--nexus-brand-*`) — imported by `tokens.css` via `@import` |

| Consumer | How |
|---------|-----|
| `apps/web` | Imports `@nexus/design-tokens/tokens.css`; uses `@nexus/design-tokens/tailwind.preset` in `tailwind.config.ts` |

## Tooling Placement

`tooling/` holds code generation, CI scripts, and shared build infrastructure. `design-tokens/` fits here because it produces derived build artifacts (CSS, Tailwind preset) from the DESIGN SSOT — it is not a product surface (`apps/`) or a reusable Rust library (`crates/`).

## Dev Commands

`tokens.css` is a generated artifact, not a hand-edited stylesheet: `pnpm --filter @nexus/design-tokens run generate` compiles the repo-root `DESIGN.md` / `DESIGN.dark.md` pair into `src/tokens.css`, `packages/nexus-ui/theme.css`, and `packages/nexus-ui/src/generated-brand.ts`; `pnpm --filter @nexus/design-tokens run check` verifies the checked-in outputs are current. `pnpm --filter @nexus/design-tokens run build` typechecks `tailwind.preset.ts` (`tsc --noEmit -p tsconfig.json`) and runs the check; `pnpm --filter @nexus/design-tokens run test` runs the token-compiler tests. `tailwind.preset.ts` is consumed at Tailwind config load time, so consumer apps pick up changes on their next `pnpm dev` or `pnpm build`.
