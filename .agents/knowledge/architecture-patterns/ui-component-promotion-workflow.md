---
module: nexus-ui
date: 2026-07-08
last_updated: 2026-12-14
problem_type: architecture_pattern
category: architecture-patterns
severity: medium
tags:
  - nexus-ui
  - component-promotion
  - presentational-primitives
  - package-boundary
  - agent-picker
  - select
applies_when:
  - "promoting a UI primitive from app ownership into @42ch/nexus-ui"
  - "deciding where a new UI component should live"
  - "reviewing whether an apps/web component is ready to move into the package"
---

# UI component promotion workflow

## Context

Nexus has two surfaces for UI work: `packages/nexus-ui` (publishable presentational React package) and
`apps/web` (daemon-served SPA). Visual decisions are reviewed against the design contract
([`DESIGN.md`](../../../DESIGN.md) / `DESIGN.dark.md`, compiled by `tooling/design-tokens`) and, where
interaction matters, through the prototype handoff; the gallery app that used to carry the third surface
was retired on 2026-12-14.

Related: [`nexus-brand-token-hierarchy.md`](nexus-brand-token-hierarchy.md) covers the token flow; this
page covers the **component placement** decision and workflow.

## Guidance

### The workflow

1. **Design contract first** — settle tokens and primitive styling in `DESIGN.md` / `DESIGN.dark.md`
   (light + dark, all variants). For a journey or a state, use the prototype handoff. No App wiring claim
   before that review.
2. **Componentize by default** — extract a reusable presentational piece rather than leaving it inline in
   `apps/web`.
3. **Classify the placement** — the four tiers are `promoted primitive` (moves to `@42ch/nexus-ui`),
   `app presentational extract` (pure view, stays in `apps/web` because it carries product chrome),
   `transitional` (an app-local alias that should be retired — no instance remains), and
   `studio-local fixture` (a one-off fixture with no reusable contract; such a fixture now lives in
   the App's tests or in a prototype).
4. **Promote or keep** — `promote` moves pure presentational, token-driven, reuse-worthy components into
   `@42ch/nexus-ui`; `keep-web` keeps anything with product behaviour, route/data coupling, or reuse only
   inside the App.
5. **Integrate last** — once the visual decision is accepted, wire real data and behaviour in `apps/web`
   through a thin re-export wrapper for promoted primitives, or an app-local presentational extract.

### Promotion rules (a component may move to `@42ch/nexus-ui` only if ALL are true)

- Pure presentational React — renders without daemon state, routing, `NexusClient`, localStorage, desktop
  IPC, or app providers.
- Consumes shared design tokens through classes/CSS variables, not raw one-off values.
- Does not import from `apps/web` or app-local aliases.
- React stays a peer dependency; implementation helpers (cva, radix-slot, clsx, tailwind-merge) are
  package runtime deps only when imported by promoted primitives.
- Package owns its own `cn` helper (`packages/nexus-ui/src/lib/cn.ts`, replicating the
  `extendTailwindMerge` config); do not move it into `@nexus/design-tokens` while the dependency direction
  would create a cycle.
- Has package-level tests covering variants and accessibility-relevant class output.
- Consumers import through public named root exports (`@42ch/nexus-ui`), not internal source paths.
- No `.svg`/`.png` imports from component source (see
  [`bundler-agnostic-component-library-assets.md`](bundler-agnostic-component-library-assets.md)).

### Consumer wrapper strategy

`apps/web/src/components/ui/<component>.tsx` re-exports from the package:

```typescript
export { Button, type ButtonProps } from '@42ch/nexus-ui';
```

The wrapper must not import `clsx`, `class-variance-authority`, `tailwind-merge`, `@/lib/*`, or
deep-import `@42ch/nexus-ui/src/*`. The package is the sole class-merge authority.

## Why This Matters

Without this workflow, UI primitives either stay app-owned and cannot be shared, or get dumped into the
package without boundary discipline, turning `@42ch/nexus-ui` into a second app shell. The promotion rules
keep the package presentational: no product copy, no routing, no data access.

## When to Apply

- Adding a new shared UI primitive.
- Deciding whether a fixture-backed component should become a package component.
- Evaluating whether an `apps/web` component is ready for promotion.
- Reviewing the `@42ch/nexus-ui` package boundary.

## Known lessons

- **Mechanical guardrails beat reviewer instructions.** `tooling/check-ui-guardrails.sh` (CI job
  `ui-guardrails`) catches forbidden imports in promoted wrappers (`clsx` / `cva` / `tailwind-merge` /
  `@/lib/*` / deep `@42ch/nexus-ui/src/*`), missing or invalid transitional annotations, and `cn` SSOT
  drift. A new primitive enters the guard set on promotion (the wrapper is detected by its re-export).
- **Promotion is not complete until the App adopts the thin re-export.** A near-verbatim copy in
  `apps/web` creates drift and a false "pipeline complete" claim.
- **Semantics first, not lift-and-shift.** Lock the accessibility and composition contract (label/control
  association, `invalid` → `aria-invalid`, `aria-describedby` wiring, copy ownership) before moving code;
  otherwise the move only relocates the problem.
- **Presentational extracts must be purely props-driven** — no internal state, no app providers, no
  routing.
- **Fixture tests must pin instance identity.** A chrome mounted N times in a fixture grid needs
  per-instance ids derived with `useId()` inside the chrome, asserted pairwise-distinct with a negative
  check (reverting to a hardcoded id must turn the test red).
- **A shared-primitive style that "disappears" usually means a missing Tailwind `content` scan**, not bad
  component CSS — see
  [`tailwind-content-scan-for-package-primitives.md`](tailwind-content-scan-for-package-primitives.md).
